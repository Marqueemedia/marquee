//! Conditional (`If-None-Match` / ETag 304) catalog metadata revalidation inside `CatalogService`.
//!
//! Owns ETag cache key builders (`tmdb_movie_etag_key`, `tvdb_ext_etag_key`, `tvdb_eps_etag_key`),
//! `touch_media_metadata_sync_at`, and `refresh_media_metadata_if_modified`.
//! Does *not* own unconditional refresh (`refresh::mod`) or rematch orchestration (`refresh::rematch`).
//! Invariant: all external TMDB/TVDB fetches run outside DB write transactions; 304 responses
//! only update `last_metadata_sync_at`.

use chrono::{DateTime, Duration, FixedOffset, Utc};
use marquee_db::entities::media_items;
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::metadata::{ConditionalFetch, TmdbClient, TvdbClient};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};

use super::{METADATA_ETAG_TTL_DAYS, enrich};
use crate::catalog::CatalogService;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::http_cache::{load_cached_etag, store_cached_etag};
use crate::quality::QualityService;
use crate::settings::SettingsService;

fn fnv1a_64_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn tmdb_movie_etag_key(tmdb: &TmdbClient, tmdb_id: i32) -> String {
    let prefs = tmdb.preferences();
    format!(
        "meta:tmdb:movie:{tmdb_id}:{}:{}:{}",
        prefs.language.trim().to_ascii_lowercase(),
        prefs.region.trim().to_ascii_uppercase(),
        fnv1a_64_hex(tmdb.base_url())
    )
}

fn tvdb_ext_etag_key(tvdb: &TvdbClient, tvdb_id: i32) -> String {
    let prefs = tvdb.preferences();
    format!(
        "meta:tvdb:ext:{tvdb_id}:{}:{}:{}:{}",
        prefs.language.trim().to_ascii_lowercase(),
        prefs.region.trim().to_ascii_uppercase(),
        u8::from(prefs.prefer_english_titles),
        fnv1a_64_hex(tvdb.base_url())
    )
}

fn tvdb_eps_etag_key(
    tvdb: &TvdbClient,
    tvdb_id: i32,
    season_type: &str,
    lang: Option<&str>,
) -> String {
    format!(
        "meta:tvdb:eps:{tvdb_id}:{season_type}:{}:{}",
        lang.unwrap_or("native"),
        fnv1a_64_hex(tvdb.base_url())
    )
}


impl CatalogService {
    /// Lightweight timestamp update used when a conditional `If-None-Match` refresh receives
    /// `304 Not Modified` from the metadata relay or upstream provider.
    async fn touch_media_metadata_sync_at(&self, id: MediaItemId) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let mid = id.as_i64();
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    media_items::Entity::update_many()
                        .col_expr(
                            media_items::Column::LastMetadataSyncAt,
                            Expr::value(Some(now)),
                        )
                        .col_expr(
                            media_items::Column::MetadataRefreshFailedAt,
                            Expr::value(Option::<DateTime<FixedOffset>>::None),
                        )
                        .filter(media_items::Column::Id.eq(mid))
                        .exec(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Scheduled-job conditional metadata refresh supporting `ETag` / `If-None-Match` (`304 Not Modified`).
    ///
    /// Returns `Ok(true)` when metadata was fetched and applied, or `Ok(false)` when the upstream
    /// relay confirmed `304 Not Modified` (in which case `last_metadata_sync_at` is stamped without
    /// rewriting child rows). Manual user-initiated refreshes continue calling
    /// [`Self::refresh_media_metadata`] unconditionally.
    pub async fn refresh_media_metadata_if_modified(
        &self,
        id: MediaItemId,
        quality: Option<&QualityService>,
        settings: &SettingsService,
    ) -> Result<bool, CoreError> {
        let existing = self.get_item(id).await?;
        let had_prior_failure = media_items::Entity::find_by_id(id.as_i64())
            .select_only()
            .column(media_items::Column::MetadataRefreshFailedAt)
            .into_tuple::<Option<DateTime<FixedOffset>>>()
            .one(self.db.read().conn())
            .await?
            .flatten()
            .is_some();
        let can_revalidate = existing.last_metadata_sync_at.is_some() && !had_prior_failure;

        if existing.media_type == MediaType::Movie {
            let existing_tmdb_id = existing
                .external_ids
                .iter()
                .find(|e| e.provider == ExternalIdProvider::TmdbMovie)
                .and_then(|e| e.external_id.parse::<i32>().ok())
                .filter(|&n| n > 0);
            if let Some(tmdb_id) = existing_tmdb_id {
                let tmdb = settings.tmdb_client().await?;
                let etag_key = tmdb_movie_etag_key(&tmdb, tmdb_id);
                let cached_etag = if can_revalidate {
                    load_cached_etag(&self.db, &etag_key).await.ok().flatten()
                } else {
                    None
                };
                match tmdb
                    .movie_details_conditional(tmdb_id, cached_etag.as_deref())
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?
                {
                    ConditionalFetch::NotModified => {
                        self.touch_media_metadata_sync_at(id).await?;
                        return Ok(false);
                    }
                    ConditionalFetch::Modified {
                        value: details,
                        etag,
                    } => {
                        let now_utc = Utc::now();
                        let now = now_utc.fixed_offset();
                        let surviving_id = self
                            .apply_tmdb_movie_details(
                                id, &existing, &tmdb, details, false, false, quality, now_utc, now,
                            )
                            .await?;
                        if let Some(ref e) = etag {
                            let _ = store_cached_etag(
                                &self.db,
                                &etag_key,
                                e,
                                Duration::days(METADATA_ETAG_TTL_DAYS),
                            )
                            .await;
                        }
                        self.events.publish(DomainEvent::MediaUpdated {
                            media_item_id: surviving_id,
                            reason: "metadata_refreshed".to_string(),
                        });
                        return Ok(true);
                    }
                }
            }
            self.refresh_media_metadata(id, quality, settings).await?;
            return Ok(true);
        }

        // Series / Anime conditional revalidation when TVDB is primary authority (`TvdbAired` / `Absolute`).
        let tvdb_opt = settings.tvdb_client().await.ok();
        let tmdb_opt = settings.tmdb_client().await.ok();
        let existing_tvdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == ExternalIdProvider::Tvdb)
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&n| n > 0);
        let effective_ordering = existing
            .series_details
            .as_ref()
            .map(|sd| sd.episode_ordering)
            .unwrap_or(EpisodeOrdering::TvdbAired);

        if let (Some(tvdb), Some(tvdb_id)) = (tvdb_opt.as_ref(), existing_tvdb_id)
            && matches!(
                effective_ordering,
                EpisodeOrdering::TvdbAired | EpisodeOrdering::Absolute
            )
        {
            let existing_tmdb_id = existing
                .external_ids
                .iter()
                .find(|e| e.provider == ExternalIdProvider::TmdbTv)
                .and_then(|e| e.external_id.parse::<i32>().ok())
                .filter(|&n| n > 0);
            let existing_imdb_id = existing
                .external_ids
                .iter()
                .find(|e| e.provider == ExternalIdProvider::Imdb)
                .map(|e| e.external_id.trim().to_string())
                .filter(|s| !s.is_empty());

            let meta_settings = settings.get_metadata().await.ok().map(|v| v.settings);
            let season_type = if effective_ordering == EpisodeOrdering::Absolute {
                "absolute"
            } else {
                "default"
            };
            let ep_lang = enrich::resolve_tvdb_lang(meta_settings.as_ref());
            let ext_key = tvdb_ext_etag_key(tvdb, tvdb_id);
            let eps_key = tvdb_eps_etag_key(tvdb, tvdb_id, season_type, ep_lang);

            let can_revalidate_series = can_revalidate && !existing.seasons.is_empty();
            let cached_ext_etag = if can_revalidate_series {
                load_cached_etag(&self.db, &ext_key).await.ok().flatten()
            } else {
                None
            };

            match tvdb
                .series_extended_conditional(tvdb_id, cached_ext_etag.as_deref())
                .await
            {
                Ok(Some(ConditionalFetch::NotModified)) => {
                    let cached_eps_etag = load_cached_etag(&self.db, &eps_key).await.ok().flatten();
                    if let Some(ref eps_etag) = cached_eps_etag {
                        match tvdb
                            .series_episodes_in_language_conditional_with_meta(
                                tvdb_id,
                                season_type,
                                ep_lang,
                                Some(eps_etag.as_str()),
                            )
                            .await
                        {
                            Ok(ConditionalFetch::NotModified) => {
                                self.touch_media_metadata_sync_at(id).await?;
                                return Ok(false);
                            }
                            Ok(ConditionalFetch::Modified {
                                value: tvdb_fetch,
                                etag: new_eps_etag,
                            }) => {
                                // Episodes changed while series metadata stayed identical — fetch
                                // series metadata unconditionally so season titles/posters stay intact.
                                if let Ok(Some(ConditionalFetch::Modified {
                                    value: ext,
                                    etag: new_ext_etag,
                                })) = tvdb.series_extended_conditional(tvdb_id, None).await
                                {
                                    let truncated = tvdb_fetch.truncated;
                                    let prefetched_eps = (!tvdb_fetch.episodes.is_empty())
                                        .then_some((tvdb_fetch.episodes, truncated));
                                    let now_utc = Utc::now();
                                    let now = now_utc.fixed_offset();
                                    match self
                                        .refresh_series_from_tvdb_with_prefetch(
                                            id,
                                            &existing,
                                            existing_tmdb_id,
                                            existing_imdb_id,
                                            tvdb,
                                            tvdb_id,
                                            tmdb_opt.as_ref(),
                                            false,
                                            false,
                                            quality,
                                            Some(settings),
                                            now_utc,
                                            now,
                                            Some(ext),
                                            prefetched_eps,
                                        )
                                        .await
                                    {
                                        Ok((surviving_id, fallback_eps_etag)) => {
                                            if let Some(ref e) = new_ext_etag {
                                                let _ = store_cached_etag(
                                                    &self.db,
                                                    &ext_key,
                                                    e,
                                                    Duration::days(METADATA_ETAG_TTL_DAYS),
                                                )
                                                .await;
                                            }
                                            if !truncated
                                                && let Some(ref e) =
                                                    new_eps_etag.or(fallback_eps_etag)
                                            {
                                                let _ = store_cached_etag(
                                                    &self.db,
                                                    &eps_key,
                                                    e,
                                                    Duration::days(METADATA_ETAG_TTL_DAYS),
                                                )
                                                .await;
                                            }
                                            self.events.publish(DomainEvent::MediaUpdated {
                                                media_item_id: surviving_id,
                                                reason: "metadata_refreshed".to_string(),
                                            });
                                            return Ok(true);
                                        }
                                        Err(err @ (CoreError::External(_) | CoreError::NotFound(_)))
                                            if tmdb_opt.is_some() =>
                                        {
                                            tracing::warn!(
                                                media_item_id = %id,
                                                tvdb_id,
                                                error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                                                "TVDB conditional series refresh failed; falling back to TMDB"
                                            );
                                            if let Some(ref tmdb) = tmdb_opt {
                                                self.refresh_metadata_with_settings(
                                                    id,
                                                    tmdb,
                                                    None,
                                                    quality,
                                                    Some(settings),
                                                )
                                                .await?;
                                                return Ok(true);
                                            }
                                        }
                                        Err(err) => return Err(err),
                                    }
                                }
                            }
                            Err(err) => {
                                tracing::debug!(
                                    media_item_id = %id,
                                    tvdb_id,
                                    error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                                    "TVDB conditional episode fetch failed; falling back to standard refresh"
                                );
                            }
                        }
                    } else if let Ok(Some(ConditionalFetch::Modified {
                        value: ext,
                        etag: new_ext_etag,
                    })) = tvdb.series_extended_conditional(tvdb_id, None).await
                    {
                        // Missing episode ETag: refresh once and persist BOTH ETags so future
                        // runs can short-circuit cleanly with 304 without repeating double fetches.
                        let now_utc = Utc::now();
                        let now = now_utc.fixed_offset();
                        match self
                            .refresh_series_from_tvdb_with_prefetch(
                                id,
                                &existing,
                                existing_tmdb_id,
                                existing_imdb_id,
                                tvdb,
                                tvdb_id,
                                tmdb_opt.as_ref(),
                                false,
                                false,
                                quality,
                                Some(settings),
                                now_utc,
                                now,
                                Some(ext),
                                None,
                            )
                            .await
                        {
                            Ok((surviving_id, new_eps_etag)) => {
                                if let Some(ref e) = new_ext_etag {
                                    let _ = store_cached_etag(
                                        &self.db,
                                        &ext_key,
                                        e,
                                        Duration::days(METADATA_ETAG_TTL_DAYS),
                                    )
                                    .await;
                                }
                                if let Some(ref e) = new_eps_etag {
                                    let _ = store_cached_etag(
                                        &self.db,
                                        &eps_key,
                                        e,
                                        Duration::days(METADATA_ETAG_TTL_DAYS),
                                    )
                                    .await;
                                }
                                self.events.publish(DomainEvent::MediaUpdated {
                                    media_item_id: surviving_id,
                                    reason: "metadata_refreshed".to_string(),
                                });
                                return Ok(true);
                            }
                            Err(err @ (CoreError::External(_) | CoreError::NotFound(_)))
                                if tmdb_opt.is_some() =>
                            {
                                tracing::warn!(
                                    media_item_id = %id,
                                    tvdb_id,
                                    error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                                    "TVDB conditional series refresh (missing eps ETag) failed; falling back to TMDB"
                                );
                                if let Some(ref tmdb) = tmdb_opt {
                                    self.refresh_metadata_with_settings(
                                        id,
                                        tmdb,
                                        None,
                                        quality,
                                        Some(settings),
                                    )
                                    .await?;
                                    return Ok(true);
                                }
                            }
                            Err(err) => return Err(err),
                        }
                    }
                }
                Ok(Some(ConditionalFetch::Modified {
                    value: ext,
                    etag: new_ext_etag,
                })) => {
                    let now_utc = Utc::now();
                    let now = now_utc.fixed_offset();
                    match self
                        .refresh_series_from_tvdb_with_prefetch(
                            id,
                            &existing,
                            existing_tmdb_id,
                            existing_imdb_id,
                            tvdb,
                            tvdb_id,
                            tmdb_opt.as_ref(),
                            false,
                            false,
                            quality,
                            Some(settings),
                            now_utc,
                            now,
                            Some(ext),
                            None,
                        )
                        .await
                    {
                        Ok((surviving_id, new_eps_etag)) => {
                            if let Some(ref e) = new_ext_etag {
                                let _ = store_cached_etag(
                                    &self.db,
                                    &ext_key,
                                    e,
                                    Duration::days(METADATA_ETAG_TTL_DAYS),
                                )
                                .await;
                            }
                            if let Some(ref e) = new_eps_etag {
                                let _ = store_cached_etag(
                                    &self.db,
                                    &eps_key,
                                    e,
                                    Duration::days(METADATA_ETAG_TTL_DAYS),
                                )
                                .await;
                            }
                            self.events.publish(DomainEvent::MediaUpdated {
                                media_item_id: surviving_id,
                                reason: "metadata_refreshed".to_string(),
                            });
                            return Ok(true);
                        }
                        Err(err @ (CoreError::External(_) | CoreError::NotFound(_)))
                            if tmdb_opt.is_some() =>
                        {
                            tracing::warn!(
                                media_item_id = %id,
                                tvdb_id,
                                error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                                "TVDB series refresh failed; falling back to TMDB"
                            );
                            if let Some(ref tmdb) = tmdb_opt {
                                self.refresh_metadata_with_settings(
                                    id,
                                    tmdb,
                                    None,
                                    quality,
                                    Some(settings),
                                )
                                .await?;
                                return Ok(true);
                            }
                        }
                        Err(err) => return Err(err),
                    }
                }
                Ok(None) | Err(_) => {
                    // Delegate to `refresh_media_metadata` for consistent TMDB fallback / error reporting.
                }
            }
        }

        self.refresh_media_metadata(id, quality, settings).await?;
        Ok(true)
    }
}

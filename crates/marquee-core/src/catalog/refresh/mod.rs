//! Catalog metadata refresh and TMDB rematch orchestration (`refresh_media_item`, `rematch_media_item`).
//!
//! Owns top-level refresh/rematch scheduling and submodule wiring (`conditional`, `enrich`,
//! `movie`, `rematch`, `series`, `shared`). Does *not* own shared TX helpers (`refresh::shared`).
//! Invariant: all external TMDB/TVDB/anime HTTP fetches complete before opening DB write transactions.

mod conditional;
mod enrich;
mod movie;
mod rematch;
mod series;
mod shared;

#[cfg(test)]
mod tests;

pub(crate) use shared::detect_daily_series;
pub(in crate::catalog::refresh) use shared::{
    METADATA_ETAG_TTL_DAYS, RefreshedMediaFields, apply_refreshed_media_item_fields,
    collect_primary_external_id_owners, collect_tmdb_aliases,
    filter_colliding_secondary_external_ids_tx, maybe_merge_rematch_owner_in_tx,
    reclaim_orphaned_external_id_owners_in_tx, rescore_item_targets_in_tx,
};


use chrono::Utc;
use marquee_domain::{
    ExternalIdProvider, MediaItemId, MediaType,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::metadata::TmdbClient;

use super::CatalogService;
use super::types::MediaItemDetail;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::quality::QualityService;
use crate::settings::SettingsService;

impl CatalogService {
    pub async fn refresh_media_metadata(
        &self,
        id: MediaItemId,
        quality: Option<&QualityService>,
        settings: &SettingsService,
    ) -> Result<MediaItemDetail, CoreError> {
        let existing = self.get_item(id).await?;
        if existing.media_type == MediaType::Movie {
            let tmdb = settings.tmdb_client().await?;
            return self
                .refresh_metadata_with_settings(id, &tmdb, None, quality, Some(settings))
                .await;
        }

        let tvdb_opt = settings.tvdb_client().await.ok();
        let tmdb_opt = settings.tmdb_client().await.ok();

        if let Some(ref tvdb) = tvdb_opt {
            let existing_tvdb_id = existing
                .external_ids
                .iter()
                .find(|e| e.provider == ExternalIdProvider::Tvdb)
                .and_then(|e| e.external_id.parse::<i32>().ok())
                .filter(|&n| n > 0);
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

            let mut resolved_tvdb = existing_tvdb_id;
            if resolved_tvdb.is_none()
                && let Some(ref imdb) = existing_imdb_id
                && let Ok(Some(hit)) = tvdb.find_series_by_remote_id(imdb).await
            {
                resolved_tvdb = Some(hit.tvdb_id);
            }
            if resolved_tvdb.is_none()
                && let Some(tid) = existing_tmdb_id
            {
                if let Some(ref tmdb) = tmdb_opt
                    && let Ok(details) = tmdb.tv_details(tid).await
                {
                    resolved_tvdb = details.tvdb_id;
                }
                if resolved_tvdb.is_none()
                    && let Ok(hits) = tvdb.find_all_series_by_remote_id(&tid.to_string()).await
                {
                    // Numeric `/search/remoteid/{id}` matches across multiple providers (TMDB,
                    // TVMaze, Zap2it, etc.); verify up to 5 candidates against `series_extended`.
                    for hit in hits.into_iter().take(5) {
                        if let Ok(Some(ext)) = tvdb.series_extended(hit.tvdb_id).await
                            && ext.tmdb_id == Some(tid)
                        {
                            resolved_tvdb = Some(hit.tvdb_id);
                            break;
                        }
                    }
                }
            }

            if let Some(tvdb_id) = resolved_tvdb {
                let now_utc = Utc::now();
                let now = now_utc.fixed_offset();
                match self
                    .refresh_series_from_tvdb(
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
                    )
                    .await
                {
                    Ok(surviving_id) => {
                        self.events.publish(DomainEvent::MediaUpdated {
                            media_item_id: surviving_id,
                            reason: "metadata_refreshed".to_string(),
                        });
                        return self.get_item(surviving_id).await;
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
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        if let Some(ref tmdb) = tmdb_opt {
            return self
                .refresh_metadata_with_settings(id, tmdb, None, quality, Some(settings))
                .await;
        }

        if tvdb_opt.is_some() {
            return Err(CoreError::BadRequest(
                "No TVDB or TMDB ID is linked to this series yet. Use Fix Match to identify it first."
                    .to_string(),
            ));
        }
        Err(CoreError::validation(
            "Configure a TVDB or TMDB API key (or enable the Marquee Metadata Relay) to refresh TV metadata",
            Some("tvdb_api_key"),
        ))
    }

    /// Re-matches a media item to `tmdb_id` using the configured provider in `settings`,
    /// scheduling a post-rematch rescan for episodic items.
    pub async fn resolve_tv_tmdb_by_tvdb(
        &self,
        tvdb_id: i32,
        settings: &SettingsService,
    ) -> Result<Option<i32>, CoreError> {
        if let Ok(tmdb) = settings.tmdb_client().await
            && let Ok(Some(hit)) = tmdb.find_tv_by_tvdb_id(tvdb_id).await
            && hit.tmdb_id > 0
        {
            return Ok(Some(hit.tmdb_id));
        }
        if let Ok(tvdb) = settings.tvdb_client().await
            && let Ok(Some(ext)) = tvdb.series_extended(tvdb_id).await
            && let Some(tid) = ext.tmdb_id.filter(|&id| id > 0)
        {
            return Ok(Some(tid));
        }
        Ok(None)
    }

    /// Resolves an IMDb ID to a TMDB Movie ID via the configured TMDB provider.
    /// Returns `Ok(None)` when TMDB is not configured or has no match.
    pub async fn resolve_movie_tmdb_by_imdb(
        &self,
        imdb_id: &str,
        settings: &SettingsService,
    ) -> Result<Option<i32>, CoreError> {
        let Ok(tmdb) = settings.tmdb_client().await else {
            return Ok(None);
        };
        let hit = tmdb
            .find_movie_by_imdb_id(imdb_id)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
        Ok(hit.map(|h| h.tmdb_id).filter(|id| *id > 0))
    }

    pub async fn refresh_metadata_with_tmdb(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_metadata_with_settings(id, tmdb, override_tmdb_id, None, None)
            .await
    }

    pub async fn refresh_metadata_with_tmdb_and_quality(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        quality: Option<&QualityService>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_metadata_with_settings(id, tmdb, override_tmdb_id, quality, None)
            .await
    }

    pub async fn refresh_metadata_with_settings(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_or_rematch_inner(id, tmdb, override_tmdb_id, false, quality, settings)
            .await
    }

    async fn resolve_refresh_tmdb_id(
        existing: &MediaItemDetail,
        existing_tmdb_id: Option<i32>,
        existing_tvdb_id: Option<i32>,
        existing_imdb_id: Option<&str>,
        override_tmdb_id: Option<i32>,
        tmdb: &TmdbClient,
    ) -> Result<i32, CoreError> {
        match override_tmdb_id {
            Some(tid) if tid > 0 => Ok(tid),
            Some(_) => Err(CoreError::validation(
                "tmdb_id must be positive",
                Some("tmdb_id"),
            )),
            None => match existing_tmdb_id {
                Some(tid) => Ok(tid),
                None => {
                    // Resolve missing TMDB ID from TVDB / IMDb external IDs outside any DB tx.
                    let mut resolved: Option<i32> = None;
                    if existing.media_type == MediaType::Movie {
                        if let Some(imdb) = existing_imdb_id
                            && let Ok(Some(hit)) = tmdb.find_movie_by_imdb_id(imdb).await
                            && hit.tmdb_id > 0
                        {
                            resolved = Some(hit.tmdb_id);
                        }
                    } else {
                        if let Some(tvdb) = existing_tvdb_id
                            && let Ok(Some(hit)) = tmdb.find_tv_by_tvdb_id(tvdb).await
                            && hit.tmdb_id > 0
                        {
                            resolved = Some(hit.tmdb_id);
                        }
                        if resolved.is_none()
                            && let Some(imdb) = existing_imdb_id
                            && let Ok(Some(hit)) = tmdb.find_tv_by_imdb_id(imdb).await
                            && hit.tmdb_id > 0
                        {
                            resolved = Some(hit.tmdb_id);
                        }
                    }
                    resolved.ok_or_else(|| {
                        CoreError::BadRequest(
                            "No TMDB ID is linked to this item yet. Use Fix Match to identify it first."
                                .to_string(),
                        )
                    })
                }
            },
        }
    }

    pub(super) async fn refresh_or_rematch_inner(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
    ) -> Result<MediaItemDetail, CoreError> {
        let existing = self.get_item(id).await?;
        let provider = ExternalIdProvider::tmdb_for(existing.media_type);
        let existing_tmdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == provider)
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&n| n > 0);
        let existing_tvdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == ExternalIdProvider::Tvdb)
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&n| n > 0);
        let existing_imdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == ExternalIdProvider::Imdb)
            .map(|e| e.external_id.trim().to_string())
            .filter(|s| !s.is_empty());

        let tmdb_id = Self::resolve_refresh_tmdb_id(
            &existing,
            existing_tmdb_id,
            existing_tvdb_id,
            existing_imdb_id.as_deref(),
            override_tmdb_id,
            tmdb,
        )
        .await?;
        let is_rematch = override_tmdb_id.is_some() && existing_tmdb_id != Some(tmdb_id);

        if is_rematch
            && let Some(merged) = self
                .check_pre_fetch_rematch_conflict(id, provider, tmdb_id, merge_if_exists, quality)
                .await?
        {
            return Ok(merged);
        }

        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();

        let surviving_id = if existing.media_type == MediaType::Movie {
            self.refresh_movie_from_tmdb(
                id,
                &existing,
                tmdb,
                tmdb_id,
                is_rematch,
                merge_if_exists,
                quality,
                now_utc,
                now,
            )
            .await?
        } else {
            self.refresh_series_from_tmdb(
                id,
                &existing,
                existing_tvdb_id,
                existing_imdb_id,
                tmdb,
                tmdb_id,
                is_rematch,
                merge_if_exists,
                quality,
                settings,
                now_utc,
                now,
            )
            .await?
        };

        if surviving_id != id {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: id,
                reason: "merged".to_string(),
            });
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: surviving_id,
                reason: "merged".to_string(),
            });
        } else {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: id,
                reason: if override_tmdb_id.is_some() {
                    "rematched".to_string()
                } else {
                    "metadata_refreshed".to_string()
                },
            });
        }

        self.get_item(surviving_id).await
    }
}


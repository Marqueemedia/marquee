//! Series/anime discovery metadata lookup (TVDB-first with TMDB fallback) and catalog upsert.
//!
//! Owns `ScannerService::match_and_upsert_discovered_series`. Does *not* own movie upserts
//! (`metadata_upsert::movie`) or existing-target rematches (`metadata_upsert::rematch`).
//! Invariants: fetches episodes outside DB write TXs, checks `CancellationToken` across season
//! fetches, sets `synced_now: false` until `sync_seasons_and_episodes` succeeds, and honors
//! `import_exclusions`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::join_all;
use marquee_db::entities::{episodes, media_external_ids, media_items};
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, SeriesType};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::metadata::{TmdbClient, TvdbClient};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QuerySelect, sea_query::Expr};
use tokio_util::sync::CancellationToken;

use super::super::ScannerService;
use super::super::tmdb_match::{search_tmdb_id, search_tvdb_id};
use crate::catalog::{UpsertAliasInput, UpsertEpisodeInput, UpsertSeasonInput, UpsertSeriesInput};
use crate::error::CoreError;

const MAX_CONCURRENT_SCAN_SEASON_FETCHES: usize = 6;

impl ScannerService {
    async fn find_existing_series_with_episodes(
        &self,
        media_type: MediaType,
        provider: ExternalIdProvider,
        external_id: &str,
    ) -> Result<Option<MediaItemId>, CoreError> {
        let conn = self.db.read().conn();
        let owner_ids: Vec<i64> = media_external_ids::Entity::find()
            .select_only()
            .column(media_external_ids::Column::MediaItemId)
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(external_id))
            .into_tuple()
            .all(conn)
            .await?;
        for owner_id in owner_ids {
            let matches_type = media_items::Entity::find_by_id(owner_id)
                .one(conn)
                .await?
                .is_some_and(|m| m.media_type == media_type.as_str());
            if !matches_type {
                continue;
            }
            let ep_count = episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.eq(owner_id))
                .count(conn)
                .await?;
            if ep_count > 0 {
                return Ok(Some(MediaItemId::new(owner_id)));
            }
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn match_and_upsert_discovered_series(
        &self,
        media_type: MediaType,
        default_episode_ordering: EpisodeOrdering,
        fallback_title: &str,
        fallback_year: Option<i32>,
        embedded_tmdb_id: Option<i32>,
        embedded_tvdb_id: Option<i32>,
        tmdb: Option<&TmdbClient>,
        tvdb: Option<&TvdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
        excluded_tvdb_ids: &HashSet<i32>,
        cancel: &CancellationToken,
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        let series_type = if media_type == MediaType::Anime {
            SeriesType::Anime
        } else {
            SeriesType::Standard
        };

        let skip_fuzzy_tvdb_for_explicit_tmdb =
            embedded_tvdb_id.is_none() && embedded_tmdb_id.is_some();
        if !skip_fuzzy_tvdb_for_explicit_tmdb && let Some(tvdb_client) = tvdb {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
            }
            let searched_tvdb_id = match search_tvdb_id(
                tvdb_client,
                fallback_title,
                fallback_year,
                embedded_tvdb_id,
                cancel,
            )
            .await
            {
                Ok(id) => id,
                Err(_err) if cancel.is_cancelled() => {
                    return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
                }
                Err(err) => {
                    tracing::warn!(
                        title = %fallback_title,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "failed searching TVDB for series during scan; falling back"
                    );
                    None
                }
            };
            if let Some(tvdb_id) = searched_tvdb_id {
                if excluded_tvdb_ids.contains(&tvdb_id) {
                    tracing::info!(
                        title = %fallback_title,
                        tvdb_id,
                        "skipping excluded series (TVDB) during library scan"
                    );
                    return Ok(None);
                }
                if let Some(existing_id) = self
                    .find_existing_series_with_episodes(
                        media_type,
                        ExternalIdProvider::Tvdb,
                        &tvdb_id.to_string(),
                    )
                    .await?
                {
                    return Ok(Some((existing_id, true)));
                }
                if cancel.is_cancelled() {
                    return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
                }
                match tvdb_client.series_extended(tvdb_id).await {
                    Ok(Some(ext)) => {
                        if let Some(tid) = ext.tmdb_id
                            && excluded_tmdb_ids.contains(&tid)
                        {
                            tracing::info!(
                                title = %fallback_title,
                                tvdb_id,
                                tmdb_id = tid,
                                "skipping excluded series during library scan"
                            );
                            return Ok(None);
                        }
                        if let Some(tid) = ext.tmdb_id
                            && let Some(existing_id) = self
                                .find_existing_series_with_episodes(
                                    media_type,
                                    ExternalIdProvider::TmdbTv,
                                    &tid.to_string(),
                                )
                                .await?
                        {
                            return Ok(Some((existing_id, true)));
                        }
                        let season_type = if default_episode_ordering == EpisodeOrdering::Absolute {
                            "absolute"
                        } else {
                            "default"
                        };
                        let lang = tvdb_client.preferences().preferred_tvdb_episode_lang();
                        let mut tvdb_eps_ok = false;
                        let mut used_default_fallback = false;
                        let mut tvdb_eps = match tvdb_client
                            .series_episodes_in_language(tvdb_id, season_type, lang)
                            .await
                        {
                            Ok(eps) => {
                                tvdb_eps_ok = true;
                                eps
                            }
                            Err(err) => {
                                if cancel.is_cancelled() {
                                    return Err(CoreError::BadRequest(
                                        "Library scan cancelled".to_string(),
                                    ));
                                }
                                tracing::warn!(
                                    title = %fallback_title,
                                    tvdb_id,
                                    error = %redact_secrets_in_text(&err.to_string()),
                                    "failed fetching TVDB episodes during library scan"
                                );
                                Vec::new()
                            }
                        };
                        if tvdb_eps.is_empty()
                            && season_type == "absolute"
                            && !cancel.is_cancelled()
                            && let Ok(fallback_eps) = tvdb_client
                                .series_episodes_in_language(tvdb_id, "default", lang)
                                .await
                        {
                            tvdb_eps_ok = true;
                            used_default_fallback = true;
                            tvdb_eps = fallback_eps;
                        }
                        let persisted_ordering = if default_episode_ordering
                            == EpisodeOrdering::Absolute
                            && !used_default_fallback
                        {
                            EpisodeOrdering::Absolute
                        } else {
                            EpisodeOrdering::TvdbAired
                        };
                        let season_meta: HashMap<i32, &_> =
                            ext.seasons.iter().map(|s| (s.season_number, s)).collect();
                        let mut grouped: BTreeMap<i32, Vec<UpsertEpisodeInput>> = BTreeMap::new();
                        for ep in tvdb_eps {
                            grouped
                                .entry(ep.season_number)
                                .or_default()
                                .push(UpsertEpisodeInput {
                                    episode_number: ep.episode_number,
                                    tvdb_id: (ep.id > 0).then_some(ep.id),
                                    absolute_number: ep.absolute_number,
                                    scene_season_number: None,
                                    scene_episode_number: None,
                                    scene_absolute_number: None,
                                    title: ep.title,
                                    overview: ep.overview,
                                    air_date: ep.air_date,
                                    air_timestamp: None,
                                    runtime_mins: ep.runtime_mins,
                                });
                        }
                        let seasons_input: Vec<UpsertSeasonInput> = grouped
                            .into_iter()
                            .map(|(snum, eps)| {
                                let meta = season_meta.get(&snum);
                                let air_date = eps.iter().find_map(|e| e.air_date.clone());
                                UpsertSeasonInput {
                                    season_number: snum,
                                    name: meta.and_then(|m| m.name.clone()),
                                    overview: None,
                                    poster_url: meta.and_then(|m| m.poster_url.clone()),
                                    air_date,
                                    episodes: eps,
                                }
                            })
                            .collect();

                        let mut external_ids =
                            vec![(ExternalIdProvider::Tvdb, ext.tvdb_id.to_string())];
                        if let Some(tid) = ext.tmdb_id {
                            external_ids.push((ExternalIdProvider::TmdbTv, tid.to_string()));
                        }
                        if let Some(ref imdb) = ext.imdb_id {
                            external_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let aliases: Vec<UpsertAliasInput> = ext
                            .aliases
                            .into_iter()
                            .filter(|a| !a.eq_ignore_ascii_case(&ext.name))
                            .map(|alias| UpsertAliasInput {
                                alias,
                                language: None,
                                source: "tvdb".to_string(),
                            })
                            .collect();

                        let title = if ext.name.trim().is_empty() {
                            fallback_title.to_string()
                        } else {
                            ext.name
                        };
                        let needs_season_sync = !seasons_input.is_empty();
                        let item = self
                            .catalog
                            .upsert_series(UpsertSeriesInput {
                                media_type,
                                title,
                                year: ext.year.or(fallback_year),
                                overview: ext.overview,
                                status: ext.status,
                                poster_url: ext.poster_url,
                                backdrop_url: ext.backdrop_url,
                                runtime_mins: ext.runtime_mins,
                                content_rating: ext.content_rating,
                                original_language: ext.original_language,
                                series_type,
                                broadcast_type: None,
                                network_name: ext.network_name,
                                episode_ordering: persisted_ordering,
                                tmdb_episode_group_id: None,
                                external_ids,
                                aliases,
                                genres: ext.genres,
                                // Stamp synced only when no season sync is pending or after sync succeeds.
                                synced_now: tvdb_eps_ok && !needs_season_sync,
                            })
                            .await?;
                        if needs_season_sync {
                            match self
                                .catalog
                                .sync_seasons_and_episodes(
                                    item.id,
                                    seasons_input,
                                    Some(&self.quality),
                                )
                                .await
                            {
                                Ok(_) if tvdb_eps_ok => {
                                    self.stamp_series_synced(item.id).await;
                                }
                                Ok(_) => {}
                                Err(err) => {
                                    tracing::warn!(
                                        media_item_id = %item.id,
                                        tvdb_id,
                                        error = %redact_secrets_in_text(&err.to_string()),
                                        "failed syncing TVDB seasons/episodes during library scan"
                                    );
                                }
                            }
                        }
                        return Ok(Some((item.id, true)));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        if cancel.is_cancelled() {
                            return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
                        }
                        tracing::warn!(
                            title = %fallback_title,
                            tvdb_id,
                            error = %redact_secrets_in_text(&err.to_string()),
                            "failed fetching TVDB series details during scan; falling back"
                        );
                    }
                }
            }
        }

        if let Some(client) = tmdb {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
            }
            let searched_tid = match search_tmdb_id(
                client,
                media_type,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
                cancel,
            )
            .await
            {
                Ok(tid) => tid,
                Err(_err) if cancel.is_cancelled() => {
                    return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
                }
                Err(err) => {
                    tracing::warn!(
                        title = %fallback_title,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "failed searching TMDB for series during scan; creating unmatched item"
                    );
                    None
                }
            };
            if let Some(tid) = searched_tid {
                if excluded_tmdb_ids.contains(&tid) {
                    tracing::info!(
                        title = %fallback_title,
                        tmdb_id = tid,
                        "skipping excluded series during library scan"
                    );
                    return Ok(None);
                }
                if let Some(existing_id) = self
                    .find_existing_series_with_episodes(
                        media_type,
                        ExternalIdProvider::TmdbTv,
                        &tid.to_string(),
                    )
                    .await?
                {
                    return Ok(Some((existing_id, true)));
                }
                if cancel.is_cancelled() {
                    return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
                }
                match client.tv_details(tid).await {
                    Ok(details) => {
                        let semaphore =
                            tokio::sync::Semaphore::new(MAX_CONCURRENT_SCAN_SEASON_FETCHES);
                        let had_season_fetch_error = Arc::new(AtomicBool::new(false));
                        let seasons_input: Vec<UpsertSeasonInput> =
                            join_all(details.seasons.iter().map(|s| {
                                let sem = &semaphore;
                                let had_err = Arc::clone(&had_season_fetch_error);
                                async move {
                                    let _permit = sem.acquire().await.ok();
                                    if cancel.is_cancelled() {
                                        had_err.store(true, Ordering::Relaxed);
                                        return UpsertSeasonInput {
                                            season_number: s.season_number,
                                            name: s.name.clone(),
                                            overview: s.overview.clone(),
                                            poster_url: s.poster_url.clone(),
                                            air_date: s.air_date.clone(),
                                            episodes: Vec::new(),
                                        };
                                    }
                                    let eps = match client
                                        .tv_season_episodes(tid, s.season_number)
                                        .await
                                    {
                                        Ok(eps) => eps,
                                        Err(err) => {
                                            had_err.store(true, Ordering::Relaxed);
                                            tracing::warn!(
                                                tmdb_id = tid,
                                                season = s.season_number,
                                                error = %redact_secrets_in_text(&err.to_string()),
                                                "failed fetching TMDB season episodes during library scan"
                                            );
                                            Vec::new()
                                        }
                                    };
                                    UpsertSeasonInput {
                                        season_number: s.season_number,
                                        name: s.name.clone(),
                                        overview: s.overview.clone(),
                                        poster_url: s.poster_url.clone(),
                                        air_date: s.air_date.clone(),
                                        episodes: eps
                                            .into_iter()
                                            .map(|e| UpsertEpisodeInput {
                                                episode_number: e.episode_number,
                                                tvdb_id: None,
                                                absolute_number: None,
                                                scene_season_number: None,
                                                scene_episode_number: None,
                                                scene_absolute_number: None,
                                                title: e.title,
                                                overview: e.overview,
                                                air_date: e.air_date,
                                                air_timestamp: None,
                                                runtime_mins: e.runtime_mins,
                                            })
                                            .collect(),
                                    }
                                }
                            }))
                            .await;
                        if cancel.is_cancelled() {
                            return Err(CoreError::BadRequest(
                                "Library scan cancelled".to_string(),
                            ));
                        }

                        let mut external_ids =
                            vec![(ExternalIdProvider::TmdbTv, details.tmdb_id.to_string())];
                        if let Some(tvdb) = details.tvdb_id {
                            external_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
                        }
                        if let Some(ref imdb) = details.imdb_id {
                            external_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let mut aliases = Vec::new();
                        if let Some(orig) =
                            details.original_name.as_deref().map(str::trim).filter(|s| {
                                !s.is_empty() && !s.eq_ignore_ascii_case(&details.title)
                            })
                        {
                            aliases.push(UpsertAliasInput {
                                alias: orig.to_string(),
                                language: details.original_language.clone(),
                                source: "tmdb".to_string(),
                            });
                        }
                        let needs_season_sync = !seasons_input.is_empty();
                        let synced_ok = !had_season_fetch_error.load(Ordering::Relaxed)
                            && details.seasons.is_empty()
                            && !needs_season_sync;
                        let item = self
                            .catalog
                            .upsert_series(UpsertSeriesInput {
                                media_type,
                                title: details.title,
                                year: details.year.or(fallback_year),
                                overview: details.overview,
                                status: Some(details.status),
                                poster_url: details.poster_url,
                                backdrop_url: details.backdrop_url,
                                runtime_mins: details.runtime_mins,
                                content_rating: details.content_rating,
                                original_language: details.original_language,
                                series_type,
                                broadcast_type: None,
                                network_name: details.network_name,
                                episode_ordering: EpisodeOrdering::TmdbAired,
                                tmdb_episode_group_id: None,
                                external_ids,
                                aliases,
                                genres: details.genres,
                                synced_now: synced_ok,
                            })
                            .await?;
                        let all_seasons_ok = !had_season_fetch_error.load(Ordering::Relaxed);
                        if needs_season_sync {
                            match self
                                .catalog
                                .sync_seasons_and_episodes(
                                    item.id,
                                    seasons_input,
                                    Some(&self.quality),
                                )
                                .await
                            {
                                Ok(_) if all_seasons_ok => {
                                    self.stamp_series_synced(item.id).await;
                                }
                                Ok(_) => {}
                                Err(err) => {
                                    tracing::warn!(
                                        media_item_id = %item.id,
                                        tmdb_id = tid,
                                        error = %redact_secrets_in_text(&err.to_string()),
                                        "failed syncing TMDB seasons/episodes during library scan"
                                    );
                                }
                            }
                        }
                        return Ok(Some((item.id, true)));
                    }
                    Err(err) => {
                        if cancel.is_cancelled() {
                            return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
                        }
                        tracing::warn!(
                            title = %fallback_title,
                            tmdb_id = tid,
                            error = %redact_secrets_in_text(&err.to_string()),
                            "failed fetching TMDB TV details during scan; creating unmatched item"
                        );
                    }
                }
            }
        }

        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
        }
        let item = self
            .catalog
            .upsert_series(UpsertSeriesInput {
                media_type,
                title: fallback_title.to_string(),
                year: fallback_year,
                overview: None,
                status: Some("continuing".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                series_type,
                broadcast_type: None,
                network_name: None,
                episode_ordering: EpisodeOrdering::TmdbAired,
                tmdb_episode_group_id: None,
                external_ids: Vec::new(),
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await?;
        Ok(Some((item.id, false)))
    }

    async fn stamp_series_synced(&self, media_item_id: MediaItemId) {
        let now = chrono::Utc::now().fixed_offset();
        let raw_id = media_item_id.as_i64();
        if let Err(err) = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    media_items::Entity::update_many()
                        .col_expr(media_items::Column::LastMetadataSyncAt, Expr::value(Some(now)))
                        .filter(media_items::Column::Id.eq(raw_id))
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                media_item_id = %media_item_id,
                error = %redact_secrets_in_text(&err.to_string()),
                "failed stamping last_metadata_sync_at after episode sync"
            );
        }
    }
}

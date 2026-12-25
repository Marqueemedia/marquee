//! TMDB/TVDB metadata matching, catalog upsert, and existing-target rematch for scans.
//!
//! Owns `match_and_upsert_discovered_{item,movie,series}`, `load_matched_item_ids`, and
//! `maybe_rematch_existing_target`. Does *not* own version-target creation/scanning
//! (`scanner::scan_indexing`), label picking (`scanner::label_picker`), or pure title scoring
//! (`scanner::tmdb_match`).
//! Invariants: fetches TVDB/TMDB details and seasons strictly outside DB write transactions;
//! honors `import_exclusions`; records accurate `episode_ordering` and `synced_now` flags; chunks
//! DB `IN` queries via `SCAN_DB_BATCH_CHUNK`; and redacts secrets from all upstream error logs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::join_all;
use marquee_db::entities::{media_external_ids, version_targets};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, SeriesType};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::metadata::{TmdbClient, TvdbClient};

use crate::catalog::{
    UpsertAliasInput, UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
};
use crate::error::CoreError;

use super::discovery::{extract_embedded_tmdb_id, extract_embedded_tvdb_id};
use super::types::LibraryScanReport;
use super::{SCAN_DB_BATCH_CHUNK, ScannerService};
use super::tmdb_match::{search_tmdb_id, search_tvdb_id};

const MAX_CONCURRENT_SCAN_SEASON_FETCHES: usize = 6;

impl ScannerService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn match_and_upsert_discovered_item(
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
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        if media_type == MediaType::Movie {
            self.match_and_upsert_discovered_movie(
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
                tmdb,
                excluded_tmdb_ids,
            )
            .await
        } else {
            self.match_and_upsert_discovered_series(
                media_type,
                default_episode_ordering,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
                embedded_tvdb_id,
                tmdb,
                tvdb,
                excluded_tmdb_ids,
            )
            .await
        }
    }

    async fn match_and_upsert_discovered_movie(
        &self,
        fallback_title: &str,
        fallback_year: Option<i32>,
        embedded_tmdb_id: Option<i32>,
        tmdb: Option<&TmdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        if let Some(client) = tmdb {
            let searched_tid = match search_tmdb_id(
                client,
                MediaType::Movie,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
            )
            .await
            {
                Ok(tid) => tid,
                Err(err) => {
                    tracing::warn!(
                        title = %fallback_title,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "failed searching TMDB for movie during scan; creating unmatched item"
                    );
                    None
                }
            };
            if let Some(tid) = searched_tid {
                if excluded_tmdb_ids.contains(&tid) {
                    tracing::info!(
                        title = %fallback_title,
                        tmdb_id = tid,
                        "skipping excluded movie during library scan"
                    );
                    return Ok(None);
                }
                match client.movie_details(tid).await {
                    Ok(details) => {
                        let mut external_ids =
                            vec![(ExternalIdProvider::TmdbMovie, details.tmdb_id.to_string())];
                        if let Some(ref imdb) = details.imdb_id {
                            external_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let mut aliases = Vec::new();
                        if let Some(orig) = details
                            .original_title
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&details.title))
                        {
                            aliases.push(UpsertAliasInput {
                                alias: orig.to_string(),
                                language: details.original_language.clone(),
                                source: "tmdb".to_string(),
                            });
                        }
                        let col_tmdb_id = details.collection_tmdb_id;
                        let item = self
                            .catalog
                            .upsert_movie(UpsertMovieInput {
                                title: details.title,
                                year: details.year.or(fallback_year),
                                overview: details.overview,
                                status: Some(details.status),
                                poster_url: details.poster_url,
                                backdrop_url: details.backdrop_url,
                                runtime_mins: details.runtime_mins,
                                content_rating: details.content_rating,
                                original_language: details.original_language,
                                collection_id: None,
                                in_cinemas_date: details.in_cinemas_date,
                                digital_release_date: details.digital_release_date,
                                physical_release_date: details.physical_release_date,
                                external_ids,
                                aliases,
                                genres: details.genres,
                                synced_now: true,
                            })
                            .await?;
                        if let Some(col_tid) = col_tmdb_id
                            && let Err(err) = self
                                .catalog
                                .ensure_collection_from_tmdb(client, col_tid)
                                .await
                        {
                            tracing::warn!(
                                media_item_id = %item.id,
                                collection_tmdb_id = col_tid,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "failed syncing collection during library scan"
                            );
                        }
                        return Ok(Some((item.id, true)));
                    }
                    Err(err) => {
                        tracing::warn!(
                            title = %fallback_title,
                            tmdb_id = tid,
                            error = %redact_secrets_in_text(&err.to_string()),
                            "failed fetching TMDB movie details during scan; creating unmatched item"
                        );
                    }
                }
            }
        }

        let item = self
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: fallback_title.to_string(),
                year: fallback_year,
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: Vec::new(),
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await?;
        Ok(Some((item.id, false)))
    }

    #[allow(clippy::too_many_arguments)]
    async fn match_and_upsert_discovered_series(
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
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        let series_type = if media_type == MediaType::Anime {
            SeriesType::Anime
        } else {
            SeriesType::Standard
        };

        // 1. TVDB-first matching for Series/Anime whenever TVDB is available — UNLESS the folder
        // explicitly embeds `{tmdb-...}` without `{tvdb-...}` (honor explicit TMDB tags rather than
        // fuzzy-searching TVDB and risking cross-wiring).
        let skip_fuzzy_tvdb_for_explicit_tmdb =
            embedded_tvdb_id.is_none() && embedded_tmdb_id.is_some();
        if !skip_fuzzy_tvdb_for_explicit_tmdb && let Some(tvdb_client) = tvdb {
            let searched_tvdb_id = match search_tvdb_id(
                tvdb_client,
                fallback_title,
                fallback_year,
                embedded_tvdb_id,
            )
            .await
            {
                Ok(id) => id,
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
                            && let Ok(fallback_eps) = tvdb_client
                                .series_episodes_in_language(tvdb_id, "default", lang)
                                .await
                        {
                            tvdb_eps_ok = true;
                            used_default_fallback = true;
                            tvdb_eps = fallback_eps;
                        }
                        // Persist the ordering matching the episode source actually fetched.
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
                                synced_now: tvdb_eps_ok && !seasons_input.is_empty(),
                            })
                            .await?;
                        if !seasons_input.is_empty()
                            && let Err(err) = self
                                .catalog
                                .sync_seasons_and_episodes(
                                    item.id,
                                    seasons_input,
                                    Some(&self.quality),
                                )
                                .await
                        {
                            tracing::warn!(
                                media_item_id = %item.id,
                                tvdb_id,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "failed syncing TVDB seasons/episodes during library scan"
                            );
                        }
                        return Ok(Some((item.id, true)));
                    }
                    Ok(None) => {}
                    Err(err) => {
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
            let searched_tid = match search_tmdb_id(
                client,
                media_type,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
            )
            .await
            {
                Ok(tid) => tid,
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
                match client.tv_details(tid).await {
                    Ok(details) => {
                        // Fetch season episodes concurrently (bounded semaphore) outside any DB transaction.
                        let semaphore =
                            tokio::sync::Semaphore::new(MAX_CONCURRENT_SCAN_SEASON_FETCHES);
                        let had_season_fetch_error = Arc::new(AtomicBool::new(false));
                        let seasons_input: Vec<UpsertSeasonInput> =
                        join_all(details.seasons.iter().map(|s| {
                            let sem = &semaphore;
                            let had_err = Arc::clone(&had_season_fetch_error);
                            async move {
                                let _permit = sem.acquire().await.ok();
                                let eps =
                                    match client.tv_season_episodes(tid, s.season_number).await {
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
                        let synced_ok = !had_season_fetch_error.load(Ordering::Relaxed)
                            && (details.seasons.is_empty() || !seasons_input.is_empty());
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
                        if !seasons_input.is_empty()
                            && let Err(err) = self
                                .catalog
                                .sync_seasons_and_episodes(
                                    item.id,
                                    seasons_input,
                                    Some(&self.quality),
                                )
                                .await
                        {
                            tracing::warn!(
                                media_item_id = %item.id,
                                tmdb_id = tid,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "failed syncing TMDB seasons/episodes during library scan"
                            );
                        }
                        return Ok(Some((item.id, true)));
                    }
                    Err(err) => {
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

    pub(super) async fn load_matched_item_ids(
        &self,
        targets: &[version_targets::Model],
        media_type: MediaType,
    ) -> HashSet<i64> {
        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let providers: Vec<&str> = if media_type == MediaType::Movie {
            vec![ExternalIdProvider::TmdbMovie.as_str()]
        } else {
            vec![
                ExternalIdProvider::TmdbTv.as_str(),
                ExternalIdProvider::Tvdb.as_str(),
            ]
        };
        let conn = self.db.read().conn();
        let mut matched = HashSet::new();
        for chunk in item_ids.chunks(SCAN_DB_BATCH_CHUNK) {
            if let Ok(rows) = media_external_ids::Entity::find()
                .select_only()
                .column(media_external_ids::Column::MediaItemId)
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_external_ids::Column::Provider.is_in(providers.clone()))
                .into_tuple::<i64>()
                .all(conn)
                .await
            {
                matched.extend(rows);
            }
        }
        matched
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn maybe_rematch_existing_target(
        &self,
        target: &version_targets::Model,
        media_type: MediaType,
        tmdb_client: Option<&TmdbClient>,
        tvdb_client: Option<&TvdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
        matched_items: &HashSet<i64>,
        attempted_rematch_items: &mut HashSet<i64>,
        report: &mut LibraryScanReport,
    ) {
        if matched_items.contains(&target.media_item_id)
            || !attempted_rematch_items.insert(target.media_item_id)
        {
            return;
        }
        let leaf_name = target
            .folder_path
            .rsplit('/')
            .next()
            .unwrap_or(&target.folder_path);
        let parent_name = target
            .folder_path
            .rsplit_once('/')
            .map(|(dir, _)| dir.rsplit('/').next().unwrap_or(dir));
        let parsed = parse_release_name(leaf_name);
        let parent_parsed = parent_name.map(parse_release_name);
        let title_hint = if !parsed.title.trim().is_empty() {
            parsed.title.as_str()
        } else if let Some(pt) = parent_parsed
            .as_ref()
            .map(|p| p.title.trim())
            .filter(|t| !t.is_empty())
        {
            pt
        } else {
            leaf_name
        };
        let year_hint = parsed
            .year
            .or_else(|| parent_parsed.as_ref().and_then(|p| p.year));
        let embedded_tvdb = extract_embedded_tvdb_id(leaf_name)
            .or_else(|| parent_name.and_then(extract_embedded_tvdb_id));
        let embedded_tmdb = extract_embedded_tmdb_id(leaf_name)
            .or_else(|| parent_name.and_then(extract_embedded_tmdb_id));

        // Prefer TVDB for Series/Anime when configured (unless an explicit `{tmdb-...}` folder tag
        // was provided without `{tvdb-...}`). Use the non-rescan rematch variant because this
        // scanner is already scanning the target inline.
        let skip_fuzzy_tvdb = embedded_tvdb.is_none() && embedded_tmdb.is_some();
        if !skip_fuzzy_tvdb
            && media_type != MediaType::Movie
            && let Some(tvdb) = tvdb_client
        {
            match search_tvdb_id(tvdb, title_hint, year_hint, embedded_tvdb).await {
                Ok(Some(tvdb_id)) => match self
                    .catalog
                    .rematch_media_item_by_external_id_without_rescan(
                        MediaItemId::new(target.media_item_id),
                        None,
                        Some(tvdb_id),
                        true,
                        Some(&self.quality),
                        &self.settings,
                    )
                    .await
                {
                    Ok(updated) => {
                        report.tmdb_matched += 1;
                        tracing::info!(
                            media_item_id = %updated.id,
                            original_media_item_id = target.media_item_id,
                            merged = updated.id.as_i64() != target.media_item_id,
                            tvdb_id,
                            folder = %target.folder_path,
                            "auto-matched previously unmatched series via TVDB"
                        );
                        return;
                    }
                    Err(err) => {
                        tracing::debug!(
                            media_item_id = target.media_item_id,
                            tvdb_id,
                            error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                            "skipping TVDB auto-rematch for existing item"
                        );
                    }
                },
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        media_item_id = target.media_item_id,
                        title = %title_hint,
                        error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                        "TVDB search failed during existing-target rematch"
                    );
                }
            }
        }

        let Some(client) = tmdb_client else {
            return;
        };
        let matched_tid = match search_tmdb_id(
            client,
            media_type,
            title_hint,
            year_hint,
            embedded_tmdb,
        )
        .await
        {
            Ok(tid) => tid,
            Err(err) => {
                tracing::warn!(
                    media_item_id = target.media_item_id,
                    title = %title_hint,
                    error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                    "TMDB search failed during existing-target rematch"
                );
                None
            }
        };

        if let Some(tid) = matched_tid
            && !excluded_tmdb_ids.contains(&tid)
        {
            match self
                .catalog
                .rematch_media_item_with_settings(
                    MediaItemId::new(target.media_item_id),
                    client,
                    tid,
                    true,
                    Some(&self.quality),
                    Some(&self.settings),
                )
                .await
            {
                Ok(updated) => {
                    report.tmdb_matched += 1;
                    tracing::info!(
                        media_item_id = %updated.id,
                        original_media_item_id = target.media_item_id,
                        merged = updated.id.as_i64() != target.media_item_id,
                        tmdb_id = tid,
                        folder = %target.folder_path,
                        "auto-matched previously unmatched item via TMDB"
                    );
                }
                Err(err) => {
                    tracing::debug!(
                        media_item_id = target.media_item_id,
                        tmdb_id = tid,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "skipping auto-rematch for existing item"
                    );
                }
            }
        }
    }
}

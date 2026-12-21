//! Series and anime metadata refresh, season/episode reconciliation, and ordering updates.
//!
//! Owns applying refreshed TMDB/TVDB/anime series metadata, season/episode upserts, and
//! `version_target_episodes` rollup recomputation. Does *not* own movie refresh (`refresh::movie`)
//! or external rating enrichment (`refresh::enrich`).
//! Invariant: all remote season/episode/anime correlation fetches complete outside DB write TXs.

use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::entities::{episodes, media_aliases, media_external_ids, seasons, series_details};
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, SeriesType};
use marquee_integrations::metadata::{TmdbClient, TvdbClient, TvdbEpisode, TvdbSeriesExtended};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use crate::catalog::CatalogService;
use crate::catalog::episodes::{
    apply_anime_episode_correlation_in_tx, sync_seasons_and_episodes_in_tx,
};
use crate::catalog::types::{AnimeMappingQuery, MediaItemDetail};
use crate::catalog::validation::{
    MAX_CONTENT_RATING_CHARS, MAX_IMAGE_URL_CHARS, MAX_LANGUAGE_CHARS, MAX_NETWORK_NAME_CHARS,
    clean_opt_len, clean_opt_text, clean_status, compute_sort_title, normalize_aliases,
    normalize_external_ids, normalize_genres, sanitize_title_for_sync, sync_aliases, sync_credits,
    sync_genres, upsert_external_ids,
};
use crate::error::CoreError;
use crate::quality::QualityService;
use crate::settings::SettingsService;

use super::enrich::{
    enrich_anime_xem_and_anilist, enrich_seasons_with_tvmaze, fetch_series_seasons_by_ordering,
    fetch_tvdb_seasons_from_extended, fetch_tvdb_seasons_from_extended_with_etag,
    group_tvdb_episodes_into_seasons,
};
use super::{
    RefreshedMediaFields, apply_refreshed_media_item_fields, collect_tmdb_aliases,
    detect_daily_series, maybe_merge_rematch_owner_in_tx,
    reclaim_orphaned_external_id_owners_in_tx, rescore_item_targets_in_tx,
};

impl CatalogService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn refresh_series_from_tmdb(
        &self,
        id: MediaItemId,
        existing: &MediaItemDetail,
        existing_tvdb_id: Option<i32>,
        existing_imdb_id: Option<String>,
        tmdb: &TmdbClient,
        tmdb_id: i32,
        is_rematch: bool,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
        now_utc: DateTime<Utc>,
        now: DateTime<FixedOffset>,
    ) -> Result<MediaItemId, CoreError> {
        let meta_settings = match settings {
            Some(s) => s.get_metadata().await.ok().map(|v| v.settings),
            None => None,
        };

        let details = tmdb
            .tv_details(tmdb_id)
            .await
            .map_err(|e| CoreError::External(e.to_string()))?;

        let (effective_ordering, effective_group_id) = if is_rematch {
            (EpisodeOrdering::TmdbAired, None)
        } else {
            existing
                .series_details
                .as_ref()
                .map(|sd| (sd.episode_ordering, sd.tmdb_episode_group_id.clone()))
                .unwrap_or((EpisodeOrdering::TmdbAired, None))
        };

        let effective_tvdb_id = details
            .tvdb_id
            .or_else(|| (!is_rematch).then_some(existing_tvdb_id).flatten());
        let effective_imdb_id = details
            .imdb_id
            .clone()
            .or_else(|| (!is_rematch).then_some(existing_imdb_id).flatten());

        // 1. Fetch episodes according to active series_details.episode_ordering (outside DB tx).
        let (mut seasons_input, full_sync_succeeded) = fetch_series_seasons_by_ordering(
            id,
            tmdb,
            tmdb_id,
            &details,
            effective_ordering,
            effective_group_id.as_deref(),
            effective_tvdb_id,
            meta_settings.as_ref(),
            settings,
        )
        .await?;

        // 2. Optional TVMaze enrichment for exact air_timestamps & broadcast/network info (non-fatal).
        let tvmaze = enrich_seasons_with_tvmaze(
            id,
            settings,
            meta_settings.as_ref(),
            effective_imdb_id.as_deref(),
            effective_tvdb_id,
            &details.title,
            &mut seasons_input,
        )
        .await;

        // 3. Lookup anime_id_mappings (filtered to non-movie types) to discover AniList/AniDB/MAL IDs.
        let mut sorted_mappings = self
            .lookup_anime_mappings_filtered(
                AnimeMappingQuery {
                    tmdb_id: Some(details.tmdb_id),
                    tvdb_id: effective_tvdb_id,
                    imdb_id: effective_imdb_id.clone(),
                    ..Default::default()
                },
                Some("series"),
            )
            .await
            .unwrap_or_default();
        sorted_mappings.sort_by_key(|m| {
            (
                m.season_tmdb.or(m.season_tvdb).unwrap_or(i32::MAX),
                m.anilist_id.unwrap_or(i32::MAX),
                m.id.as_i64(),
            )
        });

        let discovered_anilist_id = sorted_mappings.iter().find_map(|m| m.anilist_id);
        let discovered_anidb_id = sorted_mappings.iter().find_map(|m| m.anidb_id);
        let discovered_mal_id = sorted_mappings.iter().find_map(|m| m.mal_id);

        let mut raw_ext_ids = vec![(ExternalIdProvider::TmdbTv, details.tmdb_id.to_string())];
        if let Some(tvdb) = effective_tvdb_id {
            raw_ext_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
        }
        if let Some(ref imdb) = effective_imdb_id {
            raw_ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
        }
        if let Some(mz_id) = tvmaze.tvmaze_id {
            raw_ext_ids.push((ExternalIdProvider::Tvmaze, mz_id.to_string()));
        }
        if let Some(al) = discovered_anilist_id {
            raw_ext_ids.push((ExternalIdProvider::Anilist, al.to_string()));
        }
        if let Some(adb) = discovered_anidb_id {
            raw_ext_ids.push((ExternalIdProvider::Anidb, adb.to_string()));
        }
        if let Some(mal) = discovered_mal_id {
            raw_ext_ids.push((ExternalIdProvider::Mal, mal.to_string()));
        }
        let ext_ids = normalize_external_ids(&raw_ext_ids)?;

        let title = sanitize_title_for_sync(&details.title, &existing.title);
        let sort_title = compute_sort_title(&title);
        let status = clean_status(Some(&details.status));
        let overview = clean_opt_text(details.overview.clone());
        let poster_url = clean_opt_len(details.poster_url.clone(), MAX_IMAGE_URL_CHARS);
        let backdrop_url = clean_opt_len(details.backdrop_url.clone(), MAX_IMAGE_URL_CHARS);
        let content_rating =
            clean_opt_len(details.content_rating.clone(), MAX_CONTENT_RATING_CHARS);
        let original_language =
            clean_opt_len(details.original_language.clone(), MAX_LANGUAGE_CHARS);
        let runtime_mins = details.runtime_mins.filter(|&r| r >= 0);
        let cleaned_network =
            clean_opt_len(details.network_name.clone(), MAX_NETWORK_NAME_CHARS)
                .or(tvmaze.network_name);
        let genres = normalize_genres(&details.genres);

        let mut raw_aliases = collect_tmdb_aliases(
            &title,
            details.original_name.as_deref(),
            &original_language,
            &details.alternative_titles,
        );
        let auto_daily = existing.media_type != MediaType::Anime
            && detect_daily_series(details.show_type.as_deref(), &genres, &seasons_input);

        // 4. Optional TheXEM + AniList cour enrichment for anime/Japanese series (non-fatal).
        let is_anime_like = existing.media_type == MediaType::Anime
            || existing
                .series_details
                .as_ref()
                .is_some_and(|sd| sd.series_type == SeriesType::Anime)
            || original_language
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case("ja"))
            || !sorted_mappings.is_empty();

        let (xem_mappings, cour_contexts) = if is_anime_like {
            enrich_anime_xem_and_anilist(
                id,
                settings,
                &title,
                effective_tvdb_id,
                discovered_anidb_id,
                &sorted_mappings,
                &seasons_input,
                &mut raw_aliases,
            )
            .await
        } else {
            (Vec::new(), Vec::new())
        };

        let aliases = normalize_aliases(&raw_aliases);
        let rescore_files = is_rematch
            || existing.original_language != original_language
            || existing.runtime_mins != runtime_mins;

        let preloaded_ruleset = match quality {
            Some(qs) => Some(qs.compiled_ruleset().await?),
            None => None,
        };

        // Run metadata update, rematch cleanup, episode sync, anime correlation, and rollup
        // recomputation in ONE atomic write transaction.
        let new_tmdb_id = details.tmdb_id;
        let tvmaze_broadcast_type = tvmaze.broadcast_type;
        self.db
            .write_tx(|tx| {
                let title = title.clone();
                let sort_title = sort_title.clone();
                let status = status.clone();
                let overview = overview.clone();
                let poster_url = poster_url.clone();
                let backdrop_url = backdrop_url.clone();
                let content_rating = content_rating.clone();
                let original_language = original_language.clone();
                let cleaned_network = cleaned_network.clone();
                let tvmaze_broadcast_type = tvmaze_broadcast_type.clone();
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genres = genres.clone();
                let credits = details.credits.clone();
                let seasons_input = seasons_input.clone();
                let xem_mappings = xem_mappings.clone();
                let cour_contexts = cour_contexts.clone();
                let preloaded_ruleset = preloaded_ruleset.clone();
                let target_hooks = self.target_hooks.clone();
                let year = details.year;
                let tmdb_rating = details.vote_average;
                let tmdb_votes = details.vote_count;
                let existing_mt = existing.media_type;
                Box::pin(async move {
                    if let Some(dest_id) = maybe_merge_rematch_owner_in_tx(
                        tx,
                        id,
                        ExternalIdProvider::TmdbTv,
                        new_tmdb_id,
                        is_rematch,
                        merge_if_exists,
                        preloaded_ruleset.clone(),
                        now_utc,
                        &target_hooks,
                    )
                    .await?
                    {
                        return Ok::<MediaItemId, CoreError>(dest_id);
                    }

                    // Always reclaim 0-target ghost owners holding any of our external IDs so
                    // newly cross-linked IDs during normal refresh never abort with 409 Conflict.
                    reclaim_orphaned_external_id_owners_in_tx(tx, id.as_i64(), &ext_ids).await?;

                    // On non-rematch refreshes, skip secondary enrichment IDs already owned by
                    // another active media item instead of failing the whole metadata refresh.
                    let mut effective_ext_ids = ext_ids;
                    if !is_rematch {
                        let mut filtered = Vec::with_capacity(effective_ext_ids.len());
                        for (prov, val) in effective_ext_ids {
                            let is_secondary = matches!(
                                prov,
                                ExternalIdProvider::Imdb
                                    | ExternalIdProvider::Tvmaze
                                    | ExternalIdProvider::Anilist
                                    | ExternalIdProvider::Anidb
                                    | ExternalIdProvider::Mal
                            );
                            if is_secondary
                                && let Some(other) = media_external_ids::Entity::find()
                                    .filter(media_external_ids::Column::Provider.eq(prov.as_str()))
                                    .filter(media_external_ids::Column::ExternalId.eq(&val))
                                    .one(tx)
                                    .await?
                                && other.media_item_id != id.as_i64()
                            {
                                tracing::debug!(
                                    media_item_id = %id,
                                    provider = prov.as_str(),
                                    other_media_item_id = other.media_item_id,
                                    "skipping secondary external ID already owned by another active item"
                                );
                                continue;
                            }
                            filtered.push((prov, val));
                        }
                        effective_ext_ids = filtered;
                    }

                    apply_refreshed_media_item_fields(
                        tx,
                        id,
                        RefreshedMediaFields {
                            title,
                            sort_title,
                            year,
                            overview,
                            status,
                            poster_url,
                            backdrop_url,
                            runtime_mins,
                            content_rating,
                            tmdb_rating,
                            tmdb_votes,
                            original_language,
                        },
                        is_rematch,
                        false,
                        now,
                    )
                    .await?;

                    if is_rematch
                        || cleaned_network.is_some()
                        || tvmaze_broadcast_type.is_some()
                        || auto_daily
                    {
                        let detected_series_type = if existing_mt == MediaType::Anime {
                            SeriesType::Anime
                        } else if auto_daily {
                            SeriesType::Daily
                        } else {
                            SeriesType::Standard
                        };
                        if let Some(existing_sd) =
                            series_details::Entity::find_by_id(id.as_i64())
                                .one(tx)
                                .await?
                        {
                            let next_network = if is_rematch {
                                cleaned_network
                            } else {
                                cleaned_network.or(existing_sd.network_name.clone())
                            };
                            let next_broadcast = if is_rematch {
                                tvmaze_broadcast_type
                            } else {
                                tvmaze_broadcast_type.or(existing_sd.broadcast_type.clone())
                            };
                            let existing_is_standard =
                                existing_sd.series_type == SeriesType::Standard.as_str();
                            let mut sd_am: series_details::ActiveModel = existing_sd.into();
                            sd_am.network_name = Set(next_network);
                            sd_am.broadcast_type = Set(next_broadcast);
                            if is_rematch {
                                sd_am.series_type = Set(detected_series_type.as_str().to_string());
                                sd_am.episode_ordering =
                                    Set(EpisodeOrdering::TmdbAired.as_str().to_string());
                                sd_am.tmdb_episode_group_id = Set(None);
                            } else if auto_daily && existing_is_standard {
                                sd_am.series_type = Set(SeriesType::Daily.as_str().to_string());
                            }
                            sd_am.update(tx).await?;
                        } else {
                            series_details::ActiveModel {
                                media_item_id: Set(id.as_i64()),
                                series_type: Set(detected_series_type.as_str().to_string()),
                                broadcast_type: Set(tvmaze_broadcast_type),
                                network_name: Set(cleaned_network),
                                episode_ordering: Set(EpisodeOrdering::TmdbAired
                                    .as_str()
                                    .to_string()),
                                tmdb_episode_group_id: Set(None),
                            }
                            .insert(tx)
                            .await?;
                        }
                    }

                    upsert_external_ids(tx, id.as_i64(), &effective_ext_ids, is_rematch).await?;

                    if is_rematch {
                        media_aliases::Entity::delete_many()
                            .filter(media_aliases::Column::MediaItemId.eq(id.as_i64()))
                            .filter(media_aliases::Column::Source.ne("manual"))
                            .exec(tx)
                            .await?;
                        episodes::Entity::delete_many()
                            .filter(episodes::Column::MediaItemId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                        seasons::Entity::delete_many()
                            .filter(seasons::Column::MediaItemId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                    }

                    sync_aliases(tx, id.as_i64(), &aliases).await?;
                    sync_genres(tx, id.as_i64(), &genres).await?;
                    if !credits.is_empty() || is_rematch {
                        sync_credits(tx, id.as_i64(), &credits).await?;
                    }

                    if !seasons_input.is_empty() || is_rematch {
                        sync_seasons_and_episodes_in_tx(
                            tx,
                            id,
                            seasons_input,
                            preloaded_ruleset.clone(),
                            now_utc,
                            full_sync_succeeded && !is_rematch,
                            rescore_files,
                        )
                        .await?;
                    } else if rescore_files {
                        rescore_item_targets_in_tx(tx, id, preloaded_ruleset.clone(), true).await?;
                    }

                    if !xem_mappings.is_empty() || !cour_contexts.is_empty() {
                        let (_, air_ts_changed) = apply_anime_episode_correlation_in_tx(
                            tx,
                            id,
                            &xem_mappings,
                            &cour_contexts,
                            Some(effective_ordering),
                        )
                        .await?;
                        if air_ts_changed > 0 {
                            rescore_item_targets_in_tx(tx, id, preloaded_ruleset, false).await?;
                        }
                    }

                    Ok::<MediaItemId, CoreError>(id)
                })
            })
            .await
    }

    /// Refreshes a TV series or anime directly from TheTVDB v4 as the primary authority
    /// (zero TMDB requirement), while optionally performing a non-fatal TMDB backfill for
    /// unified cross-media `people` credits and `tmdb_rating` when TMDB is also available.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn refresh_series_from_tvdb(
        &self,
        id: MediaItemId,
        existing: &MediaItemDetail,
        existing_tmdb_id: Option<i32>,
        existing_imdb_id: Option<String>,
        tvdb: &TvdbClient,
        tvdb_id: i32,
        tmdb: Option<&TmdbClient>,
        is_rematch: bool,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
        now_utc: DateTime<Utc>,
        now: DateTime<FixedOffset>,
    ) -> Result<MediaItemId, CoreError> {
        let (surviving_id, _) = self
            .refresh_series_from_tvdb_with_prefetch(
                id,
                existing,
                existing_tmdb_id,
                existing_imdb_id,
                tvdb,
                tvdb_id,
                tmdb,
                is_rematch,
                merge_if_exists,
                quality,
                settings,
                now_utc,
                now,
                None,
                None,
            )
            .await?;
        Ok(surviving_id)
    }

    /// Same as [`Self::refresh_series_from_tvdb`], optionally reusing pre-fetched TVDB extended
    /// metadata and/or episodes (from an `ETag`/`If-None-Match` conditional fetch) to avoid
    /// duplicate HTTP requests, and returning any newly captured TVDB episode response `ETag`.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn refresh_series_from_tvdb_with_prefetch(
        &self,
        id: MediaItemId,
        existing: &MediaItemDetail,
        existing_tmdb_id: Option<i32>,
        existing_imdb_id: Option<String>,
        tvdb: &TvdbClient,
        tvdb_id: i32,
        tmdb: Option<&TmdbClient>,
        is_rematch: bool,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
        now_utc: DateTime<Utc>,
        now: DateTime<FixedOffset>,
        prefetched_ext: Option<TvdbSeriesExtended>,
        prefetched_episodes: Option<Vec<TvdbEpisode>>,
    ) -> Result<(MediaItemId, Option<String>), CoreError> {
        let meta_settings = match settings {
            Some(s) => s.get_metadata().await.ok().map(|v| v.settings),
            None => None,
        };

        let ext = match prefetched_ext {
            Some(ext) => ext,
            None => tvdb
                .series_extended(tvdb_id)
                .await
                .map_err(|e| CoreError::External(e.to_string()))?
                .ok_or_else(|| CoreError::NotFound(format!("TVDB series #{tvdb_id} not found")))?,
        };

        let (effective_ordering, effective_group_id) = if is_rematch {
            let preferred = match settings {
                Some(s) => s.default_episode_ordering().await,
                None => EpisodeOrdering::TvdbAired,
            };
            let rematch_ordering = match preferred {
                EpisodeOrdering::Absolute => EpisodeOrdering::Absolute,
                EpisodeOrdering::TmdbAired if tmdb.is_some() => EpisodeOrdering::TmdbAired,
                _ => EpisodeOrdering::TvdbAired,
            };
            (rematch_ordering, None)
        } else {
            existing
                .series_details
                .as_ref()
                .map(|sd| (sd.episode_ordering, sd.tmdb_episode_group_id.clone()))
                .unwrap_or((EpisodeOrdering::TvdbAired, None))
        };

        let effective_imdb_id = ext
            .imdb_id
            .clone()
            .or_else(|| (!is_rematch).then_some(existing_imdb_id).flatten());

        // Cross-link TMDB ID from TVDB remoteIds, existing external IDs, or optional TMDB /find.
        let mut effective_tmdb_id = ext
            .tmdb_id
            .or_else(|| (!is_rematch).then_some(existing_tmdb_id).flatten());
        if effective_tmdb_id.is_none()
            && let Some(tmdb_client) = tmdb
            && let Ok(Some(hit)) = tmdb_client.find_tv_by_tvdb_id(tvdb_id).await
            && hit.tmdb_id > 0
        {
            effective_tmdb_id = Some(hit.tmdb_id);
        }

        // Optional non-fatal TMDB enrichment for unified `people` credits, TMDB ratings,
        // fallback artwork, or explicit TMDB-specific episode orderings.
        let tmdb_details = if let (Some(tmdb_client), Some(tid)) = (tmdb, effective_tmdb_id) {
            tmdb_client.tv_details(tid).await.ok()
        } else {
            None
        };

        // 1. Fetch episodes according to active ordering (TVDB primary for TvdbAired/Absolute,
        // or non-pruning fallback when TMDB isn't available).
        let mut captured_eps_etag: Option<String> = None;
        let (mut seasons_input, full_sync_succeeded, correlation_ordering) = match effective_ordering
        {
            EpisodeOrdering::TmdbEpisodeGroup | EpisodeOrdering::TmdbAired => {
                if let (Some(tmdb_client), Some(tid), Some(details)) =
                    (tmdb, effective_tmdb_id, &tmdb_details)
                {
                    let (seasons, ok) = fetch_series_seasons_by_ordering(
                        id,
                        tmdb_client,
                        tid,
                        details,
                        effective_ordering,
                        effective_group_id.as_deref(),
                        Some(tvdb_id),
                        meta_settings.as_ref(),
                        settings,
                    )
                    .await?;
                    (seasons, ok, effective_ordering)
                } else {
                    let seasons = fetch_tvdb_seasons_from_extended(
                        tvdb,
                        tvdb_id,
                        &ext,
                        "default",
                        meta_settings.as_ref(),
                    )
                    .await?;
                    // Fallback across providers must NOT prune existing episodes/seasons.
                    (seasons, false, EpisodeOrdering::TvdbAired)
                }
            }
            EpisodeOrdering::Absolute => {
                let seasons = match prefetched_episodes {
                    Some(eps) if !eps.is_empty() => group_tvdb_episodes_into_seasons(&ext, eps),
                    _ => {
                        let (s, etag) = fetch_tvdb_seasons_from_extended_with_etag(
                            tvdb,
                            tvdb_id,
                            &ext,
                            "absolute",
                            meta_settings.as_ref(),
                        )
                        .await?;
                        captured_eps_etag = etag;
                        s
                    }
                };
                let ok = !seasons.is_empty();
                (seasons, ok, EpisodeOrdering::Absolute)
            }
            EpisodeOrdering::TvdbAired => {
                let seasons = match prefetched_episodes {
                    Some(eps) if !eps.is_empty() => group_tvdb_episodes_into_seasons(&ext, eps),
                    _ => {
                        let (s, etag) = fetch_tvdb_seasons_from_extended_with_etag(
                            tvdb,
                            tvdb_id,
                            &ext,
                            "default",
                            meta_settings.as_ref(),
                        )
                        .await?;
                        captured_eps_etag = etag;
                        s
                    }
                };
                let ok = !seasons.is_empty();
                (seasons, ok, EpisodeOrdering::TvdbAired)
            }
        };

        let title = sanitize_title_for_sync(&ext.name, &existing.title);
        let sort_title = compute_sort_title(&title);

        // 2. Optional TVMaze enrichment for exact air_timestamps & broadcast/network info (non-fatal).
        let tvmaze = enrich_seasons_with_tvmaze(
            id,
            settings,
            meta_settings.as_ref(),
            effective_imdb_id.as_deref(),
            Some(tvdb_id),
            &title,
            &mut seasons_input,
        )
        .await;

        // 3. Lookup anime_id_mappings to discover AniList/AniDB/MAL IDs.
        let mut sorted_mappings = self
            .lookup_anime_mappings_filtered(
                AnimeMappingQuery {
                    tmdb_id: effective_tmdb_id,
                    tvdb_id: Some(tvdb_id),
                    imdb_id: effective_imdb_id.clone(),
                    ..Default::default()
                },
                Some("series"),
            )
            .await
            .unwrap_or_default();
        sorted_mappings.sort_by_key(|m| {
            (
                m.season_tvdb.or(m.season_tmdb).unwrap_or(i32::MAX),
                m.anilist_id.unwrap_or(i32::MAX),
                m.id.as_i64(),
            )
        });

        let discovered_anilist_id = sorted_mappings.iter().find_map(|m| m.anilist_id);
        let discovered_anidb_id = sorted_mappings.iter().find_map(|m| m.anidb_id);
        let discovered_mal_id = sorted_mappings.iter().find_map(|m| m.mal_id);

        let mut raw_ext_ids = vec![(ExternalIdProvider::Tvdb, tvdb_id.to_string())];
        if let Some(tid) = effective_tmdb_id {
            raw_ext_ids.push((ExternalIdProvider::TmdbTv, tid.to_string()));
        }
        if let Some(ref imdb) = effective_imdb_id {
            raw_ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
        }
        if let Some(mz_id) = tvmaze.tvmaze_id {
            raw_ext_ids.push((ExternalIdProvider::Tvmaze, mz_id.to_string()));
        }
        if let Some(al) = discovered_anilist_id {
            raw_ext_ids.push((ExternalIdProvider::Anilist, al.to_string()));
        }
        if let Some(adb) = discovered_anidb_id {
            raw_ext_ids.push((ExternalIdProvider::Anidb, adb.to_string()));
        }
        if let Some(mal) = discovered_mal_id {
            raw_ext_ids.push((ExternalIdProvider::Mal, mal.to_string()));
        }
        let ext_ids = normalize_external_ids(&raw_ext_ids)?;

        let status = clean_status(
            ext.status
                .as_deref()
                .or_else(|| tmdb_details.as_ref().map(|d| d.status.as_str())),
        );
        let overview = clean_opt_text(
            ext.overview
                .clone()
                .or_else(|| tmdb_details.as_ref().and_then(|d| d.overview.clone())),
        );
        let poster_url = clean_opt_len(
            ext.poster_url
                .clone()
                .or_else(|| tmdb_details.as_ref().and_then(|d| d.poster_url.clone())),
            MAX_IMAGE_URL_CHARS,
        );
        let backdrop_url = clean_opt_len(
            ext.backdrop_url
                .clone()
                .or_else(|| tmdb_details.as_ref().and_then(|d| d.backdrop_url.clone())),
            MAX_IMAGE_URL_CHARS,
        );
        let content_rating = clean_opt_len(
            ext.content_rating
                .clone()
                .or_else(|| tmdb_details.as_ref().and_then(|d| d.content_rating.clone())),
            MAX_CONTENT_RATING_CHARS,
        );
        let original_language = clean_opt_len(
            ext.original_language.clone().or_else(|| {
                tmdb_details
                    .as_ref()
                    .and_then(|d| d.original_language.clone())
            }),
            MAX_LANGUAGE_CHARS,
        );
        let runtime_mins = ext
            .runtime_mins
            .or_else(|| tmdb_details.as_ref().and_then(|d| d.runtime_mins))
            .filter(|&r| r >= 0);
        let cleaned_network = clean_opt_len(
            ext.network_name
                .clone()
                .or_else(|| tmdb_details.as_ref().and_then(|d| d.network_name.clone())),
            MAX_NETWORK_NAME_CHARS,
        )
        .or(tvmaze.network_name);

        let genres = if !ext.genres.is_empty() {
            normalize_genres(&ext.genres)
        } else if let Some(ref td) = tmdb_details {
            normalize_genres(&td.genres)
        } else {
            Vec::new()
        };

        let mut raw_aliases: Vec<crate::catalog::types::UpsertAliasInput> = ext
            .aliases
            .iter()
            .filter(|a| !a.eq_ignore_ascii_case(&title))
            .map(|a| crate::catalog::types::UpsertAliasInput {
                alias: a.clone(),
                language: None,
                source: "tvdb".to_string(),
            })
            .collect();
        if let Some(ref td) = tmdb_details {
            raw_aliases.extend(collect_tmdb_aliases(
                &title,
                td.original_name.as_deref(),
                &original_language,
                &td.alternative_titles,
            ));
        }

        let auto_daily = existing.media_type != MediaType::Anime
            && detect_daily_series(
                tmdb_details.as_ref().and_then(|d| d.show_type.as_deref()),
                &genres,
                &seasons_input,
            );

        // 4. Optional TheXEM + AniList cour enrichment for anime/Japanese series (non-fatal).
        let is_anime_like = existing.media_type == MediaType::Anime
            || existing
                .series_details
                .as_ref()
                .is_some_and(|sd| sd.series_type == SeriesType::Anime)
            || original_language
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case("ja") || l.eq_ignore_ascii_case("jpn"))
            || !sorted_mappings.is_empty();

        let (xem_mappings, cour_contexts) = if is_anime_like {
            enrich_anime_xem_and_anilist(
                id,
                settings,
                &title,
                Some(tvdb_id),
                discovered_anidb_id,
                &sorted_mappings,
                &seasons_input,
                &mut raw_aliases,
            )
            .await
        } else {
            (Vec::new(), Vec::new())
        };

        let aliases = normalize_aliases(&raw_aliases);
        let rescore_files = is_rematch
            || existing.original_language != original_language
            || existing.runtime_mins != runtime_mins;

        let preloaded_ruleset = match quality {
            Some(qs) => Some(qs.compiled_ruleset().await?),
            None => None,
        };

        let credits = tmdb_details
            .as_ref()
            .map(|d| d.credits.clone())
            .unwrap_or_default();
        let tmdb_rating = tmdb_details.as_ref().and_then(|d| d.vote_average);
        let tmdb_votes = tmdb_details.as_ref().and_then(|d| d.vote_count);
        let year = ext
            .year
            .or_else(|| tmdb_details.as_ref().and_then(|d| d.year));
        let tvmaze_broadcast_type = tvmaze.broadcast_type;

        self.db
            .write_tx(|tx| {
                let title = title.clone();
                let sort_title = sort_title.clone();
                let status = status.clone();
                let overview = overview.clone();
                let poster_url = poster_url.clone();
                let backdrop_url = backdrop_url.clone();
                let content_rating = content_rating.clone();
                let original_language = original_language.clone();
                let cleaned_network = cleaned_network.clone();
                let tvmaze_broadcast_type = tvmaze_broadcast_type.clone();
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genres = genres.clone();
                let credits = credits.clone();
                let seasons_input = seasons_input.clone();
                let xem_mappings = xem_mappings.clone();
                let cour_contexts = cour_contexts.clone();
                let preloaded_ruleset = preloaded_ruleset.clone();
                let target_hooks = self.target_hooks.clone();
                let existing_mt = existing.media_type;
                Box::pin(async move {
                    if let Some(dest_id) = maybe_merge_rematch_owner_in_tx(
                        tx,
                        id,
                        ExternalIdProvider::Tvdb,
                        tvdb_id,
                        is_rematch,
                        merge_if_exists,
                        preloaded_ruleset.clone(),
                        now_utc,
                        &target_hooks,
                    )
                    .await?
                    {
                        return Ok::<MediaItemId, CoreError>(dest_id);
                    }
                    if let Some(tid) = effective_tmdb_id
                        && let Some(dest_id) = maybe_merge_rematch_owner_in_tx(
                            tx,
                            id,
                            ExternalIdProvider::TmdbTv,
                            tid,
                            is_rematch,
                            merge_if_exists,
                            preloaded_ruleset.clone(),
                            now_utc,
                            &target_hooks,
                        )
                        .await?
                    {
                        return Ok::<MediaItemId, CoreError>(dest_id);
                    }

                    // Always reclaim 0-target ghost owners holding any of our external IDs so
                    // newly cross-linked IDs during normal refresh never abort with 409 Conflict.
                    reclaim_orphaned_external_id_owners_in_tx(tx, id.as_i64(), &ext_ids).await?;

                    // On non-rematch refreshes, skip secondary enrichment IDs already owned by
                    // another active media item instead of failing the whole metadata refresh.
                    let mut effective_ext_ids = ext_ids;
                    if !is_rematch {
                        let mut filtered = Vec::with_capacity(effective_ext_ids.len());
                        for (prov, val) in effective_ext_ids {
                            let is_secondary = matches!(
                                prov,
                                ExternalIdProvider::Imdb
                                    | ExternalIdProvider::Tvmaze
                                    | ExternalIdProvider::Anilist
                                    | ExternalIdProvider::Anidb
                                    | ExternalIdProvider::Mal
                            );
                            if is_secondary
                                && let Some(other) = media_external_ids::Entity::find()
                                    .filter(media_external_ids::Column::Provider.eq(prov.as_str()))
                                    .filter(media_external_ids::Column::ExternalId.eq(&val))
                                    .one(tx)
                                    .await?
                                && other.media_item_id != id.as_i64()
                            {
                                tracing::debug!(
                                    media_item_id = %id,
                                    provider = prov.as_str(),
                                    other_media_item_id = other.media_item_id,
                                    "skipping secondary external ID already owned by another active item"
                                );
                                continue;
                            }
                            filtered.push((prov, val));
                        }
                        effective_ext_ids = filtered;
                    }

                    apply_refreshed_media_item_fields(
                        tx,
                        id,
                        RefreshedMediaFields {
                            title,
                            sort_title,
                            year,
                            overview,
                            status,
                            poster_url,
                            backdrop_url,
                            runtime_mins,
                            content_rating,
                            tmdb_rating,
                            tmdb_votes,
                            original_language,
                        },
                        is_rematch,
                        false,
                        now,
                    )
                    .await?;

                    let detected_series_type = if existing_mt == MediaType::Anime {
                        SeriesType::Anime
                    } else if auto_daily {
                        SeriesType::Daily
                    } else {
                        SeriesType::Standard
                    };
                    if let Some(existing_sd) =
                        series_details::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                    {
                        let next_network = if is_rematch {
                            cleaned_network
                        } else {
                            cleaned_network.or(existing_sd.network_name.clone())
                        };
                        let next_broadcast = if is_rematch {
                            tvmaze_broadcast_type
                        } else {
                            tvmaze_broadcast_type.or(existing_sd.broadcast_type.clone())
                        };
                        let existing_is_standard =
                            existing_sd.series_type == SeriesType::Standard.as_str();
                        let mut sd_am: series_details::ActiveModel = existing_sd.into();
                        sd_am.network_name = Set(next_network);
                        sd_am.broadcast_type = Set(next_broadcast);
                        if is_rematch {
                            sd_am.series_type = Set(detected_series_type.as_str().to_string());
                            sd_am.episode_ordering =
                                Set(effective_ordering.as_str().to_string());
                            sd_am.tmdb_episode_group_id = Set(None);
                        } else if auto_daily && existing_is_standard {
                            sd_am.series_type = Set(SeriesType::Daily.as_str().to_string());
                        }
                        sd_am.update(tx).await?;
                    } else {
                        series_details::ActiveModel {
                            media_item_id: Set(id.as_i64()),
                            series_type: Set(detected_series_type.as_str().to_string()),
                            broadcast_type: Set(tvmaze_broadcast_type),
                            network_name: Set(cleaned_network),
                            episode_ordering: Set(effective_ordering.as_str().to_string()),
                            tmdb_episode_group_id: Set(None),
                        }
                        .insert(tx)
                        .await?;
                    }

                    upsert_external_ids(tx, id.as_i64(), &effective_ext_ids, is_rematch).await?;

                    if is_rematch {
                        media_aliases::Entity::delete_many()
                            .filter(media_aliases::Column::MediaItemId.eq(id.as_i64()))
                            .filter(media_aliases::Column::Source.ne("manual"))
                            .exec(tx)
                            .await?;
                        episodes::Entity::delete_many()
                            .filter(episodes::Column::MediaItemId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                        seasons::Entity::delete_many()
                            .filter(seasons::Column::MediaItemId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                    }

                    sync_aliases(tx, id.as_i64(), &aliases).await?;
                    sync_genres(tx, id.as_i64(), &genres).await?;
                    if !credits.is_empty() || is_rematch {
                        sync_credits(tx, id.as_i64(), &credits).await?;
                    }

                    if !seasons_input.is_empty() || is_rematch {
                        sync_seasons_and_episodes_in_tx(
                            tx,
                            id,
                            seasons_input,
                            preloaded_ruleset.clone(),
                            now_utc,
                            full_sync_succeeded && !is_rematch,
                            rescore_files,
                        )
                        .await?;
                    } else if rescore_files {
                        rescore_item_targets_in_tx(tx, id, preloaded_ruleset.clone(), true).await?;
                    }

                    if !xem_mappings.is_empty() || !cour_contexts.is_empty() {
                        let (_, air_ts_changed) = apply_anime_episode_correlation_in_tx(
                            tx,
                            id,
                            &xem_mappings,
                            &cour_contexts,
                            Some(correlation_ordering),
                        )
                        .await?;
                        if air_ts_changed > 0 {
                            rescore_item_targets_in_tx(tx, id, preloaded_ruleset, false).await?;
                        }
                    }

                    Ok::<MediaItemId, CoreError>(id)
                })
            })
            .await
            .map(|surviving_id| (surviving_id, captured_eps_etag))
    }
}

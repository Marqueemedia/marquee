//! Series and anime metadata refresh, season/episode reconciliation, and ordering updates.
//!
//! Owns applying refreshed TMDB/TVDB/anime series metadata, season/episode upserts, and
//! `version_target_episodes` rollup recomputation. Does *not* own movie refresh (`refresh::movie`)
//! or external rating enrichment (`refresh::enrich`).
//! Invariant: all remote season/episode/anime correlation fetches complete outside DB write TXs.

use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::entities::{episodes, media_aliases, seasons, series_details};
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, SeriesType};
use marquee_integrations::metadata::TmdbClient;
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

                    if is_rematch {
                        reclaim_orphaned_external_id_owners_in_tx(tx, id.as_i64(), &ext_ids)
                            .await?;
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

                    upsert_external_ids(tx, id.as_i64(), &ext_ids, is_rematch).await?;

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
}

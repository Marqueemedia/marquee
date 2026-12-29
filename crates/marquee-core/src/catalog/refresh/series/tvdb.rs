//! TVDB-primary series and anime metadata refresh (`refresh_series_from_tvdb*`).
//!
//! Owns fetching TVDB v4 extended metadata/episodes (with optional prefetch reuse for ETag flows),
//! optional TMDB backfill, TVMaze/anime enrichment, and delegating writes to `series::persist`.
//! Does *not* own TMDB-primary refresh (`series::tmdb`).
//! Invariant: propagates `truncated` and fallback flags into `full_sync_succeeded` to protect pruning.


use chrono::{DateTime, FixedOffset, Utc};
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType};
use marquee_integrations::metadata::{TmdbClient, TvdbClient, TvdbEpisode, TvdbSeriesExtended};

use crate::catalog::CatalogService;
use crate::catalog::types::{AnimeMappingQuery, MediaItemDetail};
use crate::catalog::validation::{
    MAX_CONTENT_RATING_CHARS, MAX_IMAGE_URL_CHARS, MAX_LANGUAGE_CHARS, MAX_NETWORK_NAME_CHARS,
    clean_opt_len, clean_opt_text, clean_status, compute_sort_title, normalize_aliases,
    normalize_external_ids, normalize_genres, sanitize_title_for_sync,
};
use crate::error::CoreError;
use crate::quality::QualityService;
use crate::settings::SettingsService;

use crate::catalog::refresh::enrich::{
    enrich_anime_xem_and_anilist, enrich_seasons_with_tvmaze, fetch_series_seasons_by_ordering,
    fetch_tvdb_seasons_from_extended, fetch_tvdb_seasons_from_extended_with_etag,
    group_tvdb_episodes_into_seasons,
};
use crate::catalog::refresh::{
    RefreshedMediaFields, collect_tmdb_aliases,
    detect_daily_series,
};


use super::{SeriesRefreshPersistInput, is_anime_like_series};

impl CatalogService {

    /// Refreshes a TV series or anime directly from TheTVDB v4 as the primary authority
    /// (zero TMDB requirement), while optionally performing a non-fatal TMDB backfill for
    /// unified cross-media `people` credits and `tmdb_rating` when TMDB is also available.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::catalog::refresh) async fn refresh_series_from_tvdb(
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
    pub(in crate::catalog::refresh) async fn refresh_series_from_tvdb_with_prefetch(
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
        prefetched_episodes: Option<(Vec<TvdbEpisode>, bool)>,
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
                .map_err(|e| {
                    CoreError::External(marquee_integrations::http::redact_secrets_in_text(
                        &e.to_string(),
                    ))
                })?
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
                let (seasons, full_sync_ok) = match prefetched_episodes {
                    Some((eps, truncated)) if !eps.is_empty() => {
                        let s = group_tvdb_episodes_into_seasons(&ext, eps);
                        let ok = !truncated && !s.is_empty();
                        (s, ok)
                    }
                    _ => {
                        let (s, etag, ok) = fetch_tvdb_seasons_from_extended_with_etag(
                            tvdb,
                            tvdb_id,
                            &ext,
                            "absolute",
                            meta_settings.as_ref(),
                        )
                        .await?;
                        captured_eps_etag = etag;
                        (s, ok)
                    }
                };
                (seasons, full_sync_ok, EpisodeOrdering::Absolute)
            }
            EpisodeOrdering::TvdbAired => {
                let (seasons, full_sync_ok) = match prefetched_episodes {
                    Some((eps, truncated)) if !eps.is_empty() => {
                        let s = group_tvdb_episodes_into_seasons(&ext, eps);
                        let ok = !truncated && !s.is_empty();
                        (s, ok)
                    }
                    _ => {
                        let (s, etag, ok) = fetch_tvdb_seasons_from_extended_with_etag(
                            tvdb,
                            tvdb_id,
                            &ext,
                            "default",
                            meta_settings.as_ref(),
                        )
                        .await?;
                        captured_eps_etag = etag;
                        (s, ok)
                    }
                };
                (seasons, full_sync_ok, EpisodeOrdering::TvdbAired)
            }
        };

        let title = sanitize_title_for_sync(&ext.name, &existing.title);
        let sort_title = compute_sort_title(&title);

        // 2. Optional TVMaze enrichment for exact air_timestamps & broadcast/network info (non-fatal).
        // Skip for ended shows that already have network info and full episode air timestamps.
        let already_complete_ended = ext
            .status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("ended"))
            && existing
                .series_details
                .as_ref()
                .is_some_and(|sd| sd.network_name.is_some())
            && !existing.seasons.is_empty()
            && existing
                .seasons
                .iter()
                .flat_map(|s| s.episodes.iter())
                .filter(|e| e.season_number > 0)
                .all(|e| e.air_timestamp.is_some());
        let tvmaze = if already_complete_ended && !is_rematch {
            crate::catalog::refresh::enrich::TvMazeEnrichment {
                tvmaze_id: None,
                broadcast_type: None,
                network_name: None,
            }
        } else {
            enrich_seasons_with_tvmaze(
                id,
                settings,
                meta_settings.as_ref(),
                effective_imdb_id.as_deref(),
                Some(tvdb_id),
                &title,
                &mut seasons_input,
            )
            .await
        };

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
        let banner_url = clean_opt_len(ext.banner_url.clone(), MAX_IMAGE_URL_CHARS);
        let clearlogo_url = clean_opt_len(
            ext.clearlogo_url
                .clone()
                .or_else(|| tmdb_details.as_ref().and_then(|d| d.clearlogo_url.clone())),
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
        let original_title = clean_opt_len(
            ext.original_name
                .clone()
                .or_else(|| tmdb_details.as_ref().and_then(|d| d.original_name.clone())),
            crate::catalog::validation::MAX_TITLE_CHARS,
        );
        let air_time = clean_opt_len(ext.airs_time.clone(), 64);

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
        let is_anime_like = is_anime_like_series(
            existing,
            original_language.as_deref(),
            !sorted_mappings.is_empty(),
        );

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

        let mut rematch_merge_keys = vec![(ExternalIdProvider::Tvdb, tvdb_id)];
        if let Some(tid) = effective_tmdb_id {
            rematch_merge_keys.push((ExternalIdProvider::TmdbTv, tid));
        }

        self.persist_refreshed_series(SeriesRefreshPersistInput {
            id,
            existing_media_type: existing.media_type,
            rematch_merge_keys,
            fields: RefreshedMediaFields {
                title,
                original_title,
                sort_title,
                year,
                overview,
                status,
                poster_url,
                backdrop_url,
                banner_url,
                clearlogo_url,
                runtime_mins,
                content_rating,
                tmdb_rating,
                tmdb_votes,
                original_language,
            },
            ext_ids,
            aliases,
            genres,
            credits,
            seasons_input,
            xem_mappings,
            cour_contexts,
            cleaned_network,
            air_time,
            tvmaze_broadcast_type,
            auto_daily,
            always_upsert_series_details: true,
            rematch_ordering: effective_ordering,
            correlation_ordering,
            is_rematch,
            merge_if_exists,
            full_sync_succeeded,
            rescore_files,
            preloaded_ruleset,
            now_utc,
            now,
        })
        .await
        .map(|surviving_id| (surviving_id, captured_eps_etag))
    }
}


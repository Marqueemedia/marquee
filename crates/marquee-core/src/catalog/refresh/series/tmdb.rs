//! TMDB-primary series and anime metadata refresh (`refresh_series_from_tmdb`).
//!
//! Owns fetching TMDB TV details, resolving ordering/episodes, optional TVMaze/anime enrichment,
//! and delegating DB persistence to `series::persist`. Does *not* own TVDB-primary refresh (`series::tvdb`).
//! Invariant: all external HTTP requests finish prior to opening the DB write transaction.


use chrono::{DateTime, FixedOffset, Utc};
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType};
use marquee_integrations::metadata::TmdbClient;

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
};
use crate::catalog::refresh::{
    RefreshedMediaFields, collect_tmdb_aliases,
    detect_daily_series,
};


use super::{SeriesRefreshPersistInput, is_anime_like_series};

impl CatalogService {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::catalog::refresh) async fn refresh_series_from_tmdb(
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
            .map_err(|e| {
                CoreError::External(marquee_integrations::http::redact_secrets_in_text(
                    &e.to_string(),
                ))
            })?;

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
        let original_title = clean_opt_len(
            details.original_name.clone(),
            crate::catalog::validation::MAX_TITLE_CHARS,
        );
        let sort_title = compute_sort_title(&title);
        let status = clean_status(Some(&details.status));
        let overview = clean_opt_text(details.overview.clone());
        let poster_url = clean_opt_len(details.poster_url.clone(), MAX_IMAGE_URL_CHARS);
        let backdrop_url = clean_opt_len(details.backdrop_url.clone(), MAX_IMAGE_URL_CHARS);
        let clearlogo_url = clean_opt_len(details.clearlogo_url.clone(), MAX_IMAGE_URL_CHARS);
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
        self.persist_refreshed_series(SeriesRefreshPersistInput {
            id,
            existing_media_type: existing.media_type,
            rematch_merge_keys: vec![(ExternalIdProvider::TmdbTv, details.tmdb_id)],
            fields: RefreshedMediaFields {
                title,
                original_title,
                sort_title,
                year: details.year,
                overview,
                status,
                poster_url,
                backdrop_url,
                banner_url: None,
                clearlogo_url,
                runtime_mins,
                content_rating,
                tmdb_rating: details.vote_average,
                tmdb_votes: details.vote_count,
                original_language,
            },
            ext_ids,
            aliases,
            genres,
            credits: details.credits,
            seasons_input,
            xem_mappings,
            cour_contexts,
            cleaned_network,
            air_time: None,
            tvmaze_broadcast_type: tvmaze.broadcast_type,
            auto_daily,
            always_upsert_series_details: false,
            rematch_ordering: EpisodeOrdering::TmdbAired,
            correlation_ordering: effective_ordering,
            is_rematch,
            merge_if_exists,
            full_sync_succeeded,
            rescore_files,
            preloaded_ruleset,
            now_utc,
            now,
        })
        .await
    }
}

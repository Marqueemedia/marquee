//! Catalog metadata enrichment helpers (IMDb ratings, aliases, credits, and anime mapping sync).
//!
//! Owns `apply_imdb_ratings`, `list_imdb_rating_targets`, alias/credit sync helpers, and
//! external-ID upsert utilities shared across movie and series refresh paths. Does *not* own
//! full media item refresh orchestration (`refresh::mod`).
//! Invariant: `apply_imdb_ratings` batches lookups via `select_only` + `is_in` and updates only changed rows.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::Utc;
use futures::future::join_all;
use marquee_domain::{EpisodeOrdering, MediaItemId};
use marquee_integrations::metadata::{
    AnimeCourContext, TmdbClient, TmdbSeasonSummary, TmdbTvDetails, XemEpisodeMapping,
    collect_unique_aliases,
};

use crate::catalog::types::{
    AnimeMappingView, UpsertAliasInput, UpsertEpisodeInput, UpsertSeasonInput,
};
use crate::catalog::validation::{
    MAX_BROADCAST_TYPE_CHARS, MAX_NETWORK_NAME_CHARS, clean_opt_len,
};
use crate::error::CoreError;
use crate::settings::{MetadataSettings, SettingsService};

const MAX_CONCURRENT_SEASON_FETCHES: usize = 6;
const MAX_ANILIST_COURS_PER_REFRESH: usize = 8;

pub(super) async fn fetch_tmdb_aired_seasons(
    tmdb: &TmdbClient,
    tmdb_id: i32,
    seasons_meta: &[TmdbSeasonSummary],
) -> Result<Vec<UpsertSeasonInput>, CoreError> {
    let semaphore = tokio::sync::Semaphore::new(MAX_CONCURRENT_SEASON_FETCHES);
    let season_results = join_all(seasons_meta.iter().map(|s| {
        let sem = &semaphore;
        async move {
            let _permit = sem
                .acquire()
                .await
                .map_err(|_| CoreError::Internal(anyhow::anyhow!("season fetch semaphore closed")))?;
            let eps = tmdb
                .tv_season_episodes(tmdb_id, s.season_number)
                .await
                .map_err(|e| {
                    CoreError::External(format!("TMDB season {} fetch failed: {e}", s.season_number))
                })?;
            Ok::<UpsertSeasonInput, CoreError>(UpsertSeasonInput {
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
            })
        }
    }))
    .await;

    let mut seasons_input = Vec::with_capacity(season_results.len());
    for res in season_results {
        seasons_input.push(res?);
    }
    Ok(seasons_input)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn fetch_series_seasons_by_ordering(
    id: MediaItemId,
    tmdb: &TmdbClient,
    tmdb_id: i32,
    details: &TmdbTvDetails,
    effective_ordering: EpisodeOrdering,
    effective_group_id: Option<&str>,
    effective_tvdb_id: Option<i32>,
    meta_settings: Option<&MetadataSettings>,
    settings: Option<&SettingsService>,
) -> Result<(Vec<UpsertSeasonInput>, bool), CoreError> {
    match effective_ordering {
        EpisodeOrdering::TmdbEpisodeGroup => {
            if let Some(group_id) = effective_group_id {
                let group_details = tmdb
                    .tv_episode_group_details(group_id)
                    .await
                    .map_err(|e| {
                        CoreError::External(format!(
                            "TMDB episode group '{group_id}' fetch failed: {e}"
                        ))
                    })?;
                let mapped = group_details
                    .groups
                    .into_iter()
                    .map(|g| UpsertSeasonInput {
                        season_number: g.order,
                        name: (!g.name.trim().is_empty()).then_some(g.name),
                        overview: None,
                        poster_url: None,
                        air_date: None,
                        episodes: g
                            .episodes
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
                    })
                    .collect();
                Ok((mapped, true))
            } else {
                Ok((
                    fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons).await?,
                    true,
                ))
            }
        }
        EpisodeOrdering::TvdbAired => {
            let tvdb_client = match settings {
                Some(s) => s.tvdb_client().await.ok(),
                None => None,
            };
            if let (Some(tvdb), Some(tid)) = (tvdb_client, effective_tvdb_id) {
                let lang = meta_settings
                    .map(|m| m.prefer_english_titles)
                    .unwrap_or(true)
                    .then_some("eng");
                match tvdb.series_episodes_in_language(tid, "default", lang).await {
                    Ok(tvdb_eps) if !tvdb_eps.is_empty() => {
                        let tmdb_seasons_by_num: HashMap<i32, &_> = details
                            .seasons
                            .iter()
                            .map(|s| (s.season_number, s))
                            .collect();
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
                        let mapped = grouped
                            .into_iter()
                            .map(|(snum, eps)| {
                                let meta = tmdb_seasons_by_num.get(&snum);
                                UpsertSeasonInput {
                                    season_number: snum,
                                    name: meta.and_then(|m| m.name.clone()),
                                    overview: meta.and_then(|m| m.overview.clone()),
                                    poster_url: meta.and_then(|m| m.poster_url.clone()),
                                    air_date: meta.and_then(|m| m.air_date.clone()),
                                    episodes: eps,
                                }
                            })
                            .collect();
                        Ok((mapped, true))
                    }
                    Ok(_) => Ok((
                        fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons).await?,
                        false,
                    )),
                    Err(err) => {
                        tracing::warn!(
                            media_item_id = %id,
                            tvdb_id = tid,
                            error = %err,
                            "TVDB episode fetch failed under tvdb_aired ordering; falling back to TMDB without pruning"
                        );
                        Ok((
                            fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons).await?,
                            false,
                        ))
                    }
                }
            } else {
                Ok((
                    fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons).await?,
                    true,
                ))
            }
        }
        EpisodeOrdering::TmdbAired | EpisodeOrdering::Absolute => Ok((
            fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons).await?,
            true,
        )),
    }
}

pub(super) struct TvMazeEnrichment {
    pub(super) tvmaze_id: Option<i64>,
    pub(super) broadcast_type: Option<String>,
    pub(super) network_name: Option<String>,
}

pub(super) async fn enrich_seasons_with_tvmaze(
    id: MediaItemId,
    settings: Option<&SettingsService>,
    meta_settings: Option<&MetadataSettings>,
    effective_imdb_id: Option<&str>,
    effective_tvdb_id: Option<i32>,
    show_title: &str,
    seasons_input: &mut [UpsertSeasonInput],
) -> TvMazeEnrichment {
    let mut out = TvMazeEnrichment {
        tvmaze_id: None,
        broadcast_type: None,
        network_name: None,
    };
    let (Some(s), true) = (settings, meta_settings.is_none_or(|m| m.tvmaze_enabled)) else {
        return out;
    };
    let Ok(tvmaze) = s.tvmaze_client() else {
        return out;
    };
    match tvmaze
        .fetch_show_and_episodes(effective_imdb_id, effective_tvdb_id, show_title)
        .await
    {
        Ok(Some((mz_meta, mz_eps))) => {
            out.tvmaze_id = Some(mz_meta.tvmaze_id);
            out.broadcast_type = clean_opt_len(mz_meta.broadcast_type, MAX_BROADCAST_TYPE_CHARS);
            out.network_name = clean_opt_len(mz_meta.network_name, MAX_NETWORK_NAME_CHARS);
            type TvMazeAirPair = (Option<chrono::DateTime<Utc>>, Option<i32>);
            let mut mz_by_pair: HashMap<(i32, i32), TvMazeAirPair> =
                HashMap::with_capacity(mz_eps.len());
            let mut mz_by_date: HashMap<String, Option<TvMazeAirPair>> =
                HashMap::with_capacity(mz_eps.len());
            for e in mz_eps {
                let val = (e.air_timestamp, e.runtime_mins);
                mz_by_pair.insert((e.season, e.episode), val);
                if let Some(ad) = e.air_date {
                    mz_by_date
                        .entry(ad)
                        .and_modify(|slot| *slot = None)
                        .or_insert(Some(val));
                }
            }
            for season in seasons_input {
                for ep in &mut season.episodes {
                    let matched = mz_by_pair
                        .get(&(season.season_number, ep.episode_number))
                        .copied()
                        .or_else(|| {
                            ep.air_date
                                .as_deref()
                                .and_then(|d| mz_by_date.get(d.trim()).and_then(|v| *v))
                        });
                    if let Some((air_ts, runtime)) = matched {
                        if air_ts.is_some() {
                            ep.air_timestamp = air_ts;
                        }
                        if ep.runtime_mins.is_none() && runtime.is_some() {
                            ep.runtime_mins = runtime;
                        }
                    }
                }
            }
        }
        Ok(None) => {}
        Err(err) => {
            tracing::debug!(
                media_item_id = %id,
                error = %err,
                "TVMaze enrichment failed during metadata refresh (non-fatal)"
            );
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn enrich_anime_xem_and_anilist(
    id: MediaItemId,
    settings: Option<&SettingsService>,
    title: &str,
    effective_tvdb_id: Option<i32>,
    discovered_anidb_id: Option<i32>,
    sorted_mappings: &[AnimeMappingView],
    seasons_input: &[UpsertSeasonInput],
    raw_aliases: &mut Vec<UpsertAliasInput>,
) -> (Vec<XemEpisodeMapping>, Vec<AnimeCourContext>) {
    let mut xem_mappings: Vec<XemEpisodeMapping> = Vec::new();
    let mut cour_contexts: Vec<AnimeCourContext> = Vec::new();
    let Some(s) = settings else {
        return (xem_mappings, cour_contexts);
    };
    let Ok(anime_client) = s.anime_client() else {
        return (xem_mappings, cour_contexts);
    };

    if let Some(tvdb) = effective_tvdb_id {
        match anime_client.fetch_xem_by_tvdb(tvdb).await {
            Ok(rows) => xem_mappings = rows,
            Err(err) => {
                tracing::debug!(
                    media_item_id = %id,
                    tvdb_id = tvdb,
                    error = %err,
                    "TheXEM lookup by TVDB failed (non-fatal)"
                );
            }
        }
    }
    if xem_mappings.is_empty()
        && let Some(adb) = discovered_anidb_id
    {
        match anime_client.fetch_xem_by_anidb(adb).await {
            Ok(rows) => xem_mappings = rows,
            Err(err) => {
                tracing::debug!(
                    media_item_id = %id,
                    anidb_id = adb,
                    error = %err,
                    "TheXEM lookup by AniDB failed (non-fatal)"
                );
            }
        }
    }

    let regular_season_count = seasons_input
        .iter()
        .filter(|s| s.season_number > 0)
        .map(|s| s.season_number)
        .collect::<BTreeSet<_>>()
        .len();
    let mut seen_anilist = BTreeSet::new();
    let unique_cour_mappings: Vec<_> = sorted_mappings
        .iter()
        .filter(|m| {
            m.anilist_id
                .is_some_and(|al| al > 0 && seen_anilist.insert(al))
        })
        .take(MAX_ANILIST_COURS_PER_REFRESH)
        .collect();

    for m in &unique_cour_mappings {
        let Some(al_id) = m.anilist_id else {
            continue;
        };
        match anime_client.fetch_anilist_by_id(al_id).await {
            Ok(Some(info)) => {
                for alias in collect_unique_aliases(&info, &[]) {
                    if !alias.eq_ignore_ascii_case(title) {
                        raw_aliases.push(UpsertAliasInput {
                            alias,
                            language: None,
                            source: "anilist".to_string(),
                        });
                    }
                }
                let verified_season_one = unique_cour_mappings.len() == 1
                    && regular_season_count == 1
                    && m.season_tmdb.is_none()
                    && m.season_tvdb.is_none();
                cour_contexts.push(AnimeCourContext {
                    anilist_id: al_id,
                    season_tmdb: m.season_tmdb,
                    season_tvdb: m.season_tvdb,
                    episode_count: info.episodes,
                    next_airing: info.next_airing,
                    verified_season_one,
                });
            }
            Ok(None) => {}
            Err(err) => {
                tracing::debug!(
                    media_item_id = %id,
                    anilist_id = al_id,
                    error = %err,
                    "AniList cour lookup failed (non-fatal)"
                );
            }
        }
    }

    (xem_mappings, cour_contexts)
}

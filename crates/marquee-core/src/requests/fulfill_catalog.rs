//! Catalog item creation and TMDB/TVDB metadata hydration for approved media requests.
//!
//! Owns `ensure_catalog_item_for_request` and `tmdb_aliases_to_inputs` inside `RequestService`.
//! Does *not* own request routing, version target creation, or search job enqueueing (`requests::fulfill`).
//! Invariant: external TMDB/TVDB fetches run outside DB write transactions; creates catalog items
//! via `CatalogService` contracts rather than raw SQL.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;

use marquee_db::entities::{media_external_ids, media_requests};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, SeriesType,
};
use marquee_integrations::metadata::{TmdbEpisodeSummary, TmdbMovieDetails, TmdbTvDetails};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::catalog::{
    UpsertAliasInput, UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
    detect_daily_series,
};
use crate::error::CoreError;
use crate::requests::RequestService;

fn tmdb_aliases_to_inputs(
    title: &str,
    original_title: Option<&str>,
    original_language: Option<&str>,
    alternative_titles: Vec<String>,
) -> Vec<UpsertAliasInput> {
    let mut out = Vec::new();
    if let Some(orig) = original_title.map(str::trim).filter(|s| !s.is_empty())
        && !orig.eq_ignore_ascii_case(title.trim())
    {
        out.push(UpsertAliasInput {
            alias: orig.to_string(),
            language: original_language.map(str::to_string),
            source: "tmdb".to_string(),
        });
    }
    for alt in alternative_titles {
        let trimmed = alt.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(title.trim()) {
            out.push(UpsertAliasInput {
                alias: trimmed.to_string(),
                language: None,
                source: "tmdb".to_string(),
            });
        }
    }
    out
}

impl RequestService {
    pub(super) async fn ensure_catalog_item_for_request(
        &self,
        req: &media_requests::Model,
        media_type: MediaType,
        requested_seasons: &[i32],
    ) -> Result<(MediaItemId, MediaType), CoreError> {
        let provider = ExternalIdProvider::tmdb_for(media_type);
        let mut existing_id = if req.tmdb_id > 0 {
            media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(req.tmdb_id.to_string()))
                .one(self.db.read().conn())
                .await?
                .map(|row| MediaItemId::new(row.media_item_id))
        } else {
            None
        };
        if existing_id.is_none()
            && media_type != MediaType::Movie
            && let Some(tvdb_id) = req.tvdb_id.filter(|&v| v > 0)
        {
            existing_id = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::Tvdb.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(tvdb_id.to_string()))
                .one(self.db.read().conn())
                .await?
                .map(|row| MediaItemId::new(row.media_item_id));
        }

        if let Some(mid) = existing_id {
            let actual_media_type =
                marquee_db::entities::media_items::Entity::find_by_id(mid.as_i64())
                    .one(self.db.read().conn())
                    .await?
                    .and_then(|m| MediaType::from_str(&m.media_type).ok())
                    .unwrap_or(media_type);
            return Ok((mid, actual_media_type));
        }

        // Best-effort TMDB fetch outside any DB transaction.
        match media_type {
            MediaType::Movie => {
                let tmdb_movie: Option<TmdbMovieDetails> =
                    if let Ok(client) = self.settings.tmdb_client().await {
                        client.movie_details(req.tmdb_id).await.ok()
                    } else {
                        None
                    };
                let input = if let Some(d) = tmdb_movie {
                    let mut ext_ids = vec![(ExternalIdProvider::TmdbMovie, d.tmdb_id.to_string())];
                    if let Some(ref imdb) = d.imdb_id {
                        ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                    }
                    let aliases = tmdb_aliases_to_inputs(
                        &d.title,
                        d.original_title.as_deref(),
                        d.original_language.as_deref(),
                        d.alternative_titles,
                    );
                    UpsertMovieInput {
                        title: d.title,
                        year: d.year.or(req.year),
                        overview: d.overview,
                        status: Some(d.status),
                        poster_url: d.poster_url.or_else(|| req.poster_url.clone()),
                        backdrop_url: d.backdrop_url,
                        runtime_mins: d.runtime_mins,
                        content_rating: d.content_rating,
                        original_language: d.original_language,
                        collection_id: None,
                        in_cinemas_date: d.in_cinemas_date,
                        digital_release_date: d.digital_release_date,
                        physical_release_date: d.physical_release_date,
                        external_ids: ext_ids,
                        aliases,
                        genres: d.genres,
                        synced_now: true,
                    }
                } else {
                    let mut ext_ids = vec![(ExternalIdProvider::TmdbMovie, req.tmdb_id.to_string())];
                    if let Some(ref imdb) = req.imdb_id {
                        ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                    }
                    UpsertMovieInput {
                        title: req.title.clone(),
                        year: req.year,
                        overview: None,
                        status: Some("released".to_string()),
                        poster_url: req.poster_url.clone(),
                        backdrop_url: None,
                        runtime_mins: None,
                        content_rating: None,
                        original_language: None,
                        collection_id: None,
                        in_cinemas_date: None,
                        digital_release_date: None,
                        physical_release_date: None,
                        external_ids: ext_ids,
                        aliases: Vec::new(),
                        genres: Vec::new(),
                        synced_now: false,
                    }
                };
                let detail = self.catalog.upsert_movie(input).await?;
                Ok((detail.id, MediaType::Movie))
            }
            MediaType::Series | MediaType::Anime => {
                let default_ordering = self.settings.default_episode_ordering().await;
                let tvdb_opt = self.settings.tvdb_client().await.ok();
                let tmdb_opt = self.settings.tmdb_client().await.ok();

                let series_type = if media_type == MediaType::Anime {
                    SeriesType::Anime
                } else {
                    SeriesType::Standard
                };

                // Prefer TVDB v4 when available and either default ordering is TVDB-backed or TMDB
                // is unconfigured, so TVDB-only installs and TVDB-default relay installs populate
                // matching episodes immediately on fulfillment.
                let prefer_tvdb = tvdb_opt.is_some()
                    && (matches!(
                        default_ordering,
                        EpisodeOrdering::TvdbAired | EpisodeOrdering::Absolute
                    ) || tmdb_opt.is_none());

                let mut tvdb_built: Option<(UpsertSeriesInput, Vec<UpsertSeasonInput>)> = None;
                if prefer_tvdb && let Some(ref tvdb_client) = tvdb_opt {
                    let mut target_tvdb = req.tvdb_id.filter(|&v| v > 0);
                    if target_tvdb.is_none()
                        && req.tmdb_id > 0
                        && let Some(ref tmdb_client) = tmdb_opt
                        && let Ok(details) = tmdb_client.tv_details(req.tmdb_id).await
                    {
                        target_tvdb = details.tvdb_id.filter(|&v| v > 0);
                    }
                    if target_tvdb.is_none()
                        && let Some(imdb) = req.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        && let Ok(Some(hit)) = tvdb_client.find_series_by_remote_id(imdb).await
                    {
                        target_tvdb = Some(hit.tvdb_id);
                    }
                    if let Some(tid_tvdb) = target_tvdb
                        && let Ok(Some(ext)) = tvdb_client.series_extended(tid_tvdb).await
                    {
                        let tvdb_ordering = match default_ordering {
                            EpisodeOrdering::Absolute => EpisodeOrdering::Absolute,
                            _ => EpisodeOrdering::TvdbAired,
                        };
                        let season_type = if tvdb_ordering == EpisodeOrdering::Absolute {
                            "absolute"
                        } else {
                            "default"
                        };
                        let lang = tvdb_client.preferences().preferred_tvdb_episode_lang();
                        let mut eps = tvdb_client
                            .series_episodes_in_language(tid_tvdb, season_type, lang)
                            .await
                            .unwrap_or_default();
                        if eps.is_empty() && season_type == "absolute" {
                            eps = tvdb_client
                                .series_episodes_in_language(tid_tvdb, "default", lang)
                                .await
                                .unwrap_or_default();
                        }
                        let season_meta: HashMap<i32, &_> =
                            ext.seasons.iter().map(|s| (s.season_number, s)).collect();
                        let mut grouped: BTreeMap<i32, Vec<UpsertEpisodeInput>> = BTreeMap::new();
                        for ep in eps {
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
                        let seasons_in: Vec<UpsertSeasonInput> = grouped
                            .into_iter()
                            .map(|(snum, episodes)| {
                                let meta = season_meta.get(&snum);
                                let air_date = episodes.iter().find_map(|e| e.air_date.clone());
                                UpsertSeasonInput {
                                    season_number: snum,
                                    name: meta.and_then(|m| m.name.clone()),
                                    overview: None,
                                    poster_url: meta.and_then(|m| m.poster_url.clone()),
                                    air_date,
                                    episodes,
                                }
                            })
                            .collect();
                        let mut ext_ids =
                            vec![(ExternalIdProvider::Tvdb, ext.tvdb_id.to_string())];
                        if let Some(tid) = ext.tmdb_id.filter(|&v| v > 0).or((req.tmdb_id > 0).then_some(req.tmdb_id)) {
                            ext_ids.push((ExternalIdProvider::TmdbTv, tid.to_string()));
                        }
                        if let Some(imdb) = ext.imdb_id.as_ref().or(req.imdb_id.as_ref()) {
                            ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let detected_series_type = if media_type == MediaType::Anime {
                            SeriesType::Anime
                        } else if detect_daily_series(None, &ext.genres, &seasons_in) {
                            SeriesType::Daily
                        } else {
                            SeriesType::Standard
                        };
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
                        let synced_now = !seasons_in.is_empty();
                        tvdb_built = Some((
                            UpsertSeriesInput {
                                media_type,
                                title: if ext.name.trim().is_empty() {
                                    req.title.clone()
                                } else {
                                    ext.name
                                },
                                year: ext.year.or(req.year),
                                overview: ext.overview,
                                status: ext.status,
                                poster_url: ext.poster_url.or_else(|| req.poster_url.clone()),
                                backdrop_url: ext.backdrop_url,
                                runtime_mins: ext.runtime_mins,
                                content_rating: ext.content_rating,
                                original_language: ext.original_language,
                                series_type: detected_series_type,
                                broadcast_type: None,
                                network_name: ext.network_name,
                                episode_ordering: tvdb_ordering,
                                tmdb_episode_group_id: None,
                                external_ids: ext_ids,
                                aliases,
                                genres: ext.genres,
                                synced_now,
                            },
                            seasons_in,
                        ));
                    }
                }

                let (input, seasons_in) = if let Some(built) = tvdb_built {
                    built
                } else {
                    let (tmdb_tv, season_eps): (
                        Option<TmdbTvDetails>,
                        Vec<(i32, Vec<TmdbEpisodeSummary>)>,
                    ) = if req.tmdb_id > 0
                        && let Some(ref client) = tmdb_opt
                    {
                        if let Ok(details) = client.tv_details(req.tmdb_id).await {
                            // Only fetch valid seasons returned by TMDB so bogus requested season
                            // numbers cannot trigger unbounded external API calls.
                            let seasons_to_fetch: BTreeSet<i32> = details
                                .seasons
                                .iter()
                                .map(|s| s.season_number)
                                .collect();
                            for &rsn in requested_seasons {
                                if !seasons_to_fetch.contains(&rsn) {
                                    tracing::warn!(
                                        request_id = req.id,
                                        tmdb_id = req.tmdb_id,
                                        season_number = rsn,
                                        "Requested season not found in TMDB show details; skipping fetch"
                                    );
                                }
                            }
                            let sem = tokio::sync::Semaphore::new(6);
                            let fetched_eps: Vec<(i32, Vec<TmdbEpisodeSummary>)> =
                                futures::future::join_all(seasons_to_fetch.into_iter().map(|sn| {
                                    let sem = &sem;
                                    async move {
                                        let Ok(_permit) = sem.acquire().await else {
                                            return None;
                                        };
                                        client
                                            .tv_season_episodes(req.tmdb_id, sn)
                                            .await
                                            .ok()
                                            .map(|eps| (sn, eps))
                                    }
                                }))
                                .await
                                .into_iter()
                                .flatten()
                                .collect();
                            (Some(details), fetched_eps)
                        } else {
                            (None, Vec::new())
                        }
                    } else {
                        (None, Vec::new())
                    };

                    if let Some(d) = tmdb_tv {
                        let mut ext_ids =
                            vec![(ExternalIdProvider::TmdbTv, d.tmdb_id.to_string())];
                        if let Some(tvdb) = d.tvdb_id.or(req.tvdb_id).filter(|&v| v > 0) {
                            ext_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
                        }
                        if let Some(imdb) = d.imdb_id.as_ref().or(req.imdb_id.as_ref()) {
                            ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let mut eps_map: HashMap<i32, Vec<TmdbEpisodeSummary>> =
                            season_eps.into_iter().collect();
                        let seasons_in: Vec<UpsertSeasonInput> = d
                            .seasons
                            .into_iter()
                            .map(|s| {
                                let eps = eps_map
                                    .remove(&s.season_number)
                                    .unwrap_or_default()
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
                                    .collect();
                                UpsertSeasonInput {
                                    season_number: s.season_number,
                                    name: s.name,
                                    overview: s.overview,
                                    poster_url: s.poster_url,
                                    air_date: s.air_date,
                                    episodes: eps,
                                }
                            })
                            .collect();
                        let detected_series_type = if media_type == MediaType::Anime {
                            SeriesType::Anime
                        } else if detect_daily_series(
                            d.show_type.as_deref(),
                            &d.genres,
                            &seasons_in,
                        ) {
                            SeriesType::Daily
                        } else {
                            SeriesType::Standard
                        };
                        let aliases = tmdb_aliases_to_inputs(
                            &d.title,
                            d.original_name.as_deref(),
                            d.original_language.as_deref(),
                            d.alternative_titles,
                        );
                        (
                            UpsertSeriesInput {
                                media_type,
                                title: d.title,
                                year: d.year.or(req.year),
                                overview: d.overview,
                                status: Some(d.status),
                                poster_url: d.poster_url.or_else(|| req.poster_url.clone()),
                                backdrop_url: d.backdrop_url,
                                runtime_mins: d.runtime_mins,
                                content_rating: d.content_rating,
                                original_language: d.original_language,
                                series_type: detected_series_type,
                                broadcast_type: None,
                                network_name: d.network_name,
                                // Stamp TmdbAired because TMDB episodes were just populated.
                                episode_ordering: EpisodeOrdering::TmdbAired,
                                tmdb_episode_group_id: None,
                                external_ids: ext_ids,
                                aliases,
                                genres: d.genres,
                                synced_now: true,
                            },
                            seasons_in,
                        )
                    } else {
                        let mut ext_ids = Vec::new();
                        if req.tmdb_id > 0 {
                            ext_ids.push((ExternalIdProvider::TmdbTv, req.tmdb_id.to_string()));
                        }
                        if let Some(tvdb) = req.tvdb_id.filter(|&v| v > 0) {
                            ext_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
                        }
                        if let Some(ref imdb) = req.imdb_id {
                            ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        (
                            UpsertSeriesInput {
                                media_type,
                                title: req.title.clone(),
                                year: req.year,
                                overview: None,
                                status: Some("continuing".to_string()),
                                poster_url: req.poster_url.clone(),
                                backdrop_url: None,
                                runtime_mins: None,
                                content_rating: None,
                                original_language: None,
                                series_type,
                                broadcast_type: None,
                                network_name: None,
                                episode_ordering: default_ordering,
                                tmdb_episode_group_id: None,
                                external_ids: ext_ids,
                                aliases: Vec::new(),
                                genres: Vec::new(),
                                synced_now: false,
                            },
                            Vec::new(),
                        )
                    }
                };

                let detail = self.catalog.upsert_series(input).await?;
                if !seasons_in.is_empty() {
                    self.catalog
                        .sync_seasons_and_episodes(detail.id, seasons_in, None)
                        .await?;
                }
                Ok((detail.id, detail.media_type))
            }
        }
    }

}

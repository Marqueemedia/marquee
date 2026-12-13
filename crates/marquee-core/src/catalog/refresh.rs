use chrono::Utc;
use futures::future::join_all;
use marquee_db::entities::{
    collection_parts, episodes, media_items, movie_details, seasons, series_details,
};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, SeriesType,
};
use marquee_integrations::metadata::TmdbClient;
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};

use super::CatalogService;
use super::episodes::sync_seasons_and_episodes_in_tx;
use super::types::{MediaItemDetail, UpsertEpisodeInput, UpsertSeasonInput};
use super::validation::{
    MAX_CONTENT_RATING_CHARS, MAX_DATE_CHARS, MAX_IMAGE_URL_CHARS, MAX_LANGUAGE_CHARS,
    MAX_NETWORK_NAME_CHARS, clean_opt_len, clean_opt_text, clean_status, compute_sort_title,
    normalize_external_ids, normalize_genres, sanitize_title_for_sync, sync_genres,
    upsert_external_ids,
};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::quality::QualityService;

impl CatalogService {
    pub async fn refresh_metadata_with_tmdb(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_metadata_with_tmdb_and_quality(id, tmdb, override_tmdb_id, None)
            .await
    }

    pub async fn refresh_metadata_with_tmdb_and_quality(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        quality: Option<&QualityService>,
    ) -> Result<MediaItemDetail, CoreError> {
        let existing = self.get_item(id).await?;
        let provider = match existing.media_type {
            MediaType::Movie => ExternalIdProvider::TmdbMovie,
            MediaType::Series | MediaType::Anime => ExternalIdProvider::TmdbTv,
        };
        let existing_tmdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == provider)
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&n| n > 0);
        let tmdb_id = match override_tmdb_id {
            Some(tid) if tid > 0 => tid,
            Some(_) => {
                return Err(CoreError::validation(
                    "tmdb_id must be positive",
                    Some("tmdb_id"),
                ));
            }
            None => existing_tmdb_id.ok_or_else(|| {
                CoreError::BadRequest(
                    "No TMDB ID is linked to this item yet. Use Fix Match to identify it first."
                        .to_string(),
                )
            })?,
        };
        let is_rematch = override_tmdb_id.is_some() && existing_tmdb_id != Some(tmdb_id);

        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();

        if existing.media_type == MediaType::Movie {
            let details = tmdb
                .movie_details(tmdb_id)
                .await
                .map_err(|e| CoreError::External(e.to_string()))?;
            let mut raw_ext_ids = vec![(ExternalIdProvider::TmdbMovie, details.tmdb_id.to_string())];
            if let Some(ref imdb) = details.imdb_id {
                raw_ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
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
            let in_cinemas_date = clean_opt_len(details.in_cinemas_date.clone(), MAX_DATE_CHARS);
            let digital_release_date =
                clean_opt_len(details.digital_release_date.clone(), MAX_DATE_CHARS);
            let physical_release_date =
                clean_opt_len(details.physical_release_date.clone(), MAX_DATE_CHARS);
            let genres = normalize_genres(&details.genres);
            let new_tmdb_id = details.tmdb_id;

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
                    let in_cinemas_date = in_cinemas_date.clone();
                    let digital_release_date = digital_release_date.clone();
                    let physical_release_date = physical_release_date.clone();
                    let ext_ids = ext_ids.clone();
                    let genres = genres.clone();
                    let year = details.year;
                    Box::pin(async move {
                        let model = media_items::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Media item {id} not found"))
                            })?;
                        let mut current_collection_id = if is_rematch {
                            None
                        } else {
                            model.collection_id
                        };
                        let mut am: media_items::ActiveModel = model.into();
                        am.title = Set(title);
                        am.sort_title = Set(sort_title);
                        am.year = Set(year);
                        am.overview = Set(overview);
                        am.status = Set(status);
                        am.poster_url = Set(poster_url);
                        am.backdrop_url = Set(backdrop_url);
                        am.runtime_mins = Set(runtime_mins);
                        am.content_rating = Set(content_rating);
                        am.original_language = Set(original_language);
                        if is_rematch {
                            am.collection_id = Set(None);
                        }
                        am.last_metadata_sync_at = Set(Some(now));
                        am.updated_at = Set(now);
                        am.update(tx).await?;

                        if is_rematch {
                            // Unlink stale collection_parts pointing to this media item so the old
                            // collection no longer reports the rematched movie as owned.
                            collection_parts::Entity::update_many()
                                .col_expr(
                                    collection_parts::Column::MediaItemId,
                                    Expr::value(Option::<i64>::None),
                                )
                                .filter(collection_parts::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                        }

                        let md = movie_details::ActiveModel {
                            media_item_id: Set(id.as_i64()),
                            in_cinemas_date: Set(in_cinemas_date),
                            digital_release_date: Set(digital_release_date),
                            physical_release_date: Set(physical_release_date),
                        };
                        movie_details::Entity::insert(md)
                            .on_conflict(
                                OnConflict::column(movie_details::Column::MediaItemId)
                                    .update_columns([
                                        movie_details::Column::InCinemasDate,
                                        movie_details::Column::DigitalReleaseDate,
                                        movie_details::Column::PhysicalReleaseDate,
                                    ])
                                    .to_owned(),
                            )
                            .exec(tx)
                            .await?;

                        upsert_external_ids(tx, id.as_i64(), &ext_ids, is_rematch).await?;
                        sync_genres(tx, id.as_i64(), &genres).await?;

                        // Link any already-known local collection_parts for the resolved TMDB ID.
                        if new_tmdb_id > 0 {
                            let matching_parts = collection_parts::Entity::find()
                                .filter(collection_parts::Column::TmdbMovieId.eq(new_tmdb_id))
                                .order_by_asc(collection_parts::Column::CollectionId)
                                .all(tx)
                                .await?;
                            let mut linked_cid: Option<i64> = None;
                            for part in matching_parts {
                                let cid = part.collection_id;
                                if part.media_item_id != Some(id.as_i64()) {
                                    let mut active_part: collection_parts::ActiveModel = part.into();
                                    active_part.media_item_id = Set(Some(id.as_i64()));
                                    active_part.update(tx).await?;
                                }
                                if linked_cid.is_none() {
                                    linked_cid = Some(cid);
                                }
                            }
                            if current_collection_id.is_none()
                                && let Some(cid) = linked_cid
                            {
                                media_items::Entity::update_many()
                                    .col_expr(
                                        media_items::Column::CollectionId,
                                        Expr::value(Some(cid)),
                                    )
                                    .filter(media_items::Column::Id.eq(id.as_i64()))
                                    .exec(tx)
                                    .await?;
                                current_collection_id = Some(cid);
                            }
                        }
                        let _ = current_collection_id;

                        Ok::<(), CoreError>(())
                    })
                })
                .await?;

            if let Some(col_tmdb_id) = details.collection_tmdb_id
                && let Err(err) = self.sync_collection_from_tmdb(tmdb, col_tmdb_id).await
            {
                tracing::warn!(
                    media_item_id = %id,
                    collection_tmdb_id = col_tmdb_id,
                    error = %err,
                    "failed syncing movie collection during metadata refresh"
                );
            }
        } else {
            let details = tmdb
                .tv_details(tmdb_id)
                .await
                .map_err(|e| CoreError::External(e.to_string()))?;

            // Fetch episodes for each season concurrently (bounded) outside DB transaction.
            const MAX_CONCURRENT_SEASON_FETCHES: usize = 6;
            let semaphore = tokio::sync::Semaphore::new(MAX_CONCURRENT_SEASON_FETCHES);
            let season_results = join_all(details.seasons.iter().map(|s| {
                let sem = &semaphore;
                async move {
                    let _permit = sem.acquire().await.map_err(|_| {
                        CoreError::Internal(anyhow::anyhow!("season fetch semaphore closed"))
                    })?;
                    let eps = tmdb
                        .tv_season_episodes(tmdb_id, s.season_number)
                        .await
                        .map_err(|e| {
                            CoreError::External(format!(
                                "TMDB season {} fetch failed: {e}",
                                s.season_number
                            ))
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

            let mut raw_ext_ids = vec![(ExternalIdProvider::TmdbTv, details.tmdb_id.to_string())];
            if let Some(tvdb) = details.tvdb_id {
                raw_ext_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
            }
            if let Some(ref imdb) = details.imdb_id {
                raw_ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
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
                clean_opt_len(details.network_name.clone(), MAX_NETWORK_NAME_CHARS);
            let genres = normalize_genres(&details.genres);

            let preloaded_ruleset = match quality {
                Some(qs) => Some(qs.compiled_ruleset().await?),
                None => None,
            };

            // Run metadata update, rematch cleanup, episode sync, and rollup recomputation in ONE
            // atomic write transaction so readers never see empty seasons or stale rollups.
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
                    let ext_ids = ext_ids.clone();
                    let genres = genres.clone();
                    let seasons_input = seasons_input.clone();
                    let preloaded_ruleset = preloaded_ruleset.clone();
                    let year = details.year;
                    let existing_mt = existing.media_type;
                    Box::pin(async move {
                        let model = media_items::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Media item {id} not found"))
                            })?;
                        let mut am: media_items::ActiveModel = model.into();
                        am.title = Set(title);
                        am.sort_title = Set(sort_title);
                        am.year = Set(year);
                        am.overview = Set(overview);
                        am.status = Set(status);
                        am.poster_url = Set(poster_url);
                        am.backdrop_url = Set(backdrop_url);
                        am.runtime_mins = Set(runtime_mins);
                        am.content_rating = Set(content_rating);
                        am.original_language = Set(original_language);
                        am.last_metadata_sync_at = Set(Some(now));
                        am.updated_at = Set(now);
                        am.update(tx).await?;

                        if is_rematch || cleaned_network.is_some() {
                            if let Some(existing_sd) =
                                series_details::Entity::find_by_id(id.as_i64())
                                    .one(tx)
                                    .await?
                            {
                                let mut sd_am: series_details::ActiveModel = existing_sd.into();
                                sd_am.network_name = Set(cleaned_network);
                                if is_rematch {
                                    sd_am.broadcast_type = Set(None);
                                    sd_am.tmdb_episode_group_id = Set(None);
                                }
                                sd_am.update(tx).await?;
                            } else if let Some(network) = cleaned_network {
                                let default_series_type = if existing_mt == MediaType::Anime {
                                    SeriesType::Anime
                                } else {
                                    SeriesType::Standard
                                };
                                series_details::ActiveModel {
                                    media_item_id: Set(id.as_i64()),
                                    series_type: Set(default_series_type.as_str().to_string()),
                                    broadcast_type: Set(None),
                                    network_name: Set(Some(network)),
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
                            episodes::Entity::delete_many()
                                .filter(episodes::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                            seasons::Entity::delete_many()
                                .filter(seasons::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                        }

                        sync_genres(tx, id.as_i64(), &genres).await?;

                        if !seasons_input.is_empty() || is_rematch {
                            sync_seasons_and_episodes_in_tx(
                                tx,
                                id,
                                seasons_input,
                                preloaded_ruleset,
                                now_utc,
                            )
                            .await?;
                        }

                        Ok::<(), CoreError>(())
                    })
                })
                .await?;
        }

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: id,
            reason: if override_tmdb_id.is_some() {
                "rematched".to_string()
            } else {
                "metadata_refreshed".to_string()
            },
        });

        self.get_item(id).await
    }
}

//! Movie and series catalog upserts (`upsert_movie`, `upsert_series`) with deduplication.
//!
//! Owns transactional creation/update of `media_items`, primary details, external IDs, aliases,
//! and genres for movies, series, and anime. Does *not* own manual edits (`media_items::mutations`).
//! Invariant: acquires sorted `catalog:ext:{provider}:{eid}` advisory locks before insert/lookup.

use chrono::Utc;
use marquee_db::entities::{
    collection_parts, media_items, movie_details, series_details, version_targets,
};
use marquee_domain::{
    CollectionId, EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, SeriesType,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use crate::catalog::CatalogService;
use crate::catalog::types::{MediaItemDetail, UpsertMovieInput, UpsertSeriesInput};
use crate::catalog::validation::{
    MAX_BROADCAST_TYPE_CHARS, MAX_CONTENT_RATING_CHARS, MAX_DATE_CHARS, MAX_EPISODE_GROUP_CHARS, MAX_LANGUAGE_CHARS, MAX_NETWORK_NAME_CHARS, clean_opt_len, clean_opt_text,
    clean_status, compute_sort_title, map_catalog_db_err, normalize_aliases,
    normalize_external_ids, normalize_genres, resolve_existing_item_id,
    sync_aliases, sync_genres, upsert_external_ids, validate_runtime_mins, validate_title,
};
use crate::error::CoreError;
use crate::events::DomainEvent;


use super::validate_opt_image_url;

impl CatalogService {
    pub async fn upsert_movie(&self, input: UpsertMovieInput) -> Result<MediaItemDetail, CoreError> {
        let title = validate_title(&input.title)?;
        let runtime_mins = validate_runtime_mins(input.runtime_mins)?;
        let poster_url = validate_opt_image_url(input.poster_url.clone(), "poster_url")?;
        let backdrop_url = validate_opt_image_url(input.backdrop_url.clone(), "backdrop_url")?;
        let sort_title = compute_sort_title(&title);
        let ext_ids = normalize_external_ids(&input.external_ids)?;
        let aliases = normalize_aliases(&input.aliases);
        let genre_names = normalize_genres(&input.genres);
        let now = Utc::now().fixed_offset();

        let (item_id, was_created, deferred_artwork) = self
            .db
            .write_tx_retry(|tx| {
                let input = input.clone();
                let title = title.clone();
                let sort_title = sort_title.clone();
                let poster_url = poster_url.clone();
                let backdrop_url = backdrop_url.clone();
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genre_names = genre_names.clone();
                Box::pin(async move {
                    let pre_resolved =
                        resolve_existing_item_id(tx, MediaType::Movie, &ext_ids).await?;
                    let mut ext_keys: Vec<String> = ext_ids
                        .iter()
                        .map(|(p, eid)| format!("catalog:ext:{}:{eid}", p.as_str()))
                        .collect();
                    if let Some(pre_id) = pre_resolved {
                        ext_keys.push(crate::artwork::media_artwork_lock_key(pre_id));
                    }
                    ext_keys.sort();
                    ext_keys.dedup();
                    let ext_refs: Vec<&str> = ext_keys.iter().map(String::as_str).collect();
                    marquee_db::acquire_tx_advisory_locks(tx, &ext_refs).await?;
                    let resolved_id =
                        resolve_existing_item_id(tx, MediaType::Movie, &ext_ids).await?;
                    let status = clean_status(input.status.as_deref());
                    let overview = clean_opt_text(input.overview);
                    let content_rating =
                        clean_opt_len(input.content_rating, MAX_CONTENT_RATING_CHARS);
                    let original_language =
                        clean_opt_len(input.original_language, MAX_LANGUAGE_CHARS);
                    let in_cinemas_date = clean_opt_len(input.in_cinemas_date, MAX_DATE_CHARS);
                    let digital_release_date =
                        clean_opt_len(input.digital_release_date, MAX_DATE_CHARS);
                    let physical_release_date =
                        clean_opt_len(input.physical_release_date, MAX_DATE_CHARS);
                    let requested_collection_id = input.collection_id.map(CollectionId::as_i64);

                    let (item_id, created, current_collection_id, deferred_artwork) =
                        if let Some(eid) = resolved_id {
                            let existing = media_items::Entity::find_by_id(eid)
                                .one(tx)
                                .await?
                                .ok_or_else(|| {
                                    CoreError::NotFound("Media item vanished".to_string())
                                })?;
                            let eff_col = requested_collection_id.or(existing.collection_id);
                            let eff_year = input.year.or(existing.year);
                            let eff_overview = overview.or(existing.overview.clone());
                            let eff_status = if input
                                .status
                                .as_deref()
                                .map(str::trim)
                                .is_some_and(|s| !s.is_empty())
                            {
                                status
                            } else {
                                existing.status.clone()
                            };
                            let eff_poster = poster_url.or(existing.poster_url.clone());
                            let eff_backdrop = backdrop_url.or(existing.backdrop_url.clone());
                            let eff_runtime = runtime_mins.or(existing.runtime_mins);
                            let eff_rating = content_rating.or(existing.content_rating.clone());
                            let eff_lang = original_language.or(existing.original_language.clone());
                            let mut active: media_items::ActiveModel = existing.into();
                            active.title = Set(title);
                            active.sort_title = Set(sort_title);
                            active.year = Set(eff_year);
                            active.overview = Set(eff_overview);
                            active.status = Set(eff_status);
                            active.poster_url = Set(eff_poster.clone());
                            active.backdrop_url = Set(eff_backdrop.clone());
                            active.runtime_mins = Set(eff_runtime);
                            active.content_rating = Set(eff_rating);
                            active.original_language = Set(eff_lang);
                            if requested_collection_id.is_some() {
                                active.collection_id = Set(requested_collection_id);
                            }
                            if input.synced_now {
                                active.last_metadata_sync_at = Set(Some(now));
                            }
                            active.updated_at = Set(now);
                            active.update(tx).await.map_err(map_catalog_db_err)?;
                            let deferred = if pre_resolved == Some(eid) {
                                let lock = crate::artwork::MediaArtworkLock::from_acquired_keys(
                                    tx, eid, &ext_keys,
                                );
                                let _ = crate::artwork::sync_media_item_artwork_unlocked_tx(
                                    tx,
                                    &lock,
                                    eff_poster.as_deref(),
                                    eff_backdrop.as_deref(),
                                    now,
                                )
                                .await?;
                                None
                            } else {
                                Some((eid, eff_poster, eff_backdrop))
                            };
                            (eid, false, eff_col, deferred)
                        } else {
                            let inserted = media_items::ActiveModel {
                                media_type: Set(MediaType::Movie.as_str().to_string()),
                                title: Set(title),
                                sort_title: Set(sort_title),
                                year: Set(input.year),
                                overview: Set(overview),
                                status: Set(status),
                                poster_url: Set(poster_url.clone()),
                                backdrop_url: Set(backdrop_url.clone()),
                                runtime_mins: Set(runtime_mins),
                                content_rating: Set(content_rating),
                                original_language: Set(original_language),
                                collection_id: Set(requested_collection_id),
                                last_metadata_sync_at: Set(input.synced_now.then_some(now)),
                                created_at: Set(now),
                                updated_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await
                            .map_err(map_catalog_db_err)?;
                            let lock = crate::artwork::MediaArtworkLock::for_uncommitted_insert(
                                tx,
                                inserted.id,
                            );
                            let _ = crate::artwork::sync_media_item_artwork_unlocked_tx(
                                tx,
                                &lock,
                                poster_url.as_deref(),
                                backdrop_url.as_deref(),
                                now,
                            )
                            .await?;
                            (inserted.id, true, requested_collection_id, None)
                        };

                    if let Some(existing_md) =
                        movie_details::Entity::find_by_id(item_id).one(tx).await?
                    {
                        let eff_cinemas =
                            in_cinemas_date.or(existing_md.in_cinemas_date.clone());
                        let eff_digital =
                            digital_release_date.or(existing_md.digital_release_date.clone());
                        let eff_physical =
                            physical_release_date.or(existing_md.physical_release_date.clone());
                        let mut active: movie_details::ActiveModel = existing_md.into();
                        active.in_cinemas_date = Set(eff_cinemas);
                        active.digital_release_date = Set(eff_digital);
                        active.physical_release_date = Set(eff_physical);
                        active.update(tx).await?;
                    } else {
                        movie_details::ActiveModel {
                            media_item_id: Set(item_id),
                            in_cinemas_date: Set(in_cinemas_date),
                            digital_release_date: Set(digital_release_date),
                            physical_release_date: Set(physical_release_date),
                            collection_checked_at: Set(None),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }

                    upsert_external_ids(tx, item_id, &ext_ids, false).await?;
                    sync_aliases(tx, item_id, &aliases).await?;
                    if created || !genre_names.is_empty() {
                        sync_genres(tx, item_id, &genre_names).await?;
                    }

                    // Link matching collection_parts by TMDB movie ID in one UPDATE if present.
                    let mut linked_collection_id: Option<i64> = None;
                    for (provider, val) in &ext_ids {
                        if *provider == ExternalIdProvider::TmdbMovie
                            && let Ok(tmdb_movie_id) = val.parse::<i32>()
                        {
                            collection_parts::Entity::update_many()
                                .col_expr(
                                    collection_parts::Column::MediaItemId,
                                    Expr::value(Some(item_id)),
                                )
                                .filter(collection_parts::Column::TmdbMovieId.eq(tmdb_movie_id))
                                .exec(tx)
                                .await?;
                            if linked_collection_id.is_none() {
                                linked_collection_id = collection_parts::Entity::find()
                                    .select_only()
                                    .column(collection_parts::Column::CollectionId)
                                    .filter(collection_parts::Column::TmdbMovieId.eq(tmdb_movie_id))
                                    .order_by_asc(collection_parts::Column::CollectionId)
                                    .into_tuple::<i64>()
                                    .one(tx)
                                    .await?;
                            }
                        }
                    }

                    if current_collection_id.is_none()
                        && let Some(cid) = linked_collection_id
                    {
                        media_items::Entity::update_many()
                            .col_expr(media_items::Column::CollectionId, Expr::value(Some(cid)))
                            .filter(media_items::Column::Id.eq(item_id))
                            .exec(tx)
                            .await?;
                    }

                    Ok::<_, CoreError>((item_id, created, deferred_artwork))
                })
            })
            .await?;

        if let Some((eid, poster, backdrop)) = deferred_artwork {
            self.db
                .write_tx_retry(|tx| {
                    let poster = poster.clone();
                    let backdrop = backdrop.clone();
                    Box::pin(async move {
                        let _ = crate::artwork::sync_media_item_artwork_in_tx(
                            tx,
                            eid,
                            poster.as_deref(),
                            backdrop.as_deref(),
                            now,
                        )
                        .await?;
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;
        }

        self.notify_artwork_pending();
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(item_id),
            reason: if was_created {
                "catalog.movie_created".to_string()
            } else {
                "catalog.movie_updated".to_string()
            },
        });

        self.get_item(MediaItemId::new(item_id)).await
    }

    pub async fn upsert_series(
        &self,
        input: UpsertSeriesInput,
    ) -> Result<MediaItemDetail, CoreError> {
        if input.media_type == MediaType::Movie {
            return Err(CoreError::validation(
                "upsert_series requires media_type 'series' or 'anime'",
                Some("media_type"),
            ));
        }
        let title = validate_title(&input.title)?;
        let runtime_mins = validate_runtime_mins(input.runtime_mins)?;
        let poster_url = validate_opt_image_url(input.poster_url.clone(), "poster_url")?;
        let backdrop_url = validate_opt_image_url(input.backdrop_url.clone(), "backdrop_url")?;
        let sort_title = compute_sort_title(&title);
        let ext_ids = normalize_external_ids(&input.external_ids)?;
        let aliases = normalize_aliases(&input.aliases);
        let genre_names = normalize_genres(&input.genres);
        let now = Utc::now().fixed_offset();

        let (item_id, was_created, deferred_artwork) = self
            .db
            .write_tx_retry(|tx| {
                let input = input.clone();
                let title = title.clone();
                let sort_title = sort_title.clone();
                let poster_url = poster_url.clone();
                let backdrop_url = backdrop_url.clone();
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genre_names = genre_names.clone();
                Box::pin(async move {
                    let pre_resolved =
                        resolve_existing_item_id(tx, input.media_type, &ext_ids).await?;
                    let mut ext_keys: Vec<String> = ext_ids
                        .iter()
                        .map(|(p, eid)| format!("catalog:ext:{}:{eid}", p.as_str()))
                        .collect();
                    if let Some(pre_id) = pre_resolved {
                        ext_keys.push(crate::artwork::media_artwork_lock_key(pre_id));
                    }
                    ext_keys.sort();
                    ext_keys.dedup();
                    let ext_refs: Vec<&str> = ext_keys.iter().map(String::as_str).collect();
                    marquee_db::acquire_tx_advisory_locks(tx, &ext_refs).await?;
                    let resolved_id =
                        resolve_existing_item_id(tx, input.media_type, &ext_ids).await?;
                    let status = clean_status(input.status.as_deref());
                    let overview = clean_opt_text(input.overview);
                    let content_rating =
                        clean_opt_len(input.content_rating, MAX_CONTENT_RATING_CHARS);
                    let original_language =
                        clean_opt_len(input.original_language, MAX_LANGUAGE_CHARS);
                    let broadcast_type =
                        clean_opt_len(input.broadcast_type, MAX_BROADCAST_TYPE_CHARS);
                    let network_name = clean_opt_len(input.network_name, MAX_NETWORK_NAME_CHARS);
                    let tmdb_episode_group_id =
                        clean_opt_len(input.tmdb_episode_group_id, MAX_EPISODE_GROUP_CHARS);

                    let (item_id, created, deferred_artwork) = if let Some(eid) = resolved_id {
                        let existing = media_items::Entity::find_by_id(eid)
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound("Media item vanished".to_string())
                            })?;
                        if existing.media_type != input.media_type.as_str() {
                            let target_count = version_targets::Entity::find()
                                .filter(version_targets::Column::MediaItemId.eq(eid))
                                .count(tx)
                                .await?;
                            if target_count > 0 {
                                return Err(CoreError::Conflict(format!(
                                    "Cannot change media_type from '{}' to '{}' while {} version target(s) exist",
                                    existing.media_type,
                                    input.media_type.as_str(),
                                    target_count
                                )));
                            }
                        }
                        let eff_year = input.year.or(existing.year);
                        let eff_overview = overview.or(existing.overview.clone());
                        let eff_status = if input
                            .status
                            .as_deref()
                            .map(str::trim)
                            .is_some_and(|s| !s.is_empty())
                        {
                            status
                        } else {
                            existing.status.clone()
                        };
                        let eff_poster = poster_url.or(existing.poster_url.clone());
                        let eff_backdrop = backdrop_url.or(existing.backdrop_url.clone());
                        let eff_runtime = runtime_mins.or(existing.runtime_mins);
                        let eff_rating = content_rating.or(existing.content_rating.clone());
                        let eff_lang = original_language.or(existing.original_language.clone());
                        let mut active: media_items::ActiveModel = existing.into();
                        active.media_type = Set(input.media_type.as_str().to_string());
                        active.title = Set(title);
                        active.sort_title = Set(sort_title);
                        active.year = Set(eff_year);
                        active.overview = Set(eff_overview);
                        active.status = Set(eff_status);
                        active.poster_url = Set(eff_poster.clone());
                        active.backdrop_url = Set(eff_backdrop.clone());
                        active.runtime_mins = Set(eff_runtime);
                        active.content_rating = Set(eff_rating);
                        active.original_language = Set(eff_lang);
                        if input.synced_now {
                            active.last_metadata_sync_at = Set(Some(now));
                        }
                        active.updated_at = Set(now);
                        active.update(tx).await.map_err(map_catalog_db_err)?;
                        let deferred = if pre_resolved == Some(eid) {
                            let lock = crate::artwork::MediaArtworkLock::from_acquired_keys(
                                tx, eid, &ext_keys,
                            );
                            let _ = crate::artwork::sync_media_item_artwork_unlocked_tx(
                                tx,
                                &lock,
                                eff_poster.as_deref(),
                                eff_backdrop.as_deref(),
                                now,
                            )
                            .await?;
                            None
                        } else {
                            Some((eid, eff_poster, eff_backdrop))
                        };
                        (eid, false, deferred)
                    } else {
                        let inserted = media_items::ActiveModel {
                            media_type: Set(input.media_type.as_str().to_string()),
                            title: Set(title),
                            sort_title: Set(sort_title),
                            year: Set(input.year),
                            overview: Set(overview),
                            status: Set(status),
                            poster_url: Set(poster_url.clone()),
                            backdrop_url: Set(backdrop_url.clone()),
                            runtime_mins: Set(runtime_mins),
                            content_rating: Set(content_rating),
                            original_language: Set(original_language),
                            collection_id: Set(None),
                            last_metadata_sync_at: Set(input.synced_now.then_some(now)),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await
                        .map_err(map_catalog_db_err)?;
                        let lock = crate::artwork::MediaArtworkLock::for_uncommitted_insert(
                            tx,
                            inserted.id,
                        );
                        let _ = crate::artwork::sync_media_item_artwork_unlocked_tx(
                            tx,
                            &lock,
                            poster_url.as_deref(),
                            backdrop_url.as_deref(),
                            now,
                        )
                        .await?;
                        (inserted.id, true, None)
                    };

                    if let Some(existing_sd) =
                        series_details::Entity::find_by_id(item_id).one(tx).await?
                    {
                        let eff_series_type = if input.series_type == SeriesType::Standard
                            && existing_sd.series_type != SeriesType::Standard.as_str()
                        {
                            existing_sd.series_type.clone()
                        } else {
                            input.series_type.as_str().to_string()
                        };
                        let eff_broadcast =
                            broadcast_type.or(existing_sd.broadcast_type.clone());
                        let eff_network = network_name.or(existing_sd.network_name.clone());
                        let eff_ordering = if input.episode_ordering == EpisodeOrdering::TmdbAired
                            && existing_sd.episode_ordering != EpisodeOrdering::TmdbAired.as_str()
                        {
                            existing_sd.episode_ordering.clone()
                        } else {
                            input.episode_ordering.as_str().to_string()
                        };
                        let eff_group =
                            tmdb_episode_group_id.or(existing_sd.tmdb_episode_group_id.clone());
                        let mut active: series_details::ActiveModel = existing_sd.into();
                        active.series_type = Set(eff_series_type);
                        active.broadcast_type = Set(eff_broadcast);
                        active.network_name = Set(eff_network);
                        active.episode_ordering = Set(eff_ordering);
                        active.tmdb_episode_group_id = Set(eff_group);
                        active.update(tx).await?;
                    } else {
                        series_details::ActiveModel {
                            media_item_id: Set(item_id),
                            series_type: Set(input.series_type.as_str().to_string()),
                            broadcast_type: Set(broadcast_type),
                            network_name: Set(network_name),
                            episode_ordering: Set(input.episode_ordering.as_str().to_string()),
                            tmdb_episode_group_id: Set(tmdb_episode_group_id),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }

                    upsert_external_ids(tx, item_id, &ext_ids, false).await?;
                    sync_aliases(tx, item_id, &aliases).await?;
                    if created || !genre_names.is_empty() {
                        sync_genres(tx, item_id, &genre_names).await?;
                    }

                    Ok::<_, CoreError>((item_id, created, deferred_artwork))
                })
            })
            .await?;

        if let Some((eid, poster, backdrop)) = deferred_artwork {
            self.db
                .write_tx_retry(|tx| {
                    let poster = poster.clone();
                    let backdrop = backdrop.clone();
                    Box::pin(async move {
                        let _ = crate::artwork::sync_media_item_artwork_in_tx(
                            tx,
                            eid,
                            poster.as_deref(),
                            backdrop.as_deref(),
                            now,
                        )
                        .await?;
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;
        }

        self.notify_artwork_pending();
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(item_id),
            reason: if was_created {
                "catalog.series_created".to_string()
            } else {
                "catalog.series_updated".to_string()
            },
        });

        self.get_item(MediaItemId::new(item_id)).await
    }

}

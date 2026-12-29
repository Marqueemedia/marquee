//! Manual media item updates (`update_media_item`) and batch IMDb rating writes (`apply_imdb_ratings`).
//!
//! Owns explicit user metadata edits (clearing `last_metadata_sync_at` when episode ordering changes)
//! and chunked IMDb rating updates. Does *not* own item creation (`media_items::upsert`).
//! Invariant: `update_media_item` never creates duplicate items; `apply_imdb_ratings` skips unchanged rows.

use std::collections::HashMap;
use marquee_db::entities::media_external_ids;

use chrono::Utc;
use marquee_db::entities::{
    libraries, media_items, movie_details, series_details, version_targets,
};
use marquee_domain::{
    EpisodeOrdering, MediaItemId, MediaType, SeriesType,
};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QuerySelect, Set,
};

use crate::catalog::CatalogService;
use crate::catalog::types::{MediaItemDetail, UpdateMediaItemInput};
use crate::catalog::validation::{
    MAX_BROADCAST_TYPE_CHARS, MAX_CONTENT_RATING_CHARS, MAX_DATE_CHARS, MAX_EPISODE_GROUP_CHARS, MAX_LANGUAGE_CHARS, MAX_NETWORK_NAME_CHARS, clean_opt_len, clean_opt_text,
    clean_status, compute_sort_title, map_catalog_db_err, normalize_aliases, normalize_genres, replace_aliases, sync_genres, validate_runtime_mins, validate_title,
};
use crate::error::CoreError;
use crate::events::DomainEvent;


use super::validate_opt_image_url;

impl CatalogService {
    /// Updates an existing media item by its exact `MediaItemId` without altering
    /// `last_metadata_sync_at` or risking duplicate creation for unmatched items.
    pub async fn update_media_item(
        &self,
        id: MediaItemId,
        input: UpdateMediaItemInput,
    ) -> Result<MediaItemDetail, CoreError> {
        let clean_title = input
            .title
            .as_deref()
            .map(validate_title)
            .transpose()?;
        if let Some(runtime) = input.runtime_mins {
            validate_runtime_mins(runtime)?;
        }
        let validated_poster = input
            .poster_url
            .clone()
            .map(|p| validate_opt_image_url(p, "poster_url"))
            .transpose()?;
        let validated_backdrop = input
            .backdrop_url
            .clone()
            .map(|b| validate_opt_image_url(b, "backdrop_url"))
            .transpose()?;
        let clean_aliases = input.aliases.as_deref().map(normalize_aliases);
        let clean_genres = input.genres.as_deref().map(normalize_genres);
        let now = Utc::now().fixed_offset();

        self.db
            .write_tx_retry(|tx| {
                let input = input.clone();
                let clean_title = clean_title.clone();
                let validated_poster = validated_poster.clone();
                let validated_backdrop = validated_backdrop.clone();
                let clean_aliases = clean_aliases.clone();
                let clean_genres = clean_genres.clone();
                Box::pin(async move {
                    let artwork_changed = validated_poster.is_some() || validated_backdrop.is_some();
                    let artwork_lock = if artwork_changed {
                        let art_lock_key = crate::artwork::media_artwork_lock_key(id.as_i64());
                        let lock_refs = [art_lock_key.as_str()];
                        marquee_db::acquire_tx_advisory_locks(tx, &lock_refs).await?;
                        Some(crate::artwork::MediaArtworkLock::from_acquired_keys(
                            tx,
                            id.as_i64(),
                            &lock_refs,
                        ))
                    } else {
                        None
                    };
                    let Some(existing) = media_items::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            id.as_i64()
                        )));
                    };
                    let existing_mt = existing
                        .media_type
                        .parse::<MediaType>()
                        .unwrap_or(MediaType::Movie);
                    let is_movie = existing_mt == MediaType::Movie;

                    let mut active: media_items::ActiveModel = existing.into();
                    if let Some(new_mt) = input.media_type
                        && new_mt != existing_mt
                    {
                        if is_movie || new_mt == MediaType::Movie {
                            return Err(CoreError::validation(
                                "media_type can only be switched between series and anime",
                                Some("media_type"),
                            ));
                        }
                        // Prevent leaving version targets attached to a library whose media_type
                        // no longer matches this item.
                        let mismatch_lib_subquery = Query::select()
                            .column(libraries::Column::Id)
                            .from(libraries::Entity)
                            .and_where(Expr::col(libraries::Column::MediaType).ne(new_mt.as_str()))
                            .to_owned();
                        let conflicting_targets = version_targets::Entity::find()
                            .filter(version_targets::Column::MediaItemId.eq(id.as_i64()))
                            .filter(
                                version_targets::Column::LibraryId
                                    .in_subquery(mismatch_lib_subquery),
                            )
                            .count(tx)
                            .await?;
                        if conflicting_targets > 0 {
                            return Err(CoreError::Conflict(format!(
                                "Cannot change media_type from '{}' to '{}' while {} version target(s) belong to a library of a different media type",
                                existing_mt.as_str(),
                                new_mt.as_str(),
                                conflicting_targets
                            )));
                        }
                        active.media_type = Set(new_mt.as_str().to_string());
                    }
                    if let Some(title) = clean_title {
                        let sort_title = compute_sort_title(&title);
                        active.title = Set(title);
                        active.sort_title = Set(sort_title);
                    }
                    if let Some(year) = input.year {
                        active.year = Set(year);
                    }
                    if let Some(overview) = input.overview {
                        active.overview = Set(clean_opt_text(overview));
                    }
                    if let Some(status_opt) = input.status {
                        active.status = Set(clean_status(status_opt.as_deref()));
                    }
                    if let Some(poster) = validated_poster {
                        active.poster_url = Set(poster);
                    }
                    if let Some(backdrop) = validated_backdrop {
                        active.backdrop_url = Set(backdrop);
                    }
                    if let Some(runtime) = input.runtime_mins {
                        active.runtime_mins = Set(runtime);
                    }
                    if let Some(cr) = input.content_rating {
                        active.content_rating = Set(clean_opt_len(cr, MAX_CONTENT_RATING_CHARS));
                    }
                    if let Some(lang) = input.original_language {
                        active.original_language = Set(clean_opt_len(lang, MAX_LANGUAGE_CHARS));
                    }
                    active.updated_at = Set(now);
                    let updated_item = active.update(tx).await.map_err(map_catalog_db_err)?;
                    if let Some(ref lock) = artwork_lock {
                        let _ = crate::artwork::sync_media_item_artwork_unlocked_tx(
                            tx,
                            lock,
                            updated_item.poster_url.as_deref(),
                            updated_item.backdrop_url.as_deref(),
                            now,
                        )
                        .await?;
                    }

                    if is_movie {
                        if input.in_cinemas_date.is_some()
                            || input.digital_release_date.is_some()
                            || input.physical_release_date.is_some()
                        {
                            if let Some(existing_md) =
                                movie_details::Entity::find_by_id(id.as_i64())
                                    .one(tx)
                                    .await?
                            {
                                let mut md: movie_details::ActiveModel = existing_md.into();
                                if let Some(v) = input.in_cinemas_date {
                                    md.in_cinemas_date = Set(clean_opt_len(v, MAX_DATE_CHARS));
                                }
                                if let Some(v) = input.digital_release_date {
                                    md.digital_release_date = Set(clean_opt_len(v, MAX_DATE_CHARS));
                                }
                                if let Some(v) = input.physical_release_date {
                                    md.physical_release_date =
                                        Set(clean_opt_len(v, MAX_DATE_CHARS));
                                }
                                md.update(tx).await?;
                            } else {
                                movie_details::ActiveModel {
                                    media_item_id: Set(id.as_i64()),
                                    in_cinemas_date: Set(clean_opt_len(
                                        input.in_cinemas_date.flatten(),
                                        MAX_DATE_CHARS,
                                    )),
                                    digital_release_date: Set(clean_opt_len(
                                        input.digital_release_date.flatten(),
                                        MAX_DATE_CHARS,
                                    )),
                                    physical_release_date: Set(clean_opt_len(
                                        input.physical_release_date.flatten(),
                                        MAX_DATE_CHARS,
                                    )),
                                    collection_checked_at: Set(None),
                                    ..Default::default()
                                }
                                .insert(tx)
                                .await?;
                            }
                        }
                    } else if input.series_type.is_some()
                        || input.episode_ordering.is_some()
                        || input.tmdb_episode_group_id.is_some()
                        || input.network_name.is_some()
                        || input.broadcast_type.is_some()
                    {
                        if let Some(existing_sd) =
                            series_details::Entity::find_by_id(id.as_i64())
                                .one(tx)
                                .await?
                        {
                            let mut ordering_changed = false;
                            let mut sd: series_details::ActiveModel = existing_sd.clone().into();
                            if let Some(st) = input.series_type {
                                sd.series_type = Set(st.as_str().to_string());
                            }
                            if let Some(eo) = input.episode_ordering {
                                if eo.as_str() != existing_sd.episode_ordering {
                                    ordering_changed = true;
                                }
                                sd.episode_ordering = Set(eo.as_str().to_string());
                            }
                            if let Some(eg) = input.tmdb_episode_group_id {
                                let clean_eg = clean_opt_len(eg, MAX_EPISODE_GROUP_CHARS);
                                if clean_eg != existing_sd.tmdb_episode_group_id {
                                    ordering_changed = true;
                                }
                                sd.tmdb_episode_group_id = Set(clean_eg);
                            }
                            if let Some(net) = input.network_name {
                                sd.network_name = Set(clean_opt_len(net, MAX_NETWORK_NAME_CHARS));
                            }
                            if let Some(bt) = input.broadcast_type {
                                sd.broadcast_type =
                                    Set(clean_opt_len(bt, MAX_BROADCAST_TYPE_CHARS));
                            }
                            sd.update(tx).await?;
                            // Clear `last_metadata_sync_at` so stale 304 ETags never lock the DB
                            // in the previous episode numbering scheme after an ordering switch.
                            if ordering_changed {
                                media_items::Entity::update_many()
                                    .col_expr(
                                        media_items::Column::LastMetadataSyncAt,
                                        sea_orm::sea_query::Expr::value(
                                            Option::<chrono::DateTime<chrono::FixedOffset>>::None,
                                        ),
                                    )
                                    .filter(media_items::Column::Id.eq(id.as_i64()))
                                    .exec(tx)
                                    .await?;
                            }
                        } else {
                            series_details::ActiveModel {
                                media_item_id: Set(id.as_i64()),
                                series_type: Set(input
                                    .series_type
                                    .unwrap_or(SeriesType::Standard)
                                    .as_str()
                                    .to_string()),
                                broadcast_type: Set(clean_opt_len(
                                    input.broadcast_type.flatten(),
                                    MAX_BROADCAST_TYPE_CHARS,
                                )),
                                network_name: Set(clean_opt_len(
                                    input.network_name.flatten(),
                                    MAX_NETWORK_NAME_CHARS,
                                )),
                                episode_ordering: Set(input
                                    .episode_ordering
                                    .unwrap_or(EpisodeOrdering::TmdbAired)
                                    .as_str()
                                    .to_string()),
                                tmdb_episode_group_id: Set(clean_opt_len(
                                    input.tmdb_episode_group_id.flatten(),
                                    MAX_EPISODE_GROUP_CHARS,
                                )),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                        }
                    }

                    if let Some(aliases) = clean_aliases {
                        replace_aliases(tx, id.as_i64(), &aliases).await?;
                    }
                    if let Some(genres) = clean_genres {
                        sync_genres(tx, id.as_i64(), &genres).await?;
                    }

                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        self.notify_artwork_pending();
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: id,
            reason: "media.updated".to_string(),
        });

        self.get_item(id).await
    }

    /// Batch-updates `imdb_rating` and `imdb_votes` on `media_items` matching the provided
    /// `imdb_id` (`tt...`) -> `(rating, votes)` map. Returns the number of items updated.
    pub async fn apply_imdb_ratings(
        &self,
        ratings_by_imdb_id: &HashMap<String, (f64, i32)>,
    ) -> Result<usize, CoreError> {
        if ratings_by_imdb_id.is_empty() {
            return Ok(0);
        }
        let ext_rows: Vec<(i64, String)> = {
            let conn = self.db.read().conn();
            media_external_ids::Entity::find()
                .select_only()
                .column(media_external_ids::Column::MediaItemId)
                .column(media_external_ids::Column::ExternalId)
                .filter(media_external_ids::Column::Provider.eq("imdb"))
                .into_tuple()
                .all(conn)
                .await?
        };
        let mut updates: Vec<(i64, f64, i32)> = Vec::new();
        for (media_item_id, external_id) in ext_rows {
            let key = external_id.trim().to_ascii_lowercase();
            if let Some(&(rating, votes)) = ratings_by_imdb_id.get(&key)
                && rating.is_finite()
                && (0.0..=10.0).contains(&rating)
                && votes >= 0
            {
                updates.push((media_item_id, rating, votes));
            }
        }
        if updates.is_empty() {
            return Ok(0);
        }
        updates.sort_by_key(|(id, _, _)| *id);
        let now = Utc::now().fixed_offset();
        let mut updated_count = 0usize;
        for chunk in updates.chunks(250) {
            let chunk_vec = chunk.to_vec();
            let count = self
                .db
                .write_tx_retry(|tx| {
                    let chunk_vec = chunk_vec.clone();
                    Box::pin(async move {
                        let chunk_ids: Vec<i64> = chunk_vec.iter().map(|(id, _, _)| *id).collect();
                        let existing_rows: Vec<(i64, Option<f64>, Option<i32>)> =
                            media_items::Entity::find()
                                .select_only()
                                .column(media_items::Column::Id)
                                .column(media_items::Column::ImdbRating)
                                .column(media_items::Column::ImdbVotes)
                                .filter(media_items::Column::Id.is_in(chunk_ids))
                                .into_tuple()
                                .all(tx)
                                .await?;
                        let existing_map: HashMap<i64, (Option<f64>, Option<i32>)> = existing_rows
                            .into_iter()
                            .map(|(id, r, v)| (id, (r, v)))
                            .collect();

                        let mut n = 0usize;
                        for (media_id, rating, votes) in chunk_vec {
                            if let Some(&(cur_r, cur_v)) = existing_map.get(&media_id)
                                && (cur_r != Some(rating) || cur_v != Some(votes))
                            {
                                media_items::Entity::update_many()
                                    .col_expr(
                                        media_items::Column::ImdbRating,
                                        Expr::value(Some(rating)),
                                    )
                                    .col_expr(
                                        media_items::Column::ImdbVotes,
                                        Expr::value(Some(votes)),
                                    )
                                    .col_expr(media_items::Column::UpdatedAt, Expr::value(now))
                                    .filter(media_items::Column::Id.eq(media_id))
                                    .exec(tx)
                                    .await?;
                                n += 1;
                            }
                        }
                        Ok::<_, CoreError>(n)
                    })
                })
                .await?;
            updated_count += count;
        }
        Ok(updated_count)
    }
}

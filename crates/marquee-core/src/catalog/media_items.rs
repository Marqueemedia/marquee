//! Catalog media item creation, upsert, and metadata mutation service methods.
//!
//! Owns `upsert_movie`, `upsert_series`, and catalog write mutations. Does *not* own read-only
//! listing/detail queries (`catalog::media_queries`) or full TMDB refresh/rematch (`catalog::refresh`).
//! Invariant: external TMDB/collection fetches run outside DB write transactions; collection
//! linking uses batched `update_many` and publishes `DomainEvent::MediaUpdated` post-commit.

use chrono::Utc;
use marquee_db::entities::{
    collection_parts, libraries, media_items, movie_details, series_details, version_targets,
};
use marquee_domain::{
    CollectionId, EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, SeriesType,
};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use super::CatalogService;
use super::types::{MediaItemDetail, UpdateMediaItemInput, UpsertMovieInput, UpsertSeriesInput};
use super::validation::{
    MAX_BROADCAST_TYPE_CHARS, MAX_CONTENT_RATING_CHARS, MAX_DATE_CHARS, MAX_EPISODE_GROUP_CHARS,
    MAX_IMAGE_URL_CHARS, MAX_LANGUAGE_CHARS, MAX_NETWORK_NAME_CHARS, clean_opt_len, clean_opt_text,
    clean_status, compute_sort_title, map_catalog_db_err, normalize_aliases,
    normalize_external_ids, normalize_genres, replace_aliases, resolve_existing_item_id,
    sync_aliases, sync_genres, upsert_external_ids, validate_runtime_mins, validate_title,
};
use crate::error::CoreError;
use crate::events::DomainEvent;

pub(super) fn validate_opt_image_url(
    raw: Option<String>,
    field: &'static str,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    if s.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_IMAGE_URL_CHARS {
        return Err(CoreError::validation(
            format!("{field} must not exceed {MAX_IMAGE_URL_CHARS} characters"),
            Some(field),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        CoreError::validation(
            format!("{field} must be a valid http:// or https:// URL"),
            Some(field),
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(CoreError::validation(
            format!("{field} must use http:// or https:// with a valid host"),
            Some(field),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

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

        let (item_id, was_created) = self
            .db
            .write_tx(|tx| {
                let input = input.clone();
                let title = title.clone();
                let sort_title = sort_title.clone();
                let poster_url = poster_url.clone();
                let backdrop_url = backdrop_url.clone();
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genre_names = genre_names.clone();
                Box::pin(async move {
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

                    let (item_id, created, current_collection_id) =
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
                            active.poster_url = Set(eff_poster);
                            active.backdrop_url = Set(eff_backdrop);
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
                            (eid, false, eff_col)
                        } else {
                            let inserted = media_items::ActiveModel {
                                media_type: Set(MediaType::Movie.as_str().to_string()),
                                title: Set(title),
                                sort_title: Set(sort_title),
                                year: Set(input.year),
                                overview: Set(overview),
                                status: Set(status),
                                poster_url: Set(poster_url),
                                backdrop_url: Set(backdrop_url),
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
                            (inserted.id, true, requested_collection_id)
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

                    Ok::<_, CoreError>((item_id, created))
                })
            })
            .await?;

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

        let (item_id, was_created) = self
            .db
            .write_tx(|tx| {
                let input = input.clone();
                let title = title.clone();
                let sort_title = sort_title.clone();
                let poster_url = poster_url.clone();
                let backdrop_url = backdrop_url.clone();
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genre_names = genre_names.clone();
                Box::pin(async move {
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

                    let (item_id, created) = if let Some(eid) = resolved_id {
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
                        active.poster_url = Set(eff_poster);
                        active.backdrop_url = Set(eff_backdrop);
                        active.runtime_mins = Set(eff_runtime);
                        active.content_rating = Set(eff_rating);
                        active.original_language = Set(eff_lang);
                        if input.synced_now {
                            active.last_metadata_sync_at = Set(Some(now));
                        }
                        active.updated_at = Set(now);
                        active.update(tx).await.map_err(map_catalog_db_err)?;
                        (eid, false)
                    } else {
                        let inserted = media_items::ActiveModel {
                            media_type: Set(input.media_type.as_str().to_string()),
                            title: Set(title),
                            sort_title: Set(sort_title),
                            year: Set(input.year),
                            overview: Set(overview),
                            status: Set(status),
                            poster_url: Set(poster_url),
                            backdrop_url: Set(backdrop_url),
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
                        (inserted.id, true)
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
                        }
                        .insert(tx)
                        .await?;
                    }

                    upsert_external_ids(tx, item_id, &ext_ids, false).await?;
                    sync_aliases(tx, item_id, &aliases).await?;
                    if created || !genre_names.is_empty() {
                        sync_genres(tx, item_id, &genre_names).await?;
                    }

                    Ok::<_, CoreError>((item_id, created))
                })
            })
            .await?;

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
            .write_tx(|tx| {
                let input = input.clone();
                let clean_title = clean_title.clone();
                let validated_poster = validated_poster.clone();
                let validated_backdrop = validated_backdrop.clone();
                let clean_aliases = clean_aliases.clone();
                let clean_genres = clean_genres.clone();
                Box::pin(async move {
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
                    active.update(tx).await.map_err(map_catalog_db_err)?;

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
                            let mut sd: series_details::ActiveModel = existing_sd.into();
                            if let Some(st) = input.series_type {
                                sd.series_type = Set(st.as_str().to_string());
                            }
                            if let Some(eo) = input.episode_ordering {
                                sd.episode_ordering = Set(eo.as_str().to_string());
                            }
                            if let Some(eg) = input.tmdb_episode_group_id {
                                sd.tmdb_episode_group_id =
                                    Set(clean_opt_len(eg, MAX_EPISODE_GROUP_CHARS));
                            }
                            if let Some(net) = input.network_name {
                                sd.network_name = Set(clean_opt_len(net, MAX_NETWORK_NAME_CHARS));
                            }
                            if let Some(bt) = input.broadcast_type {
                                sd.broadcast_type =
                                    Set(clean_opt_len(bt, MAX_BROADCAST_TYPE_CHARS));
                            }
                            sd.update(tx).await?;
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

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: id,
            reason: "media.updated".to_string(),
        });

        self.get_item(id).await
    }
}

#[cfg(test)]
mod tests {
    use marquee_db::DbPools;

    use super::*;
    use crate::events::EventBus;

    #[tokio::test]
    async fn upsert_movie_and_series_merge_non_destructively_on_secondary_updates() {
        let db = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
        let catalog = CatalogService::new(db, EventBus::new());

        // 1. Movie: initial rich upsert, followed by sparse secondary upsert (e.g., Arr v3 / scanner)
        let m1 = catalog
            .upsert_movie(UpsertMovieInput {
                title: "Spirited Away".to_string(),
                year: Some(2001),
                overview: Some("A magical bathhouse".to_string()),
                status: Some("released".to_string()),
                poster_url: Some("https://img/p.jpg".to_string()),
                backdrop_url: Some("https://img/b.jpg".to_string()),
                runtime_mins: Some(125),
                content_rating: Some("PG".to_string()),
                original_language: Some("ja".to_string()),
                collection_id: None,
                in_cinemas_date: Some("2001-07-20".to_string()),
                digital_release_date: Some("2002-01-01".to_string()),
                physical_release_date: Some("2002-07-19".to_string()),
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "129".to_string())],
                aliases: Vec::new(),
                genres: vec!["Animation".to_string(), "Fantasy".to_string()],
                synced_now: true,
            })
            .await
            .unwrap();

        let m2 = catalog
            .upsert_movie(UpsertMovieInput {
                title: "Spirited Away".to_string(),
                year: None,
                overview: None,
                status: None,
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "129".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        assert_eq!(m1.id, m2.id);
        assert_eq!(m2.original_language.as_deref(), Some("ja"));
        assert_eq!(m2.poster_url.as_deref(), Some("https://img/p.jpg"));
        assert_eq!(m2.backdrop_url.as_deref(), Some("https://img/b.jpg"));
        assert_eq!(m2.runtime_mins, Some(125));
        assert_eq!(m2.content_rating.as_deref(), Some("PG"));
        assert_eq!(m2.status, "released");
        assert_eq!(m2.genres.len(), 2);
        let md = m2.movie_details.unwrap();
        assert_eq!(md.in_cinemas_date.as_deref(), Some("2001-07-20"));
        assert_eq!(md.digital_release_date.as_deref(), Some("2002-01-01"));
        assert_eq!(md.physical_release_date.as_deref(), Some("2002-07-19"));

        // 2. Series: initial rich upsert with custom ordering & episode group, followed by sparse upsert
        let s1 = catalog
            .upsert_series(UpsertSeriesInput {
                media_type: MediaType::Anime,
                title: "Frieren".to_string(),
                year: Some(2023),
                overview: Some("Elf mage journey".to_string()),
                status: Some("continuing".to_string()),
                poster_url: Some("https://img/f.jpg".to_string()),
                backdrop_url: None,
                runtime_mins: Some(24),
                content_rating: Some("TV-14".to_string()),
                original_language: Some("ja".to_string()),
                series_type: SeriesType::Anime,
                broadcast_type: Some("broadcast".to_string()),
                network_name: Some("Nippon TV".to_string()),
                episode_ordering: EpisodeOrdering::TmdbEpisodeGroup,
                tmdb_episode_group_id: Some("grp123".to_string()),
                external_ids: vec![(ExternalIdProvider::TmdbTv, "209867".to_string())],
                aliases: Vec::new(),
                genres: vec!["Animation".to_string(), "Adventure".to_string()],
                synced_now: true,
            })
            .await
            .unwrap();

        let s2 = catalog
            .upsert_series(UpsertSeriesInput {
                media_type: MediaType::Anime,
                title: "Frieren".to_string(),
                year: None,
                overview: None,
                status: None,
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                series_type: SeriesType::Standard,
                broadcast_type: None,
                network_name: None,
                episode_ordering: EpisodeOrdering::TmdbAired,
                tmdb_episode_group_id: None,
                external_ids: vec![(ExternalIdProvider::TmdbTv, "209867".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        assert_eq!(s1.id, s2.id);
        assert_eq!(s2.original_language.as_deref(), Some("ja"));
        assert_eq!(s2.genres.len(), 2);
        let sd = s2.series_details.unwrap();
        assert_eq!(sd.series_type, SeriesType::Anime);
        assert_eq!(sd.broadcast_type.as_deref(), Some("broadcast"));
        assert_eq!(sd.network_name.as_deref(), Some("Nippon TV"));
        assert_eq!(sd.episode_ordering, EpisodeOrdering::TmdbEpisodeGroup);
        assert_eq!(sd.tmdb_episode_group_id.as_deref(), Some("grp123"));
    }

    #[tokio::test]
    async fn media_item_image_urls_reject_unsafe_schemes_and_control_chars() {
        let db = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
        let catalog = CatalogService::new(db, EventBus::new());

        for bad in [
            "javascript:alert(1)",
            "data:image/svg+xml,<svg/>",
            "vbscript:msgbox(1)",
            "file:///etc/passwd",
            "//evil.example/poster.jpg",
            "https://img.example/poster.jpg\nX-Inject: 1",
        ] {
            let err = catalog
                .upsert_movie(UpsertMovieInput {
                    title: "Bad URL Movie".to_string(),
                    year: Some(2024),
                    overview: None,
                    status: None,
                    poster_url: Some(bad.to_string()),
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
                .await
                .unwrap_err();
            assert!(
                matches!(err, CoreError::Validation { .. }),
                "expected validation error for {bad}, got {err:?}"
            );
        }

        let created = catalog
            .upsert_movie(UpsertMovieInput {
                title: "Valid URL Movie".to_string(),
                year: Some(2024),
                overview: None,
                status: None,
                poster_url: Some("https://image.tmdb.org/t/p/w500/ok.jpg".to_string()),
                backdrop_url: Some("http://cdn.local/bg.jpg".to_string()),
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
            .await
            .unwrap();
        assert_eq!(
            created.poster_url.as_deref(),
            Some("https://image.tmdb.org/t/p/w500/ok.jpg")
        );

        // update_media_item also rejects javascript:/data:
        let upd_err = catalog
            .update_media_item(
                created.id,
                UpdateMediaItemInput {
                    backdrop_url: Some(Some("data:text/html,evil".to_string())),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(upd_err, CoreError::Validation { .. }));
    }
}

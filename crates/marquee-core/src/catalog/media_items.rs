use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::{
    collection_parts, collections, episodes, genres, libraries, media_aliases, media_external_ids,
    media_item_credits, media_item_genres, media_items, media_ratings, movie_details, people,
    seasons, series_details, version_target_tags, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId, MediaItemId, MediaType,
    PersonId, SeasonId, SeriesType,
};
use sea_orm::sea_query::{Expr, ExprTrait, Func, LikeExpr, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};

use super::CatalogService;
use super::types::{
    EpisodeView, ExternalIdView, GenreView, MediaAliasView, MediaCatalogFilter, MediaCreditView,
    MediaItemDetail, MediaItemSummary, MovieDetailsView, SeasonWithEpisodesView, SeriesDetailsView,
    UpdateMediaItemInput, UpsertMovieInput, UpsertSeriesInput,
};
use super::validation::{
    MAX_BROADCAST_TYPE_CHARS, MAX_CONTENT_RATING_CHARS, MAX_DATE_CHARS, MAX_EPISODE_GROUP_CHARS,
    MAX_IMAGE_URL_CHARS, MAX_LANGUAGE_CHARS, MAX_NETWORK_NAME_CHARS, clean_opt_len, clean_opt_text,
    clean_status, compute_sort_title, escape_like_literal, map_catalog_db_err, normalize_aliases,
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

                    let (item_id, created, mut current_collection_id) =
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

                    // Link matching collection_parts by TMDB movie ID if present.
                    let mut linked_collection_id: Option<i64> = None;
                    for (provider, val) in &ext_ids {
                        if *provider == ExternalIdProvider::TmdbMovie
                            && let Ok(tmdb_movie_id) = val.parse::<i32>()
                        {
                            let matching_parts = collection_parts::Entity::find()
                                .filter(collection_parts::Column::TmdbMovieId.eq(tmdb_movie_id))
                                .order_by_asc(collection_parts::Column::CollectionId)
                                .all(tx)
                                .await?;
                            for part in matching_parts {
                                let cid = part.collection_id;
                                if part.media_item_id != Some(item_id) {
                                    let mut active_part: collection_parts::ActiveModel = part.into();
                                    active_part.media_item_id = Set(Some(item_id));
                                    active_part.update(tx).await?;
                                }
                                if linked_collection_id.is_none() {
                                    linked_collection_id = Some(cid);
                                }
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
                        current_collection_id = Some(cid);
                    }
                    let _ = current_collection_id;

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

    pub async fn get_item(&self, id: MediaItemId) -> Result<MediaItemDetail, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = media_items::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Media item {} not found",
                id.as_i64()
            )));
        };
        hydrate_media_item_detail(conn, row).await
    }

    pub async fn find_by_external_id(
        &self,
        provider: ExternalIdProvider,
        external_id: &str,
    ) -> Result<Option<MediaItemDetail>, CoreError> {
        let clean = external_id.trim();
        if clean.is_empty() {
            return Ok(None);
        }
        let conn = self.db.read().conn();
        let Some(mapping) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(clean))
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        self.get_item(MediaItemId::new(mapping.media_item_id))
            .await
            .map(Some)
    }

    pub async fn list_items(
        &self,
        filter: MediaCatalogFilter,
        page: PageRequest,
    ) -> Result<Paginated<MediaItemSummary>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();

        if let Some(mt) = filter.media_type {
            cond = cond.add(media_items::Column::MediaType.eq(mt.as_str()));
        }
        if let Some(year) = filter.year {
            cond = cond.add(media_items::Column::Year.eq(year));
        }
        if let Some(cr) = filter
            .content_rating
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cond = cond.add(
                Expr::expr(Func::lower(Expr::col(media_items::Column::ContentRating)))
                    .eq(cr.to_lowercase()),
            );
        }
        if let Some(cid) = filter.collection_id {
            cond = cond.add(media_items::Column::CollectionId.eq(cid.as_i64()));
        }
        if let Some(search) = filter
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let escaped = escape_like_literal(&search.to_lowercase());
            let pattern = format!("%{escaped}%");
            let alias_subquery = Query::select()
                .column(media_aliases::Column::MediaItemId)
                .from(media_aliases::Entity)
                .and_where(
                    Expr::expr(Func::lower(Expr::col(
                        media_aliases::Column::NormalizedAlias,
                    )))
                    .like(LikeExpr::new(&pattern).escape('\\')),
                )
                .to_owned();
            cond = cond.add(
                Condition::any()
                    .add(
                        Expr::expr(Func::lower(Expr::col(media_items::Column::Title)))
                            .like(LikeExpr::new(&pattern).escape('\\')),
                    )
                    .add(
                        Expr::expr(Func::lower(Expr::col(media_items::Column::SortTitle)))
                            .like(LikeExpr::new(&pattern).escape('\\')),
                    )
                    .add(media_items::Column::Id.in_subquery(alias_subquery)),
            );
        }
        if let Some(genre) = filter
            .genre
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let lower_genre = genre.to_lowercase();
            let genre_subquery = Query::select()
                .column(media_item_genres::Column::MediaItemId)
                .from(media_item_genres::Entity)
                .inner_join(
                    genres::Entity,
                    Expr::col((media_item_genres::Entity, media_item_genres::Column::GenreId))
                        .equals((genres::Entity, genres::Column::Id)),
                )
                .and_where(
                    Expr::expr(Func::lower(Expr::col((genres::Entity, genres::Column::Name))))
                        .eq(lower_genre),
                )
                .to_owned();
            cond = cond.add(media_items::Column::Id.in_subquery(genre_subquery));
        }

        if let Some(tmdb_id) = filter.tmdb_id {
            let ext_subquery = Query::select()
                .column(media_external_ids::Column::MediaItemId)
                .from(media_external_ids::Entity)
                .and_where(
                    media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]),
                )
                .and_where(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
                .to_owned();
            cond = cond.add(media_items::Column::Id.in_subquery(ext_subquery));
        }
        if let Some(tvdb_id) = filter.tvdb_id {
            let ext_subquery = Query::select()
                .column(media_external_ids::Column::MediaItemId)
                .from(media_external_ids::Entity)
                .and_where(media_external_ids::Column::Provider.eq("tvdb"))
                .and_where(media_external_ids::Column::ExternalId.eq(tvdb_id.to_string()))
                .to_owned();
            cond = cond.add(media_items::Column::Id.in_subquery(ext_subquery));
        }
        if let Some(imdb_id) = filter
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let ext_subquery = Query::select()
                .column(media_external_ids::Column::MediaItemId)
                .from(media_external_ids::Entity)
                .and_where(media_external_ids::Column::Provider.eq("imdb"))
                .and_where(
                    Expr::expr(Func::lower(Expr::col(
                        media_external_ids::Column::ExternalId,
                    )))
                    .eq(imdb_id.to_ascii_lowercase()),
                )
                .to_owned();
            cond = cond.add(media_items::Column::Id.in_subquery(ext_subquery));
        }
        if filter.library_id.is_some()
            || filter.tag_id.is_some()
            || filter.monitored.is_some()
            || filter.has_file.is_some()
        {
            let mut target_subquery = Query::select();
            target_subquery
                .column((
                    version_targets::Entity,
                    version_targets::Column::MediaItemId,
                ))
                .from(version_targets::Entity);
            if let Some(lib_id) = filter.library_id {
                target_subquery.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                        .eq(lib_id.as_i64()),
                );
            }
            if let Some(monitored) = filter.monitored {
                target_subquery.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::Monitored))
                        .eq(monitored),
                );
            }
            if let Some(has_file) = filter.has_file {
                if has_file {
                    target_subquery.and_where(
                        Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                            .gt(0),
                    );
                } else {
                    target_subquery.and_where(
                        Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                            .eq(0),
                    );
                }
            }
            if let Some(tag_id) = filter.tag_id {
                target_subquery
                    .inner_join(
                        version_target_tags::Entity,
                        Expr::col((
                            version_target_tags::Entity,
                            version_target_tags::Column::VersionTargetId,
                        ))
                        .equals((version_targets::Entity, version_targets::Column::Id)),
                    )
                    .and_where(
                        Expr::col((
                            version_target_tags::Entity,
                            version_target_tags::Column::TagId,
                        ))
                        .eq(tag_id.as_i64()),
                    );
            }
            cond = cond.add(media_items::Column::Id.in_subquery(target_subquery));
        }

        let total = media_items::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let mut query = media_items::Entity::find().filter(cond);
        let desc = filter
            .sort_dir
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case("desc"));
        match filter
            .sort_by
            .as_deref()
            .map(str::trim)
            .unwrap_or("title")
            .to_ascii_lowercase()
            .as_str()
        {
            "year" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::Year)
                } else {
                    query.order_by_asc(media_items::Column::Year)
                };
            }
            "created_at" | "added" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::CreatedAt)
                } else {
                    query.order_by_asc(media_items::Column::CreatedAt)
                };
            }
            "updated_at" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::UpdatedAt)
                } else {
                    query.order_by_asc(media_items::Column::UpdatedAt)
                };
            }
            "rating" | "tmdb_rating" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::TmdbRating)
                } else {
                    query.order_by_asc(media_items::Column::TmdbRating)
                };
            }
            "imdb_rating" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::ImdbRating)
                } else {
                    query.order_by_asc(media_items::Column::ImdbRating)
                };
            }
            _ => {
                query = if desc {
                    query.order_by_desc(media_items::Column::SortTitle)
                } else {
                    query.order_by_asc(media_items::Column::SortTitle)
                };
            }
        }
        let rows = query
            .order_by_asc(media_items::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;

        let items = rows.into_iter().map(model_to_item_summary).collect();
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn list_genres(&self) -> Result<Vec<GenreView>, CoreError> {
        let rows = genres::Entity::find()
            .order_by_asc(genres::Column::Name)
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|g| GenreView {
                id: GenreId::new(g.id),
                name: g.name,
            })
            .collect())
    }

    /// Returns `(all_imdb_ids, has_unrated_imdb_item)` for all library items linked to an IMDb ID.
    pub async fn list_imdb_rating_targets(
        &self,
    ) -> Result<(std::collections::HashSet<String>, bool), CoreError> {
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        let conn = self.db.read().conn();
        let ext_rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq("imdb"))
            .all(conn)
            .await?;
        if ext_rows.is_empty() {
            return Ok((std::collections::HashSet::new(), false));
        }
        let mut ids = std::collections::HashSet::with_capacity(ext_rows.len());
        let mut item_ids = Vec::with_capacity(ext_rows.len());
        for r in ext_rows {
            let clean = r.external_id.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                ids.insert(clean);
                item_ids.push(r.media_item_id);
            }
        }
        let mut has_unrated = false;
        for chunk in item_ids.chunks(500) {
            let unrated = media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .filter(media_items::Column::ImdbRating.is_null())
                .one(conn)
                .await?;
            if unrated.is_some() {
                has_unrated = true;
                break;
            }
        }
        Ok((ids, has_unrated))
    }

    /// Batch-updates `imdb_rating` and `imdb_votes` on `media_items` matching the provided
    /// `imdb_id` (`tt...`) -> `(rating, votes)` map. Returns the number of items updated.
    pub async fn apply_imdb_ratings(
        &self,
        ratings_by_imdb_id: &std::collections::HashMap<String, (f64, i32)>,
    ) -> Result<usize, CoreError> {
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set};
        if ratings_by_imdb_id.is_empty() {
            return Ok(0);
        }
        let ext_rows = {
            let conn = self.db.read().conn();
            media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq("imdb"))
                .all(conn)
                .await?
        };
        let mut updates: Vec<(i64, f64, i32)> = Vec::new();
        for ext in ext_rows {
            let key = ext.external_id.trim().to_ascii_lowercase();
            if let Some(&(rating, votes)) = ratings_by_imdb_id.get(&key)
                && rating.is_finite()
                && (0.0..=10.0).contains(&rating)
                && votes >= 0
            {
                updates.push((ext.media_item_id, rating, votes));
            }
        }
        if updates.is_empty() {
            return Ok(0);
        }
        let now = Utc::now().fixed_offset();
        let mut updated_count = 0usize;
        for chunk in updates.chunks(250) {
            let chunk_vec = chunk.to_vec();
            let count = self
                .db
                .write_tx(|tx| {
                    let chunk_vec = chunk_vec.clone();
                    Box::pin(async move {
                        let mut n = 0usize;
                        for (media_id, rating, votes) in chunk_vec {
                            if let Some(model) =
                                media_items::Entity::find_by_id(media_id).one(tx).await?
                            {
                                let changed = model.imdb_rating != Some(rating)
                                    || model.imdb_votes != Some(votes);
                                if changed {
                                    let mut am: media_items::ActiveModel = model.into();
                                    am.imdb_rating = Set(Some(rating));
                                    am.imdb_votes = Set(Some(votes));
                                    am.updated_at = Set(now);
                                    am.update(tx).await?;
                                    n += 1;
                                }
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

fn model_to_item_summary(row: media_items::Model) -> MediaItemSummary {
    let media_type = row.media_type.parse::<MediaType>().unwrap_or(MediaType::Movie);
    MediaItemSummary {
        id: MediaItemId::new(row.id),
        media_type,
        title: row.title,
        sort_title: row.sort_title,
        year: row.year,
        status: row.status,
        poster_url: row.poster_url,
        backdrop_url: row.backdrop_url,
        tmdb_rating: row.tmdb_rating,
        tmdb_votes: row.tmdb_votes,
        imdb_rating: row.imdb_rating,
        imdb_votes: row.imdb_votes,
        collection_id: row.collection_id.map(CollectionId::new),
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    }
}

async fn hydrate_media_item_detail(
    conn: &DatabaseConnection,
    row: media_items::Model,
) -> Result<MediaItemDetail, CoreError> {
    let media_type = row.media_type.parse::<MediaType>().unwrap_or(MediaType::Movie);
    let movie_details_row = if media_type == MediaType::Movie {
        movie_details::Entity::find_by_id(row.id).one(conn).await?
    } else {
        None
    };
    let series_details_row = if media_type != MediaType::Movie {
        series_details::Entity::find_by_id(row.id).one(conn).await?
    } else {
        None
    };

    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_external_ids::Column::Provider)
        .all(conn)
        .await?;
    let external_ids = ext_rows
        .into_iter()
        .filter_map(|e| {
            e.provider
                .parse::<ExternalIdProvider>()
                .ok()
                .map(|provider| ExternalIdView {
                    provider,
                    external_id: e.external_id,
                })
        })
        .collect();

    let alias_rows = media_aliases::Entity::find()
        .filter(media_aliases::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_aliases::Column::Id)
        .all(conn)
        .await?;
    let aliases = alias_rows
        .into_iter()
        .map(|a| MediaAliasView {
            alias: a.alias,
            language: a.language,
            source: a.source,
        })
        .collect();

    let genre_id_subquery = Query::select()
        .column(media_item_genres::Column::GenreId)
        .from(media_item_genres::Entity)
        .and_where(Expr::col(media_item_genres::Column::MediaItemId).eq(row.id))
        .to_owned();
    let genre_list = genres::Entity::find()
        .filter(genres::Column::Id.in_subquery(genre_id_subquery))
        .order_by_asc(genres::Column::Name)
        .all(conn)
        .await?
        .into_iter()
        .map(|g| GenreView {
            id: GenreId::new(g.id),
            name: g.name,
        })
        .collect();

    let credit_rows = media_item_credits::Entity::find()
        .filter(media_item_credits::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_item_credits::Column::CreditType)
        .order_by_asc(media_item_credits::Column::BillingOrder)
        .order_by_asc(media_item_credits::Column::Id)
        .all(conn)
        .await?;
    let credits = if credit_rows.is_empty() {
        Vec::new()
    } else {
        let person_ids: Vec<i64> = credit_rows.iter().map(|c| c.person_id).collect();
        let person_map: HashMap<i64, people::Model> = people::Entity::find()
            .filter(people::Column::Id.is_in(person_ids))
            .all(conn)
            .await?
            .into_iter()
            .map(|p| (p.id, p))
            .collect();
        credit_rows
            .into_iter()
            .filter_map(|c| {
                let p = person_map.get(&c.person_id)?;
                Some(MediaCreditView {
                    person_id: PersonId::new(p.id),
                    tmdb_person_id: p.tmdb_id,
                    name: p.name.clone(),
                    profile_url: p.profile_url.clone(),
                    credit_type: c.credit_type,
                    department: c.department,
                    job: c.job,
                    character_name: c.character_name,
                    billing_order: c.billing_order,
                })
            })
            .collect()
    };

    let seasons = if media_type == MediaType::Movie {
        Vec::new()
    } else {
        let season_rows = seasons::Entity::find()
            .filter(seasons::Column::MediaItemId.eq(row.id))
            .order_by_asc(seasons::Column::SeasonNumber)
            .all(conn)
            .await?;
        let episode_rows = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(row.id))
            .order_by_asc(episodes::Column::SeasonNumber)
            .order_by_asc(episodes::Column::EpisodeNumber)
            .all(conn)
            .await?;

        let mut eps_by_season: HashMap<i64, Vec<EpisodeView>> = HashMap::new();
        for ep in episode_rows {
            eps_by_season
                .entry(ep.season_id)
                .or_default()
                .push(EpisodeView {
                    id: EpisodeId::new(ep.id),
                    season_id: SeasonId::new(ep.season_id),
                    season_number: ep.season_number,
                    episode_number: ep.episode_number,
                    absolute_number: ep.absolute_number,
                    scene_season_number: ep.scene_season_number,
                    scene_episode_number: ep.scene_episode_number,
                    scene_absolute_number: ep.scene_absolute_number,
                    title: ep.title,
                    overview: ep.overview,
                    air_date: ep.air_date,
                    air_timestamp: ep.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
                    runtime_mins: ep.runtime_mins,
                });
        }

        season_rows
            .into_iter()
            .map(|s| {
                let episodes = eps_by_season.remove(&s.id).unwrap_or_default();
                SeasonWithEpisodesView {
                    id: SeasonId::new(s.id),
                    season_number: s.season_number,
                    name: s.name,
                    overview: s.overview,
                    poster_url: s.poster_url,
                    air_date: s.air_date,
                    episodes,
                }
            })
            .collect()
    };

    let collection_name = if let Some(cid) = row.collection_id {
        collections::Entity::find_by_id(cid)
            .one(conn)
            .await?
            .map(|c| c.title)
    } else {
        None
    };

    let rating_rows = media_ratings::Entity::find()
        .filter(media_ratings::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_ratings::Column::Source)
        .all(conn)
        .await?;
    let ratings = rating_rows
        .into_iter()
        .filter_map(|r| {
            r.source
                .parse::<marquee_domain::RatingSource>()
                .ok()
                .map(|source| super::types::MediaRatingView {
                    source,
                    score: r.score,
                    normalized_score: r.normalized_score,
                    votes: r.votes,
                    url: r.url,
                    fetched_at: r.fetched_at.with_timezone(&Utc),
                })
        })
        .collect();

    Ok(MediaItemDetail {
        id: MediaItemId::new(row.id),
        media_type,
        title: row.title,
        sort_title: row.sort_title,
        year: row.year,
        overview: row.overview,
        status: row.status,
        poster_url: row.poster_url,
        backdrop_url: row.backdrop_url,
        runtime_mins: row.runtime_mins,
        content_rating: row.content_rating,
        tmdb_rating: row.tmdb_rating,
        tmdb_votes: row.tmdb_votes,
        imdb_rating: row.imdb_rating,
        imdb_votes: row.imdb_votes,
        original_language: row.original_language,
        collection_id: row.collection_id.map(CollectionId::new),
        collection_name,
        last_metadata_sync_at: row.last_metadata_sync_at.map(|ts| ts.with_timezone(&Utc)),
        movie_details: movie_details_row.map(|md| MovieDetailsView {
            in_cinemas_date: md.in_cinemas_date,
            digital_release_date: md.digital_release_date,
            physical_release_date: md.physical_release_date,
        }),
        series_details: series_details_row.map(|sd| SeriesDetailsView {
            series_type: sd.series_type.parse::<SeriesType>().unwrap_or(SeriesType::Standard),
            broadcast_type: sd.broadcast_type,
            network_name: sd.network_name,
            episode_ordering: sd
                .episode_ordering
                .parse::<EpisodeOrdering>()
                .unwrap_or(EpisodeOrdering::TmdbAired),
            tmdb_episode_group_id: sd.tmdb_episode_group_id,
        }),
        external_ids,
        aliases,
        genres: genre_list,
        ratings,
        credits,
        seasons,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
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

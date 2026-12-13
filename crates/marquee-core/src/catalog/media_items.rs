use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::{
    collection_parts, collections, episodes, genres, libraries, media_aliases, media_external_ids,
    media_item_genres, media_items, movie_details, seasons, series_details, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId, MediaItemId, MediaType,
    SeasonId, SeriesType,
};
use sea_orm::sea_query::{Expr, ExprTrait, Func, LikeExpr, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};

use super::CatalogService;
use super::types::{
    EpisodeView, ExternalIdView, GenreView, MediaAliasView, MediaCatalogFilter, MediaItemDetail,
    MediaItemSummary, MovieDetailsView, SeasonWithEpisodesView, SeriesDetailsView,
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

impl CatalogService {
    pub async fn upsert_movie(&self, input: UpsertMovieInput) -> Result<MediaItemDetail, CoreError> {
        let title = validate_title(&input.title)?;
        let runtime_mins = validate_runtime_mins(input.runtime_mins)?;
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
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genre_names = genre_names.clone();
                Box::pin(async move {
                    let resolved_id =
                        resolve_existing_item_id(tx, MediaType::Movie, &ext_ids).await?;
                    let status = clean_status(input.status.as_deref());
                    let overview = clean_opt_text(input.overview);
                    let poster_url = clean_opt_len(input.poster_url, MAX_IMAGE_URL_CHARS);
                    let backdrop_url = clean_opt_len(input.backdrop_url, MAX_IMAGE_URL_CHARS);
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
                            let mut active: media_items::ActiveModel = existing.into();
                            active.title = Set(title);
                            active.sort_title = Set(sort_title);
                            active.year = Set(input.year);
                            active.overview = Set(overview);
                            active.status = Set(status);
                            active.poster_url = Set(poster_url);
                            active.backdrop_url = Set(backdrop_url);
                            active.runtime_mins = Set(runtime_mins);
                            active.content_rating = Set(content_rating);
                            active.original_language = Set(original_language);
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
                        let mut active: movie_details::ActiveModel = existing_md.into();
                        active.in_cinemas_date = Set(in_cinemas_date);
                        active.digital_release_date = Set(digital_release_date);
                        active.physical_release_date = Set(physical_release_date);
                        active.update(tx).await?;
                    } else {
                        movie_details::ActiveModel {
                            media_item_id: Set(item_id),
                            in_cinemas_date: Set(in_cinemas_date),
                            digital_release_date: Set(digital_release_date),
                            physical_release_date: Set(physical_release_date),
                        }
                        .insert(tx)
                        .await?;
                    }

                    upsert_external_ids(tx, item_id, &ext_ids, false).await?;
                    sync_aliases(tx, item_id, &aliases).await?;
                    sync_genres(tx, item_id, &genre_names).await?;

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
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genre_names = genre_names.clone();
                Box::pin(async move {
                    let resolved_id =
                        resolve_existing_item_id(tx, input.media_type, &ext_ids).await?;
                    let status = clean_status(input.status.as_deref());
                    let overview = clean_opt_text(input.overview);
                    let poster_url = clean_opt_len(input.poster_url, MAX_IMAGE_URL_CHARS);
                    let backdrop_url = clean_opt_len(input.backdrop_url, MAX_IMAGE_URL_CHARS);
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
                        let mut active: media_items::ActiveModel = existing.into();
                        active.media_type = Set(input.media_type.as_str().to_string());
                        active.title = Set(title);
                        active.sort_title = Set(sort_title);
                        active.year = Set(input.year);
                        active.overview = Set(overview);
                        active.status = Set(status);
                        active.poster_url = Set(poster_url);
                        active.backdrop_url = Set(backdrop_url);
                        active.runtime_mins = Set(runtime_mins);
                        active.content_rating = Set(content_rating);
                        active.original_language = Set(original_language);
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
                        let mut active: series_details::ActiveModel = existing_sd.into();
                        active.series_type = Set(input.series_type.as_str().to_string());
                        active.broadcast_type = Set(broadcast_type);
                        active.network_name = Set(network_name);
                        active.episode_ordering = Set(input.episode_ordering.as_str().to_string());
                        active.tmdb_episode_group_id = Set(tmdb_episode_group_id);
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
                    sync_genres(tx, item_id, &genre_names).await?;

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
        let clean_aliases = input.aliases.as_deref().map(normalize_aliases);
        let clean_genres = input.genres.as_deref().map(normalize_genres);
        let now = Utc::now().fixed_offset();

        self.db
            .write_tx(|tx| {
                let input = input.clone();
                let clean_title = clean_title.clone();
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
                    if let Some(poster) = input.poster_url {
                        active.poster_url = Set(clean_opt_len(poster, MAX_IMAGE_URL_CHARS));
                    }
                    if let Some(backdrop) = input.backdrop_url {
                        active.backdrop_url = Set(clean_opt_len(backdrop, MAX_IMAGE_URL_CHARS));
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

        let total = media_items::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let rows = media_items::Entity::find()
            .filter(cond)
            .order_by_asc(media_items::Column::SortTitle)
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
        seasons,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
}

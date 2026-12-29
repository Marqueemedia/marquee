//! Collection upsert, TMDB collection synchronization, and movie-link bookkeeping.
//!
//! Owns `CatalogService` write/sync methods (`upsert_collection`, `sync_collection*`,
//! `ensure_collection_from_tmdb`, `mark_movies_collection_checked`) and unlinked-movie queries.
//! Does *not* own collection list/detail read projections (`collections::queries`).
//! Invariant: acquires `catalog:collection:{tmdb_id}` PG advisory lock and chunks part inserts.

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use marquee_db::entities::{
    collection_parts, collections, media_external_ids, media_items,
    movie_details, version_targets,
};
use marquee_domain::{
    CollectionId, ExternalIdProvider, MediaItemId, MediaType, MinimumAvailability,
};
use marquee_integrations::metadata::TmdbClient;
use sea_orm::sea_query::{Expr, ExprTrait, OnConflict, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};

use crate::catalog::{CATALOG_BATCH_CHUNK_SIZE, CatalogService};
use crate::catalog::media_items::validate_opt_image_url;
use crate::catalog::types::{
    CollectionDetail,
    UpsertCollectionInput, UpsertCollectionPartInput,
};
use crate::catalog::validation::{
    MAX_DATE_CHARS, MAX_TITLE_CHARS, clean_opt_len, clean_opt_text, validate_collection_title,
};
use crate::error::CoreError;


impl CatalogService {
    pub async fn upsert_collection(
        &self,
        input: UpsertCollectionInput,
    ) -> Result<CollectionDetail, CoreError> {
        let title = validate_collection_title(&input.title)?;
        if input.tmdb_id <= 0 {
            return Err(CoreError::validation(
                "Collection tmdb_id must be positive",
                Some("tmdb_id"),
            ));
        }
        let poster_url = validate_opt_image_url(input.poster_url.clone(), "poster_url")?;
        let backdrop_url = validate_opt_image_url(input.backdrop_url.clone(), "backdrop_url")?;
        let mut validated_parts = Vec::with_capacity(input.parts.len());
        for mut part in input.parts {
            part.poster_url = validate_opt_image_url(part.poster_url, "parts.poster_url")?;
            validated_parts.push(part);
        }
        let now = Utc::now().fixed_offset();

        let (cid, deferred_artwork) = self
            .db
            .write_tx_retry(|tx| {
                let tmdb_id = input.tmdb_id;
                let overview_in = input.overview.clone();
                let parts_in = validated_parts.clone();
                let title = title.clone();
                let poster_url = poster_url.clone();
                let backdrop_url = backdrop_url.clone();
                Box::pin(async move {
                    let pre_cid: Option<i64> = collections::Entity::find()
                        .select_only()
                        .column(collections::Column::Id)
                        .filter(collections::Column::TmdbId.eq(tmdb_id))
                        .into_tuple::<i64>()
                        .one(tx)
                        .await?;
                    let mut advisory_keys = vec![format!("catalog:collection:{tmdb_id}")];
                    if let Some(id) = pre_cid {
                        advisory_keys.push(crate::artwork::collection_artwork_lock_key(id));
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    marquee_db::acquire_tx_advisory_locks(tx, &advisory_refs).await?;
                    let overview = clean_opt_text(overview_in);

                    let existing = collections::Entity::find()
                        .filter(collections::Column::TmdbId.eq(tmdb_id))
                        .one(tx)
                        .await?;
                    let is_new_col = existing.is_none();
                    let col_row = if let Some(col) = existing {
                        let mut active: collections::ActiveModel = col.into();
                        active.title = Set(title);
                        active.overview = Set(overview);
                        active.poster_url = Set(poster_url);
                        active.backdrop_url = Set(backdrop_url);
                        active.last_synced_at = Set(Some(now));
                        active.updated_at = Set(now);
                        active.update(tx).await?
                    } else {
                        collections::ActiveModel {
                            tmdb_id: Set(tmdb_id),
                            title: Set(title),
                            overview: Set(overview),
                            poster_url: Set(poster_url),
                            backdrop_url: Set(backdrop_url),
                            monitored: Set(false),
                            library_id: Set(None),
                            root_folder_id: Set(None),
                            quality_profile_id: Set(None),
                            minimum_availability: Set(
                                MinimumAvailability::Released.as_str().to_string()
                            ),
                            search_on_add: Set(false),
                            last_synced_at: Set(Some(now)),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?
                    };
                    let cid = col_row.id;
                    let col_art_lock = if is_new_col {
                        Some(crate::artwork::CollectionArtworkLock::for_uncommitted_insert(
                            tx, cid,
                        ))
                    } else if pre_cid == Some(cid) {
                        Some(crate::artwork::CollectionArtworkLock::from_acquired_keys(
                            tx,
                            cid,
                            &advisory_keys,
                        ))
                    } else {
                        None
                    };
                    let deferred_artwork = if let Some(lock) = col_art_lock {
                        let _ = crate::artwork::sync_collection_artwork_unlocked_tx(
                            tx,
                            &lock,
                            col_row.poster_url.as_deref(),
                            col_row.backdrop_url.as_deref(),
                            now,
                        )
                        .await?;
                        None
                    } else {
                        Some((cid, col_row.poster_url.clone(), col_row.backdrop_url.clone()))
                    };

                    // Resolve matching movies already in the catalog by tmdb_movie ID.
                    let part_ids_str: Vec<String> = parts_in
                        .iter()
                        .filter(|p| p.tmdb_movie_id > 0)
                        .map(|p| p.tmdb_movie_id.to_string())
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();
                    let mut tmdb_to_item: HashMap<i32, i64> = HashMap::new();
                    for chunk in part_ids_str.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                        let ext_rows = media_external_ids::Entity::find()
                            .filter(
                                media_external_ids::Column::Provider
                                    .eq(ExternalIdProvider::TmdbMovie.as_str()),
                            )
                            .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                            .all(tx)
                            .await?;
                        for row in ext_rows {
                            if let Ok(tmdb_num) = row.external_id.parse::<i32>() {
                                tmdb_to_item.insert(tmdb_num, row.media_item_id);
                            }
                        }
                    }

                    collection_parts::Entity::delete_many()
                        .filter(collection_parts::Column::CollectionId.eq(cid))
                        .exec(tx)
                        .await?;

                    let mut seen_parts = BTreeSet::new();
                    let mut matched_item_ids: BTreeSet<i64> = BTreeSet::new();
                    let mut part_models: Vec<collection_parts::ActiveModel> = Vec::new();
                    for part in parts_in {
                        if part.tmdb_movie_id <= 0 || !seen_parts.insert(part.tmdb_movie_id) {
                            continue;
                        }
                        let part_title = part.title.trim();
                        if part_title.is_empty() {
                            continue;
                        }
                        let matched_item_id = tmdb_to_item.get(&part.tmdb_movie_id).copied();
                        if let Some(mid) = matched_item_id {
                            matched_item_ids.insert(mid);
                        }
                        part_models.push(collection_parts::ActiveModel {
                            collection_id: Set(cid),
                            tmdb_movie_id: Set(part.tmdb_movie_id),
                            title: Set(part_title.chars().take(MAX_TITLE_CHARS).collect()),
                            year: Set(part.year),
                            poster_url: Set(part.poster_url),
                            release_date: Set(clean_opt_len(part.release_date, MAX_DATE_CHARS)),
                            media_item_id: Set(matched_item_id),
                        });
                    }
                    // 7 columns per row => 125 rows keeps SQLite bind params <= 875 (< 999 limit).
                    for chunk in part_models.chunks(125) {
                        collection_parts::Entity::insert_many(chunk.to_vec())
                            .exec(tx)
                            .await?;
                    }

                    // Clear stale collection_id links on media_items no longer in this collection.
                    let existing_linked_ids: Vec<i64> = media_items::Entity::find()
                        .select_only()
                        .column(media_items::Column::Id)
                        .filter(media_items::Column::CollectionId.eq(cid))
                        .into_tuple()
                        .all(tx)
                        .await?;
                    let stale_ids: Vec<i64> = existing_linked_ids
                        .into_iter()
                        .filter(|id| !matched_item_ids.contains(id))
                        .collect();
                    for chunk in stale_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                        media_items::Entity::update_many()
                            .col_expr(
                                media_items::Column::CollectionId,
                                Expr::value(Option::<i64>::None),
                            )
                            .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                            .exec(tx)
                            .await?;
                    }

                    if !matched_item_ids.is_empty() {
                        let matched_vec: Vec<i64> = matched_item_ids.into_iter().collect();
                        for chunk in matched_vec.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                            media_items::Entity::update_many()
                                .col_expr(media_items::Column::CollectionId, Expr::value(Some(cid)))
                                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }

                        // Inherit default library / root folder / profile from the first matched
                        // movie's version target when the collection has no library assigned yet.
                        if let Some(col_row) = collections::Entity::find_by_id(cid).one(tx).await?
                            && col_row.library_id.is_none()
                        {
                            let mut earliest_vt: Option<version_targets::Model> = None;
                            for chunk in matched_vec.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                                if let Some(vt) = version_targets::Entity::find()
                                    .filter(
                                        version_targets::Column::MediaItemId.is_in(chunk.to_vec()),
                                    )
                                    .order_by_asc(version_targets::Column::Id)
                                    .one(tx)
                                    .await?
                                {
                                    match &earliest_vt {
                                        Some(cur) if cur.id <= vt.id => {}
                                        _ => earliest_vt = Some(vt),
                                    }
                                }
                            }
                            if let Some(vt) = earliest_vt {
                                let mut active_col: collections::ActiveModel = col_row.into();
                                active_col.library_id = Set(Some(vt.library_id));
                                active_col.root_folder_id = Set(Some(vt.root_folder_id));
                                if active_col.quality_profile_id.as_ref().is_none() {
                                    active_col.quality_profile_id = Set(vt.quality_profile_id);
                                }
                                active_col.update(tx).await?;
                            }
                        }
                    }

                    Ok::<_, CoreError>((CollectionId::new(cid), deferred_artwork))
                })
            })
            .await?;

        if let Some((col_id, poster, backdrop)) = deferred_artwork {
            self.db
                .write_tx_retry(|tx| {
                    let poster = poster.clone();
                    let backdrop = backdrop.clone();
                    Box::pin(async move {
                        let _ = crate::artwork::sync_collection_artwork_in_tx(
                            tx,
                            col_id,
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
        self.get_collection(cid).await
    }

    /// Fetches collection details from TMDB and upserts the collection + parts + movie links.
    pub async fn sync_collection_from_tmdb(
        &self,
        tmdb: &TmdbClient,
        collection_tmdb_id: i32,
    ) -> Result<CollectionDetail, CoreError> {
        let details = tmdb
            .collection_details(collection_tmdb_id)
            .await
            .map_err(|e| CoreError::External(e.to_string()))?;
        let parts: Vec<UpsertCollectionPartInput> = details
            .parts
            .into_iter()
            .map(|p| UpsertCollectionPartInput {
                tmdb_movie_id: p.tmdb_id,
                title: p.title,
                year: p.year,
                poster_url: p.poster_url,
                release_date: p.release_date,
            })
            .collect();
        self.upsert_collection(UpsertCollectionInput {
            tmdb_id: details.tmdb_id,
            title: details.title,
            overview: details.overview,
            poster_url: details.poster_url,
            backdrop_url: details.backdrop_url,
            parts,
        })
        .await
    }

    /// Ensures a TMDB collection exists locally (fetching from TMDB only if not yet synced).
    pub async fn ensure_collection_from_tmdb(
        &self,
        tmdb: &TmdbClient,
        collection_tmdb_id: i32,
    ) -> Result<CollectionId, CoreError> {
        let existing = {
            let conn = self.db.read().conn();
            collections::Entity::find()
                .filter(collections::Column::TmdbId.eq(collection_tmdb_id))
                .one(conn)
                .await?
        };
        if let Some(col) = existing
            && col.last_synced_at.is_some()
        {
            return Ok(CollectionId::new(col.id));
        }
        let detail = self
            .sync_collection_from_tmdb(tmdb, collection_tmdb_id)
            .await?;
        Ok(detail.summary.id)
    }

    /// Refreshes a single local collection by ID using the TMDB provider configured in `settings`.
    pub async fn sync_collection(
        &self,
        id: CollectionId,
        settings: &crate::settings::SettingsService,
    ) -> Result<CollectionDetail, CoreError> {
        let tmdb = settings.tmdb_client().await?;
        self.sync_collection_by_id(&tmdb, id).await
    }

    /// Refreshes a single local collection from TMDB by its local `CollectionId`.
    pub async fn sync_collection_by_id(
        &self,
        tmdb: &TmdbClient,
        id: CollectionId,
    ) -> Result<CollectionDetail, CoreError> {
        let tmdb_id = {
            let conn = self.db.read().conn();
            let Some(row) = collections::Entity::find_by_id(id.as_i64())
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound(format!(
                    "Collection {} not found",
                    id.as_i64()
                )));
            };
            row.tmdb_id
        };
        self.sync_collection_from_tmdb(tmdb, tmdb_id).await
    }

    /// Returns all local collection TMDB IDs without pagination caps or parts hydration.
    pub(in crate::catalog) async fn list_all_collection_tmdb_ids(&self) -> Result<Vec<i32>, CoreError> {
        let conn = self.db.read().conn();
        let ids: Vec<i32> = collections::Entity::find()
            .select_only()
            .column(collections::Column::TmdbId)
            .order_by_asc(collections::Column::Id)
            .into_tuple()
            .all(conn)
            .await?;
        Ok(ids)
    }

    /// Returns `(media_item_id, tmdb_movie_id)` pairs for movies not yet linked to a collection
    /// AND not yet probed for collection membership (`movie_details.collection_checked_at IS NULL`).
    pub async fn list_unlinked_unchecked_movies(
        &self,
    ) -> Result<Vec<(MediaItemId, i32)>, CoreError> {
        let conn = self.db.read().conn();
        let mut checked_exists = Query::select();
        checked_exists
            .expr(Expr::val(1))
            .from(movie_details::Entity)
            .and_where(
                Expr::col((movie_details::Entity, movie_details::Column::MediaItemId))
                    .equals((media_items::Entity, media_items::Column::Id)),
            )
            .and_where(
                Expr::col((
                    movie_details::Entity,
                    movie_details::Column::CollectionCheckedAt,
                ))
                .is_not_null(),
            );

        let unlinked_ids: Vec<i64> = media_items::Entity::find()
            .select_only()
            .column(media_items::Column::Id)
            .filter(media_items::Column::MediaType.eq(MediaType::Movie.as_str()))
            .filter(media_items::Column::CollectionId.is_null())
            .filter(Expr::exists(checked_exists).not())
            .order_by_asc(media_items::Column::Id)
            .into_tuple()
            .all(conn)
            .await?;
        if unlinked_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut pairs = Vec::new();
        for chunk in unlinked_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            let rows = media_external_ids::Entity::find()
                .filter(
                    media_external_ids::Column::Provider
                        .eq(ExternalIdProvider::TmdbMovie.as_str()),
                )
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                .order_by_asc(media_external_ids::Column::MediaItemId)
                .all(conn)
                .await?;
            for row in rows {
                if let Ok(tid) = row.external_id.parse::<i32>()
                    && tid > 0
                {
                    pairs.push((MediaItemId::new(row.media_item_id), tid));
                }
            }
        }
        Ok(pairs)
    }

    /// Returns TMDB IDs of movies in the library that are not yet linked to a collection
    /// and have not yet had `movie_details.collection_checked_at` stamped.
    pub async fn list_unlinked_movie_tmdb_ids(&self) -> Result<Vec<i32>, CoreError> {
        let pairs = self.list_unlinked_unchecked_movies().await?;
        let tmdb_ids: BTreeSet<i32> = pairs.into_iter().map(|(_, tid)| tid).collect();
        Ok(tmdb_ids.into_iter().collect())
    }

    /// Stamps `movie_details.collection_checked_at = Some(now)` for probed movies so standalone
    /// movies are not re-polled against TMDB on subsequent `collection_sync` runs.
    pub async fn mark_movies_collection_checked(
        &self,
        media_item_ids: &[MediaItemId],
    ) -> Result<(), CoreError> {
        if media_item_ids.is_empty() {
            return Ok(());
        }
        let unique_ids: Vec<i64> = media_item_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let now = Utc::now().fixed_offset();
        for chunk in unique_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            let chunk_vec = chunk.to_vec();
            self.db
                .write_tx(|tx| {
                    let chunk_vec = chunk_vec.clone();
                    Box::pin(async move {
                        let models: Vec<movie_details::ActiveModel> = chunk_vec
                            .into_iter()
                            .map(|mid| movie_details::ActiveModel {
                                media_item_id: Set(mid),
                                in_cinemas_date: Set(None),
                                digital_release_date: Set(None),
                                physical_release_date: Set(None),
                                collection_checked_at: Set(Some(now)),
                                ..Default::default()
                            })
                            .collect();
                        movie_details::Entity::insert_many(models)
                            .on_conflict(
                                OnConflict::column(movie_details::Column::MediaItemId)
                                    .update_column(movie_details::Column::CollectionCheckedAt)
                                    .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
        }
        Ok(())
    }

}

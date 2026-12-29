//! Collection read projections (`list_collections`, `get_collection`) and user metadata updates.
//!
//! Owns `CatalogService::{list_collections, get_collection, update_collection}` and shared
//! enriched part-map / summary projection builders. Does *not* own TMDB sync (`collections::sync`).
//! Invariant: `list_collections` and `get_collection` read exclusively from `ReadDb`.

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use marquee_db::entities::{
    collection_parts, collections, import_exclusions, libraries, quality_profiles, root_folders, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    CollectionId, LibraryId, MediaItemId, MediaType, MinimumAvailability,
    QualityProfileId, RootFolderId,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};

use crate::catalog::{CATALOG_BATCH_CHUNK_SIZE, CatalogService};
use crate::catalog::types::{
    CollectionDetail, CollectionPartView, CollectionSummary, UpdateCollectionInput,
};
use crate::error::{CoreError, is_foreign_key_violation};


impl CatalogService {
    pub async fn list_collections(
        &self,
        page: PageRequest,
    ) -> Result<Paginated<CollectionSummary>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let total = collections::Entity::find().count(conn).await?;
        let rows = collections::Entity::find()
            .order_by_asc(collections::Column::Title)
            .order_by_asc(collections::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;

        let col_ids: Vec<i64> = rows.iter().map(|c| c.id).collect();
        let revs_map = crate::artwork::load_collection_artwork_revs_conn(conn, &col_ids)
            .await
            .unwrap_or_default();
        let mut parts_by_col = load_enriched_collection_parts_map(conn, &rows).await?;
        let items = rows
            .into_iter()
            .map(|c| {
                let parts = parts_by_col.remove(&c.id).unwrap_or_default();
                let revs = revs_map.get(&c.id);
                build_collection_summary(c, parts, revs)
            })
            .collect();
        Ok(Paginated::new(items, norm, total))
    }

    /// Returns `true` when `collection_id` is explicitly assigned to `library_id` OR has at
    /// least one part whose `media_item_id` owns a `version_targets` row inside `library_id`.
    pub async fn collection_visible_in_library(
        &self,
        collection_id: CollectionId,
        library_id: LibraryId,
    ) -> Result<bool, CoreError> {
        let conn = self.db.read().conn();
        let Some(col) = collections::Entity::find_by_id(collection_id.as_i64())
            .one(conn)
            .await?
        else {
            return Ok(false);
        };
        collection_visible_in_library_conn(conn, &col, library_id).await
    }

    /// Lists all collections visible in `library_id` (or all when `None`), optionally filtered by
    /// `tmdb_id`, without silent 200-row pagination truncation.
    pub async fn list_collections_for_library(
        &self,
        library_id: Option<LibraryId>,
        tmdb_id: Option<i64>,
    ) -> Result<Vec<CollectionSummary>, CoreError> {
        let conn = self.db.read().conn();
        let mut q = collections::Entity::find()
            .order_by_asc(collections::Column::Title)
            .order_by_asc(collections::Column::Id);
        if let Some(tid) = tmdb_id {
            let Ok(tid32) = i32::try_from(tid) else {
                return Ok(Vec::new());
            };
            q = q.filter(collections::Column::TmdbId.eq(tid32));
        }
        let rows = q.all(conn).await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let filtered_rows = if let Some(lib_id) = library_id {
            let col_ids: Vec<i64> = rows.iter().map(|c| c.id).collect();
            let mut part_to_cols: HashMap<i64, Vec<i64>> = HashMap::new();
            for chunk in col_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                let parts = collection_parts::Entity::find()
                    .filter(collection_parts::Column::CollectionId.is_in(chunk.to_vec()))
                    .filter(collection_parts::Column::MediaItemId.is_not_null())
                    .all(conn)
                    .await?;
                for p in parts {
                    if let Some(mid) = p.media_item_id {
                        part_to_cols.entry(mid).or_default().push(p.collection_id);
                    }
                }
            }
            let mut visible_cols: BTreeSet<i64> = rows
                .iter()
                .filter(|c| c.library_id == Some(lib_id.as_i64()))
                .map(|c| c.id)
                .collect();
            let media_ids: Vec<i64> = part_to_cols.keys().copied().collect();
            for chunk in media_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                let hits: Vec<i64> = version_targets::Entity::find()
                    .select_only()
                    .column(version_targets::Column::MediaItemId)
                    .filter(version_targets::Column::LibraryId.eq(lib_id.as_i64()))
                    .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
                    .into_tuple()
                    .all(conn)
                    .await?;
                for mid in hits {
                    if let Some(cids) = part_to_cols.get(&mid) {
                        visible_cols.extend(cids.iter().copied());
                    }
                }
            }
            rows.into_iter()
                .filter(|c| visible_cols.contains(&c.id))
                .collect()
        } else {
            rows
        };
        let col_ids: Vec<i64> = filtered_rows.iter().map(|c| c.id).collect();
        let revs_map = crate::artwork::load_collection_artwork_revs_conn(conn, &col_ids)
            .await
            .unwrap_or_default();
        let mut parts_by_col = load_enriched_collection_parts_map(conn, &filtered_rows).await?;
        Ok(filtered_rows
            .into_iter()
            .map(|c| {
                let parts = parts_by_col.remove(&c.id).unwrap_or_default();
                let revs = revs_map.get(&c.id);
                build_collection_summary(c, parts, revs)
            })
            .collect())
    }

    pub async fn get_collection(&self, id: CollectionId) -> Result<CollectionDetail, CoreError> {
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
        let revs_map = crate::artwork::load_collection_artwork_revs_conn(conn, &[row.id])
            .await
            .unwrap_or_default();
        let mut parts_by_col =
            load_enriched_collection_parts_map(conn, std::slice::from_ref(&row)).await?;
        let parts = parts_by_col.remove(&row.id).unwrap_or_default();
        let summary = build_collection_summary(row.clone(), parts.clone(), revs_map.get(&row.id));
        Ok(CollectionDetail { summary, parts })
    }

    pub async fn update_collection(
        &self,
        id: CollectionId,
        input: UpdateCollectionInput,
    ) -> Result<CollectionDetail, CoreError> {
        self.update_collection_scoped(id, None, input).await
    }

    /// Updates a single collection, optionally enforcing `required_library_scope` inside the same
    /// write transaction to prevent scope-check TOCTOU races.
    pub async fn update_collection_scoped(
        &self,
        id: CollectionId,
        required_library_scope: Option<LibraryId>,
        input: UpdateCollectionInput,
    ) -> Result<CollectionDetail, CoreError> {
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx(|tx| {
                let input = input.clone();
                Box::pin(async move {
                    apply_collection_update_in_tx(tx, id, required_library_scope, &input, now).await
                })
            })
            .await?;

        self.get_collection(id).await
    }

    /// Atomically updates multiple collections in a single write transaction.
    ///
    /// Deduplicates `ids` (preserving caller order in the returned vector) and updates rows in
    /// sorted primary-key order for deterministic PostgreSQL lock ordering. Any missing ID,
    /// out-of-scope row, or per-row invariant violation rolls back the entire batch.
    pub async fn bulk_update_collections(
        &self,
        ids: &[CollectionId],
        required_library_scope: Option<LibraryId>,
        input: UpdateCollectionInput,
    ) -> Result<Vec<CollectionDetail>, CoreError> {
        let mut seen = BTreeSet::new();
        let mut ordered_ids = Vec::with_capacity(ids.len());
        for &id in ids {
            if seen.insert(id.as_i64()) {
                ordered_ids.push(id);
            }
        }
        if ordered_ids.is_empty() {
            return Ok(Vec::new());
        }

        let sorted_ids: Vec<i64> = seen.into_iter().collect();
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx(|tx| {
                let sorted_ids = sorted_ids.clone();
                let input = input.clone();
                Box::pin(async move {
                    for raw_id in sorted_ids {
                        apply_collection_update_in_tx(
                            tx,
                            CollectionId::new(raw_id),
                            required_library_scope,
                            &input,
                            now,
                        )
                        .await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        let conn = self.db.read().conn();
        let mut rows = Vec::with_capacity(ordered_ids.len());
        for chunk in ordered_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            let chunk_ids: Vec<i64> = chunk.iter().map(|id| id.as_i64()).collect();
            let mut batch = collections::Entity::find()
                .filter(collections::Column::Id.is_in(chunk_ids))
                .all(conn)
                .await?;
            rows.append(&mut batch);
        }
        let col_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let revs_map = crate::artwork::load_collection_artwork_revs_conn(conn, &col_ids)
            .await
            .unwrap_or_default();
        let mut parts_by_col = load_enriched_collection_parts_map(conn, &rows).await?;
        let mut details_by_id: HashMap<i64, CollectionDetail> = rows
            .into_iter()
            .map(|r| {
                let id = r.id;
                let parts = parts_by_col.remove(&id).unwrap_or_default();
                let summary = build_collection_summary(r, parts.clone(), revs_map.get(&id));
                (id, CollectionDetail { summary, parts })
            })
            .collect();
        Ok(ordered_ids
            .into_iter()
            .filter_map(|id| details_by_id.remove(&id.as_i64()))
            .collect())
    }
}

async fn collection_visible_in_library_conn<C: ConnectionTrait>(
    conn: &C,
    col: &collections::Model,
    library_id: LibraryId,
) -> Result<bool, CoreError> {
    if col.library_id == Some(library_id.as_i64()) {
        return Ok(true);
    }
    let part_media_ids: Vec<i64> = collection_parts::Entity::find()
        .select_only()
        .column(collection_parts::Column::MediaItemId)
        .filter(collection_parts::Column::CollectionId.eq(col.id))
        .filter(collection_parts::Column::MediaItemId.is_not_null())
        .into_tuple::<Option<i64>>()
        .all(conn)
        .await?
        .into_iter()
        .flatten()
        .collect();
    if part_media_ids.is_empty() {
        return Ok(false);
    }
    for chunk in part_media_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
        let hit = version_targets::Entity::find()
            .select_only()
            .column(version_targets::Column::Id)
            .filter(version_targets::Column::LibraryId.eq(library_id.as_i64()))
            .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
            .limit(1)
            .into_tuple::<i64>()
            .one(conn)
            .await?;
        if hit.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn apply_collection_update_in_tx(
    tx: &DatabaseTransaction,
    id: CollectionId,
    required_library_scope: Option<LibraryId>,
    input: &UpdateCollectionInput,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<(), CoreError> {
    let Some(existing) = collections::Entity::find_by_id(id.as_i64())
        .one(tx)
        .await?
    else {
        return Err(CoreError::NotFound(format!(
            "Collection {} not found",
            id.as_i64()
        )));
    };
    if let Some(lib_id) = required_library_scope
        && !collection_visible_in_library_conn(tx, &existing, lib_id).await?
    {
        return Err(CoreError::NotFound(format!(
            "Collection {} not found",
            id.as_i64()
        )));
    }
    let eff_lib_id = match input.library_id {
        Some(lid_opt) => lid_opt.map(LibraryId::as_i64),
        None => existing.library_id,
    };
    let eff_rf_id = match input.root_folder_id {
        Some(rfid_opt) => rfid_opt.map(RootFolderId::as_i64),
        None => existing.root_folder_id,
    };
    let eff_qp_id = match input.quality_profile_id {
        Some(qpid_opt) => qpid_opt.map(QualityProfileId::as_i64),
        None => existing.quality_profile_id,
    };
    if let Some(lid) = eff_lib_id {
        let Some(lib) = libraries::Entity::find_by_id(lid).one(tx).await? else {
            return Err(CoreError::validation(
                format!("Referenced library {lid} does not exist"),
                Some("library_id"),
            ));
        };
        if lib.media_type != MediaType::Movie.as_str() {
            return Err(CoreError::validation(
                format!(
                    "Collection library must have media_type 'movie', got '{}'",
                    lib.media_type
                ),
                Some("library_id"),
            ));
        }
    }
    if let Some(rfid) = eff_rf_id {
        let Some(rf) = root_folders::Entity::find_by_id(rfid).one(tx).await? else {
            return Err(CoreError::validation(
                format!("Referenced root folder {rfid} does not exist"),
                Some("root_folder_id"),
            ));
        };
        match eff_lib_id {
            Some(lid) if rf.library_id != lid => {
                return Err(CoreError::validation(
                    "Collection root_folder_id does not belong to the configured library",
                    Some("root_folder_id"),
                ));
            }
            None => {
                return Err(CoreError::validation(
                    "Collection root_folder_id requires library_id to be set",
                    Some("root_folder_id"),
                ));
            }
            _ => {}
        }
    }
    if let Some(qpid) = eff_qp_id {
        let Some(qp) = quality_profiles::Entity::find_by_id(qpid).one(tx).await? else {
            return Err(CoreError::validation(
                format!("Referenced quality profile {qpid} does not exist"),
                Some("quality_profile_id"),
            ));
        };
        if !matches!(qp.media_type.as_str(), "movie" | "any") {
            return Err(CoreError::validation(
                format!(
                    "Collection quality profile must target 'movie' or 'any', got '{}'",
                    qp.media_type
                ),
                Some("quality_profile_id"),
            ));
        }
    }

    let mut active: collections::ActiveModel = existing.into();
    if let Some(m) = input.monitored {
        active.monitored = Set(m);
    }
    if let Some(lid) = input.library_id {
        active.library_id = Set(lid.map(LibraryId::as_i64));
    }
    if let Some(rfid) = input.root_folder_id {
        active.root_folder_id = Set(rfid.map(RootFolderId::as_i64));
    }
    if let Some(qpid) = input.quality_profile_id {
        active.quality_profile_id = Set(qpid.map(QualityProfileId::as_i64));
    }
    if let Some(avail) = input.minimum_availability {
        active.minimum_availability = Set(avail.as_str().to_string());
    }
    if let Some(s) = input.search_on_add {
        active.search_on_add = Set(s);
    }
    active.updated_at = Set(now);
    active.update(tx).await.map_err(|e| {
        if is_foreign_key_violation(&e) {
            CoreError::validation(
                "Referenced library, root folder, or quality profile does not exist",
                None::<&str>,
            )
        } else {
            CoreError::from(e)
        }
    })?;
    Ok(())
}

pub(super) async fn load_enriched_collection_parts_map(
    conn: &DatabaseConnection,
    cols: &[collections::Model],
) -> Result<HashMap<i64, Vec<CollectionPartView>>, CoreError> {
    if cols.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<i64> = cols.iter().map(|c| c.id).collect();
    let mut rows = Vec::new();
    for chunk in ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
        let mut batch = collection_parts::Entity::find()
            .filter(collection_parts::Column::CollectionId.is_in(chunk.to_vec()))
            .order_by_with_nulls(
                collection_parts::Column::ReleaseDate,
                sea_orm::Order::Asc,
                sea_orm::sea_query::NullOrdering::Last,
            )
            .order_by_asc(collection_parts::Column::TmdbMovieId)
            .all(conn)
            .await?;
        rows.append(&mut batch);
    }

    let media_item_ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| r.media_item_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut items_with_files: BTreeSet<i64> = BTreeSet::new();
    for chunk in media_item_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
        let owned: Vec<i64> = version_targets::Entity::find()
            .select_only()
            .column(version_targets::Column::MediaItemId)
            .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
            .filter(version_targets::Column::FileCount.gt(0))
            .into_tuple()
            .all(conn)
            .await?;
        items_with_files.extend(owned);
    }

    let tmdb_ids: Vec<i32> = rows
        .iter()
        .map(|r| r.tmdb_movie_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut excluded_tmdb_ids: BTreeSet<i32> = BTreeSet::new();
    for chunk in tmdb_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
        let ex: Vec<i32> = import_exclusions::Entity::find()
            .select_only()
            .column(import_exclusions::Column::TmdbId)
            .filter(import_exclusions::Column::MediaType.eq(MediaType::Movie.as_str()))
            .filter(import_exclusions::Column::TmdbId.is_in(chunk.to_vec()))
            .into_tuple()
            .all(conn)
            .await?;
        excluded_tmdb_ids.extend(ex);
    }

    let mut map: HashMap<i64, Vec<CollectionPartView>> = HashMap::new();
    for r in rows {
        let has_file = r
            .media_item_id
            .is_some_and(|mid| items_with_files.contains(&mid));
        let excluded = excluded_tmdb_ids.contains(&r.tmdb_movie_id);
        map.entry(r.collection_id)
            .or_default()
            .push(CollectionPartView {
                tmdb_movie_id: r.tmdb_movie_id,
                title: r.title,
                year: r.year,
                poster_url: r.poster_url,
                release_date: r.release_date,
                media_item_id: r.media_item_id.map(MediaItemId::new),
                has_file,
                excluded,
            });
    }
    Ok(map)
}

pub(super) fn build_collection_summary(
    row: collections::Model,
    parts: Vec<CollectionPartView>,
    revs: Option<&crate::artwork::MediaArtworkRevs>,
) -> CollectionSummary {
    let part_count = parts.len();
    let available_count = parts.iter().filter(|p| p.media_item_id.is_some()).count();
    let owned_count = parts.iter().filter(|p| p.has_file).count();
    let missing_count = parts
        .iter()
        .filter(|p| p.media_item_id.is_none() && !p.excluded)
        .count();
    let artwork_updated_at = revs.and_then(|r| r.poster_updated_at.max(r.backdrop_updated_at));
    CollectionSummary {
        id: CollectionId::new(row.id),
        tmdb_id: row.tmdb_id,
        title: row.title,
        overview: row.overview,
        poster_url: row.poster_url,
        backdrop_url: row.backdrop_url,
        poster_rev: revs.and_then(|r| r.poster_rev.clone()),
        backdrop_rev: revs.and_then(|r| r.backdrop_rev.clone()),
        artwork_updated_at,
        monitored: row.monitored,
        library_id: row.library_id.map(LibraryId::new),
        root_folder_id: row.root_folder_id.map(RootFolderId::new),
        quality_profile_id: row.quality_profile_id.map(QualityProfileId::new),
        minimum_availability: row
            .minimum_availability
            .parse::<MinimumAvailability>()
            .unwrap_or(MinimumAvailability::Released),
        search_on_add: row.search_on_add,
        part_count,
        available_count,
        owned_count,
        missing_count,
        parts,
        last_synced_at: row.last_synced_at.map(|ts| ts.with_timezone(&Utc)),
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    }
}


//! TMDB movie collection CRUD, part reconciliation, and collection-item linking.
//!
//! Owns `upsert_collection`, collection queries/updates, and `collection_parts` reconciliation on
//! `CatalogService`. Does *not* own background collection auto-add sweeps (`catalog::jobs`) or
//! movie metadata refreshes (`catalog::refresh::movie`).
//! Invariants: validates image URLs before TXs and updates `media_items.collection_id` in bounded batches.

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use marquee_db::entities::{
    collection_parts, collections, import_exclusions, libraries, media_external_ids, media_items,
    movie_details, quality_profiles, root_folders, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    CollectionId, ExternalIdProvider, LibraryId, MediaItemId, MediaType, MinimumAvailability,
    QualityProfileId, RootFolderId,
};
use marquee_integrations::metadata::TmdbClient;
use sea_orm::sea_query::{Expr, ExprTrait, OnConflict, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};

use super::{CATALOG_BATCH_CHUNK_SIZE, CatalogService};
use super::media_items::validate_opt_image_url;
use super::types::{
    CollectionDetail, CollectionPartView, CollectionSummary, UpdateCollectionInput,
    UpsertCollectionInput, UpsertCollectionPartInput,
};
use super::validation::{
    MAX_DATE_CHARS, MAX_TITLE_CHARS, clean_opt_len, clean_opt_text, validate_collection_title,
};
use crate::error::{CoreError, is_foreign_key_violation};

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

        let cid = self
            .db
            .write_tx(|tx| {
                let tmdb_id = input.tmdb_id;
                let overview_in = input.overview.clone();
                let parts_in = validated_parts.clone();
                let title = title.clone();
                let poster_url = poster_url.clone();
                let backdrop_url = backdrop_url.clone();
                Box::pin(async move {
                    let overview = clean_opt_text(overview_in);

                    let existing = collections::Entity::find()
                        .filter(collections::Column::TmdbId.eq(tmdb_id))
                        .one(tx)
                        .await?;
                    let cid = if let Some(col) = existing {
                        let mut active: collections::ActiveModel = col.into();
                        active.title = Set(title);
                        active.overview = Set(overview);
                        active.poster_url = Set(poster_url);
                        active.backdrop_url = Set(backdrop_url);
                        active.last_synced_at = Set(Some(now));
                        active.updated_at = Set(now);
                        active.update(tx).await?.id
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
                        .id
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
                    for chunk in part_models.chunks(CATALOG_BATCH_CHUNK_SIZE) {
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

                    Ok::<_, CoreError>(CollectionId::new(cid))
                })
            })
            .await?;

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
    pub(super) async fn list_all_collection_tmdb_ids(&self) -> Result<Vec<i32>, CoreError> {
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

        let mut parts_by_col = load_enriched_collection_parts_map(conn, &rows).await?;
        let items = rows
            .into_iter()
            .map(|c| {
                let parts = parts_by_col.remove(&c.id).unwrap_or_default();
                build_collection_summary(c, parts)
            })
            .collect();
        Ok(Paginated::new(items, norm, total))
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
        let mut parts_by_col =
            load_enriched_collection_parts_map(conn, std::slice::from_ref(&row)).await?;
        let parts = parts_by_col.remove(&row.id).unwrap_or_default();
        let summary = build_collection_summary(row, parts.clone());
        Ok(CollectionDetail { summary, parts })
    }

    pub async fn update_collection(
        &self,
        id: CollectionId,
        input: UpdateCollectionInput,
    ) -> Result<CollectionDetail, CoreError> {
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx(|tx| {
                let input = input.clone();
                Box::pin(async move {
                    let Some(existing) = collections::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Collection {} not found",
                            id.as_i64()
                        )));
                    };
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
                        let Some(rf) = root_folders::Entity::find_by_id(rfid).one(tx).await?
                        else {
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
                    if let Some(qpid) = eff_qp_id
                        && quality_profiles::Entity::find_by_id(qpid)
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::validation(
                            format!("Referenced quality profile {qpid} does not exist"),
                            Some("quality_profile_id"),
                        ));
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
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.get_collection(id).await
    }
}

async fn load_enriched_collection_parts_map(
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
            .order_by_asc(collection_parts::Column::ReleaseDate)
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

fn build_collection_summary(
    row: collections::Model,
    parts: Vec<CollectionPartView>,
) -> CollectionSummary {
    let part_count = parts.len();
    let available_count = parts.iter().filter(|p| p.media_item_id.is_some()).count();
    let owned_count = parts.iter().filter(|p| p.has_file).count();
    let missing_count = parts
        .iter()
        .filter(|p| p.media_item_id.is_none() && !p.excluded)
        .count();
    CollectionSummary {
        id: CollectionId::new(row.id),
        tmdb_id: row.tmdb_id,
        title: row.title,
        overview: row.overview,
        poster_url: row.poster_url,
        backdrop_url: row.backdrop_url,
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

#[cfg(test)]
mod tests {

    use super::*;
    use crate::catalog::UpsertMovieInput;
    use crate::events::EventBus;

    #[tokio::test]
    async fn collection_checked_at_stops_repolling_standalone_movies() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let catalog = CatalogService::new(db, EventBus::new());

        let m1 = catalog
            .upsert_movie(UpsertMovieInput {
                title: "Standalone Movie A".to_string(),
                year: Some(2022),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(110),
                content_rating: None,
                original_language: Some("en".to_string()),
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "5001".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();
        let m2 = catalog
            .upsert_movie(UpsertMovieInput {
                title: "Standalone Movie B".to_string(),
                year: Some(2023),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(105),
                content_rating: None,
                original_language: Some("en".to_string()),
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "5002".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        let before = catalog.list_unlinked_movie_tmdb_ids().await.unwrap();
        assert_eq!(before, vec![5001, 5002]);

        // Stamp m1 as checked (even though collection_id remains NULL)
        catalog
            .mark_movies_collection_checked(&[m1.id])
            .await
            .unwrap();

        let after = catalog.list_unlinked_movie_tmdb_ids().await.unwrap();
        assert_eq!(after, vec![5002]);

        // Stamp m2 as checked -> zero unchecked movies left
        catalog
            .mark_movies_collection_checked(&[m2.id])
            .await
            .unwrap();
        assert!(catalog.list_unlinked_movie_tmdb_ids().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn upsert_collection_rejects_unsafe_image_urls() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let catalog = CatalogService::new(db, EventBus::new());

        let err_poster = catalog
            .upsert_collection(UpsertCollectionInput {
                tmdb_id: 9001,
                title: "Unsafe Poster Collection".to_string(),
                overview: None,
                poster_url: Some("javascript:alert(1)".to_string()),
                backdrop_url: None,
                parts: Vec::new(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err_poster, CoreError::Validation { .. }));

        let err_part = catalog
            .upsert_collection(UpsertCollectionInput {
                tmdb_id: 9002,
                title: "Unsafe Part Collection".to_string(),
                overview: None,
                poster_url: Some("https://image.tmdb.org/t/p/w500/col.jpg".to_string()),
                backdrop_url: None,
                parts: vec![UpsertCollectionPartInput {
                    tmdb_movie_id: 123,
                    title: "Part 1".to_string(),
                    year: Some(2024),
                    poster_url: Some("data:image/png;base64,AAAA".to_string()),
                    release_date: None,
                }],
            })
            .await
            .unwrap_err();
        assert!(matches!(err_part, CoreError::Validation { .. }));
    }
}

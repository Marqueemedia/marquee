//! Read-only queries for unmatched catalog items (missing TMDB ID) and unlinked series files.
//!
//! Owns `CatalogService::list_unmatched` and `count_unmatched` over `ReadDb`. Does *not* own
//! TMDB rematching (`catalog::refresh`) or file-episode assignment (`catalog::episodes`).
//! Invariants: read-only (`ReadDb`), shares identical SQL predicates between list and count, and hydrates in bounded chunks.

use std::collections::{BTreeSet, HashMap};

use marquee_db::entities::{
    libraries, media_external_ids, media_file_episodes, media_files, media_items, version_targets,
};
use marquee_domain::{
    ExternalIdProvider, LibraryId, MediaFileId, MediaItemId, MediaType, VersionTargetId,
};
use sea_orm::sea_query::{Alias, Cond, Expr, ExprTrait, Query, SelectStatement};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder};

use super::{CATALOG_BATCH_CHUNK_SIZE, CatalogService};
use super::types::{UnmatchedCountView, UnmatchedFileView, UnmatchedItemView, UnmatchedSummaryView};
use crate::error::CoreError;

fn matched_external_id_exists_subquery() -> SelectStatement {
    let mut sub = Query::select();
    sub.expr(Expr::val(1))
        .from(media_external_ids::Entity)
        .and_where(
            Expr::col((
                media_external_ids::Entity,
                media_external_ids::Column::MediaItemId,
            ))
            .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
        )
        .cond_where(
            Cond::any()
                .add(
                    Cond::all()
                        .add(
                            Expr::col((media_items::Entity, media_items::Column::MediaType))
                                .eq(MediaType::Movie.as_str()),
                        )
                        .add(
                            Expr::col((
                                media_external_ids::Entity,
                                media_external_ids::Column::Provider,
                            ))
                            .eq(ExternalIdProvider::TmdbMovie.as_str()),
                        ),
                )
                .add(
                    Cond::all()
                        .add(
                            Expr::col((media_items::Entity, media_items::Column::MediaType))
                                .ne(MediaType::Movie.as_str()),
                        )
                        .add(
                            Expr::col((
                                media_external_ids::Entity,
                                media_external_ids::Column::Provider,
                            ))
                            .is_in([
                                ExternalIdProvider::TmdbTv.as_str(),
                                ExternalIdProvider::Tvdb.as_str(),
                            ]),
                        ),
                ),
        )
        .and_where(
            Expr::col((
                media_external_ids::Entity,
                media_external_ids::Column::ExternalId,
            ))
            .ne(""),
        )
        .and_where(
            Expr::col((
                media_external_ids::Entity,
                media_external_ids::Column::ExternalId,
            ))
            .ne("0"),
        );
    sub
}

fn episode_link_exists_subquery() -> SelectStatement {
    let mut sub = Query::select();
    sub.expr(Expr::val(1))
        .from(media_file_episodes::Entity)
        .and_where(
            Expr::col((
                media_file_episodes::Entity,
                media_file_episodes::Column::MediaFileId,
            ))
            .equals((media_files::Entity, media_files::Column::Id)),
        );
    sub
}

fn base_unmatched_items_query(library_id: Option<LibraryId>) -> SelectStatement {
    let mut stmt = Query::select();
    stmt.from(version_targets::Entity)
        .inner_join(
            media_items::Entity,
            Expr::col((media_items::Entity, media_items::Column::Id))
                .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
        )
        .and_where(Expr::exists(matched_external_id_exists_subquery()).not());
    if let Some(lid) = library_id {
        stmt.and_where(
            Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                .eq(lid.as_i64()),
        );
    }
    stmt
}

fn base_unmatched_files_query(library_id: Option<LibraryId>) -> SelectStatement {
    let mut stmt = Query::select();
    stmt.from(media_files::Entity)
        .inner_join(
            version_targets::Entity,
            Expr::col((version_targets::Entity, version_targets::Column::Id))
                .equals((media_files::Entity, media_files::Column::VersionTargetId)),
        )
        .inner_join(
            media_items::Entity,
            Expr::col((media_items::Entity, media_items::Column::Id))
                .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
        )
        .and_where(
            Expr::col((media_items::Entity, media_items::Column::MediaType))
                .ne(MediaType::Movie.as_str()),
        )
        .and_where(Expr::exists(episode_link_exists_subquery()).not());
    if let Some(lid) = library_id {
        stmt.and_where(
            Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                .eq(lid.as_i64()),
        );
    }
    stmt
}

impl CatalogService {
    pub async fn list_unmatched(
        &self,
        library_id: Option<LibraryId>,
    ) -> Result<UnmatchedSummaryView, CoreError> {
        let conn = self.db.read().conn();
        let backend = conn.get_database_backend();

        // 1. Identify only unmatched media_item IDs in SQL (same predicate as count_unmatched).
        let mut item_ids_stmt = base_unmatched_items_query(library_id);
        item_ids_stmt
            .distinct()
            .column((version_targets::Entity, version_targets::Column::MediaItemId));
        let unmatched_item_ids: Vec<i64> = conn
            .query_all_raw(backend.build(&item_ids_stmt))
            .await?
            .into_iter()
            .filter_map(|row| row.try_get_by_index::<i64>(0).ok())
            .collect();

        // 2. Identify only unlinked non-movie media_file IDs in SQL (same predicate as count_unmatched).
        let mut file_ids_stmt = base_unmatched_files_query(library_id);
        file_ids_stmt.column((media_files::Entity, media_files::Column::Id));
        let unmatched_file_ids: Vec<i64> = conn
            .query_all_raw(backend.build(&file_ids_stmt))
            .await?
            .into_iter()
            .filter_map(|row| row.try_get_by_index::<i64>(0).ok())
            .collect();

        if unmatched_item_ids.is_empty() && unmatched_file_ids.is_empty() {
            return Ok(UnmatchedSummaryView {
                unmatched_items: Vec::new(),
                unmatched_files: Vec::new(),
                total_count: 0,
            });
        }

        let all_libs = libraries::Entity::find().all(conn).await?;
        let lib_names: HashMap<i64, String> =
            all_libs.into_iter().map(|l| (l.id, l.name)).collect();

        // Hydrate unmatched titles (chunked).
        let mut unmatched_items = Vec::with_capacity(unmatched_item_ids.len());
        if !unmatched_item_ids.is_empty() {
            let mut items_by_id: HashMap<i64, media_items::Model> = HashMap::new();
            let mut item_targets: Vec<version_targets::Model> = Vec::new();
            for chunk in unmatched_item_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                for m in media_items::Entity::find()
                    .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?
                {
                    items_by_id.insert(m.id, m);
                }
                let mut tq = version_targets::Entity::find()
                    .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
                    .order_by_asc(version_targets::Column::Id);
                if let Some(lid) = library_id {
                    tq = tq.filter(version_targets::Column::LibraryId.eq(lid.as_i64()));
                }
                item_targets.extend(tq.all(conn).await?);
            }
            item_targets.sort_by_key(|t| t.id);

            let target_ids: Vec<i64> = item_targets.iter().map(|t| t.id).collect();
            let mut files_by_target: HashMap<i64, Vec<media_files::Model>> = HashMap::new();
            for chunk in target_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                let batch = media_files::Entity::find()
                    .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                    .order_by_asc(media_files::Column::Id)
                    .all(conn)
                    .await?;
                for f in batch {
                    files_by_target
                        .entry(f.version_target_id)
                        .or_default()
                        .push(f);
                }
            }

            let mut targets_by_item: HashMap<i64, Vec<&version_targets::Model>> = HashMap::new();
            for t in &item_targets {
                targets_by_item.entry(t.media_item_id).or_default().push(t);
            }

            for iid in &unmatched_item_ids {
                let Some(item) = items_by_id.get(iid) else {
                    continue;
                };
                let Ok(media_type) = item.media_type.parse::<MediaType>() else {
                    continue;
                };
                let ts = targets_by_item.get(iid);
                let first_target = ts.and_then(|v| v.first().copied());
                let mut file_count = 0i64;
                let mut total_size = 0i64;
                let mut sample_file = None;
                if let Some(ts) = ts {
                    for t in ts {
                        if let Some(tfiles) = files_by_target.get(&t.id) {
                            file_count += tfiles.len() as i64;
                            for f in tfiles {
                                total_size += f.size_bytes;
                                if sample_file.is_none() {
                                    sample_file = Some(f.relative_path.clone());
                                }
                            }
                        }
                    }
                }
                unmatched_items.push(UnmatchedItemView {
                    id: MediaItemId::new(*iid),
                    title: item.title.clone(),
                    year: item.year,
                    media_type,
                    library_id: first_target.map(|t| LibraryId::new(t.library_id)),
                    library_name: first_target
                        .and_then(|t| lib_names.get(&t.library_id).cloned()),
                    folder_path: first_target.map(|t| t.folder_path.clone()),
                    sample_file,
                    file_count,
                    total_size_bytes: total_size,
                });
            }
            unmatched_items.sort_by_cached_key(|a| (a.title.to_lowercase(), a.id.as_i64()));
        }

        // Hydrate unlinked non-movie files (chunked).
        let mut unmatched_files = Vec::with_capacity(unmatched_file_ids.len());
        if !unmatched_file_ids.is_empty() {
            let mut files = Vec::with_capacity(unmatched_file_ids.len());
            for chunk in unmatched_file_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                files.extend(
                    media_files::Entity::find()
                        .filter(media_files::Column::Id.is_in(chunk.to_vec()))
                        .all(conn)
                        .await?,
                );
            }

            let file_target_ids: Vec<i64> = files
                .iter()
                .map(|f| f.version_target_id)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let mut target_map: HashMap<i64, version_targets::Model> = HashMap::new();
            for chunk in file_target_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                for t in version_targets::Entity::find()
                    .filter(version_targets::Column::Id.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?
                {
                    target_map.insert(t.id, t);
                }
            }

            let file_item_ids: Vec<i64> = target_map
                .values()
                .map(|t| t.media_item_id)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let mut file_item_map: HashMap<i64, media_items::Model> = HashMap::new();
            let mut tmdb_by_item: HashMap<i64, i32> = HashMap::new();
            for chunk in file_item_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                for m in media_items::Entity::find()
                    .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?
                {
                    file_item_map.insert(m.id, m);
                }
                for ext in media_external_ids::Entity::find()
                    .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                    .filter(
                        media_external_ids::Column::Provider.is_in([
                            ExternalIdProvider::TmdbMovie.as_str(),
                            ExternalIdProvider::TmdbTv.as_str(),
                        ]),
                    )
                    .all(conn)
                    .await?
                {
                    if let Ok(num) = ext.external_id.parse::<i32>()
                        && num > 0
                    {
                        tmdb_by_item.insert(ext.media_item_id, num);
                    }
                }
            }

            for f in files {
                let Some(t) = target_map.get(&f.version_target_id) else {
                    continue;
                };
                let Some(item) = file_item_map.get(&t.media_item_id) else {
                    continue;
                };
                let Ok(media_type) = item.media_type.parse::<MediaType>() else {
                    continue;
                };
                if media_type == MediaType::Movie {
                    continue;
                }
                unmatched_files.push(UnmatchedFileView {
                    file_id: MediaFileId::new(f.id),
                    media_item_id: MediaItemId::new(item.id),
                    media_title: item.title.clone(),
                    media_year: item.year,
                    media_type,
                    tmdb_id: tmdb_by_item.get(&item.id).copied(),
                    library_id: LibraryId::new(t.library_id),
                    library_name: lib_names
                        .get(&t.library_id)
                        .cloned()
                        .unwrap_or_else(|| format!("Library #{}", t.library_id)),
                    version_target_id: VersionTargetId::new(t.id),
                    version_label: t.label.clone(),
                    relative_path: f.relative_path,
                    size_bytes: f.size_bytes,
                    resolution: f.resolution,
                    video_codec: f.video_codec,
                    audio_codec: f.audio_codec,
                });
            }
            unmatched_files.sort_by(|a, b| {
                a.media_title
                    .to_lowercase()
                    .cmp(&b.media_title.to_lowercase())
                    .then_with(|| a.relative_path.cmp(&b.relative_path))
                    .then_with(|| a.file_id.as_i64().cmp(&b.file_id.as_i64()))
            });
        }

        let total_count = unmatched_items.len() + unmatched_files.len();
        Ok(UnmatchedSummaryView {
            unmatched_items,
            unmatched_files,
            total_count,
        })
    }

    pub async fn count_unmatched(
        &self,
        library_id: Option<LibraryId>,
    ) -> Result<UnmatchedCountView, CoreError> {
        let conn = self.db.read().conn();
        let backend = conn.get_database_backend();

        let mut items_stmt = base_unmatched_items_query(library_id);
        items_stmt.expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::MediaItemId))
                .count_distinct()
                .cast_as(Alias::new("BIGINT")),
            Alias::new("cnt"),
        );

        let unmatched_items_count = usize::try_from(
            conn.query_one_raw(backend.build(&items_stmt))
                .await?
                .and_then(|row| row.try_get_by_index::<i64>(0).ok())
                .unwrap_or(0),
        )
        .unwrap_or(0);

        let mut files_stmt = base_unmatched_files_query(library_id);
        files_stmt.expr_as(
            Expr::col((media_files::Entity, media_files::Column::Id))
                .count()
                .cast_as(Alias::new("BIGINT")),
            Alias::new("cnt"),
        );

        let unmatched_files_count = usize::try_from(
            conn.query_one_raw(backend.build(&files_stmt))
                .await?
                .and_then(|row| row.try_get_by_index::<i64>(0).ok())
                .unwrap_or(0),
        )
        .unwrap_or(0);

        Ok(UnmatchedCountView {
            unmatched_items_count,
            unmatched_files_count,
            total_count: unmatched_items_count + unmatched_files_count,
        })
    }
}

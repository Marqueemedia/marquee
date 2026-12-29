//! Root folder add/delete operations owned by [`LibraryService`].
//!
//! Owns `add_root_folder` and `delete_root_folder`, enforcing normalization, overlap rejection,
//! recycle-bin disjointness, and default root-folder promotion. Does *not* own library CRUD
//! (`crud`) or routing rule reference validation (`crate::routing::rules`).
//! Invariants: acquires `root_folders:global` advisory lock on add and `.lock_exclusive_pg(tx)`
//! on delete so concurrent routing rule creation cannot race with `ON DELETE CASCADE`.

use std::path::Path;

use chrono::Utc;
use marquee_db::{
    PgLockExt, acquire_tx_advisory_locks,
    entities::{libraries, library_routing_rules, root_folders},
};
use marquee_domain::{LibraryId, RootFolderId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use super::validation::{
    check_root_folder_lexical_overlap_sync, ensure_no_root_folder_overlap_async,
    load_configured_recycle_bin_path, validate_root_folder_path_async,
};
use super::{LibraryService, MAX_ROOT_FOLDERS_PER_LIBRARY, ROOT_FOLDERS_GLOBAL_LOCK, RootFolderView};
use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};

impl LibraryService {
    pub async fn add_root_folder(
        &self,
        library_id: LibraryId,
        path: &str,
        is_default: bool,
    ) -> Result<RootFolderView, CoreError> {
        let clean = validate_root_folder_path_async(path, self.data_dir.as_deref(), "path").await?;
        // Perform lexical + canonical symlink overlap checks outside write_tx.
        let pre_existing_roots: Vec<String> = root_folders::Entity::find()
            .select_only()
            .column(root_folders::Column::Path)
            .into_tuple::<String>()
            .all(self.db.read().conn())
            .await?;
        ensure_no_root_folder_overlap_async(&clean, &pre_existing_roots, "path").await?;
        if let Some(ref bin) = load_configured_recycle_bin_path(self.config_store.as_ref()).await? {
            crate::media_fs::ensure_recycle_bin_disjoint_from_root_async(
                Path::new(bin),
                Path::new(&clean),
                "path",
            )
            .await?;
        }

        let now = Utc::now().fixed_offset();
        let inserted = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                Box::pin(async move {
                    acquire_tx_advisory_locks(tx, &[ROOT_FOLDERS_GLOBAL_LOCK]).await?;

                    if libraries::Entity::find_by_id(library_id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Library {} not found",
                            library_id.as_i64()
                        )));
                    }

                    let existing_count = root_folders::Entity::find()
                        .filter(root_folders::Column::LibraryId.eq(library_id.as_i64()))
                        .count(tx)
                        .await?;
                    if existing_count >= MAX_ROOT_FOLDERS_PER_LIBRARY as u64 {
                        return Err(CoreError::validation(
                            format!(
                                "Cannot configure more than {MAX_ROOT_FOLDERS_PER_LIBRARY} root folders per library"
                            ),
                            Some("path"),
                        ));
                    }

                    let all_existing: Vec<String> = root_folders::Entity::find()
                        .select_only()
                        .column(root_folders::Column::Path)
                        .into_tuple::<String>()
                        .all(tx)
                        .await?;
                    check_root_folder_lexical_overlap_sync(&clean, &all_existing, "path")?;

                    let effective_is_default = is_default || existing_count == 0;
                    if effective_is_default {
                        root_folders::Entity::update_many()
                            .col_expr(
                                root_folders::Column::IsDefault,
                                sea_orm::sea_query::Expr::value(false),
                            )
                            .filter(root_folders::Column::LibraryId.eq(library_id.as_i64()))
                            .filter(root_folders::Column::IsDefault.eq(true))
                            .exec(tx)
                            .await?;
                    }

                    root_folders::ActiveModel {
                        library_id: Set(library_id.as_i64()),
                        path: Set(clean.clone()),
                        is_default: Set(effective_is_default),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!("Root folder '{clean}' already exists"))
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        Ok(RootFolderView {
            id: RootFolderId::new(inserted.id),
            library_id: LibraryId::new(inserted.library_id),
            path: inserted.path,
            is_default: inserted.is_default,
            created_at: inserted.created_at.with_timezone(&Utc),
        })
    }

    pub async fn delete_root_folder(&self, root_folder_id: RootFolderId) -> Result<(), CoreError> {
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let Some(rf_peek) = root_folders::Entity::find_by_id(root_folder_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Root folder {} not found",
                            root_folder_id.as_i64()
                        )));
                    };

                    // Canonical PG lock order: lock parent `libraries` FOR SHARE, then all
                    // `root_folders` in that library ORDER BY id ASC FOR UPDATE.
                    let _ = libraries::Entity::find_by_id(rf_peek.library_id)
                        .lock_shared_pg(tx)
                        .one(tx)
                        .await?;
                    let locked_rfs = root_folders::Entity::find()
                        .filter(root_folders::Column::LibraryId.eq(rf_peek.library_id))
                        .order_by_asc(root_folders::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;
                    let Some(rf) = locked_rfs
                        .into_iter()
                        .find(|r| r.id == root_folder_id.as_i64())
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Root folder {} not found",
                            root_folder_id.as_i64()
                        )));
                    };

                    let rule_count = library_routing_rules::Entity::find()
                        .filter(
                            library_routing_rules::Column::TargetRootFolderId
                                .eq(root_folder_id.as_i64()),
                        )
                        .count(tx)
                        .await?;
                    if rule_count > 0 {
                        return Err(CoreError::Conflict(format!(
                            "Cannot delete root folder that is still referenced by {rule_count} routing rule(s)"
                        )));
                    }

                    let res = root_folders::Entity::delete_by_id(root_folder_id.as_i64())
                        .exec(tx)
                        .await
                        .map_err(|e| {
                            if is_foreign_key_violation(&e) {
                                CoreError::Conflict(
                                    "Cannot delete root folder that is still referenced by media targets"
                                        .to_string(),
                                )
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Root folder {} not found",
                            root_folder_id.as_i64()
                        )));
                    }

                    if rf.is_default
                        && let Some(next_rf) = root_folders::Entity::find()
                            .filter(root_folders::Column::LibraryId.eq(rf.library_id))
                            .order_by_asc(root_folders::Column::Id)
                            .one(tx)
                            .await?
                    {
                        let mut active: root_folders::ActiveModel = next_rf.into();
                        active.is_default = Set(true);
                        active.update(tx).await?;
                    }
                    Ok(())
                })
            })
            .await
    }
}

//! Remote path mapping CRUD and rule loading on `AcquisitionService`.
//!
//! Owns `remote_path_mappings` normalization, persistence, unique-conflict mapping, and
//! `load_remote_path_rules` for CDH path translation. Does *not* own download-client CRUD
//! (`clients::mod`) or prefix-matching logic (`marquee_integrations::downloads`).
//! Invariants: lowercases non-wildcard hosts, trims trailing `/` (preserving `/`), and validates
//! local directories off the async runtime via `spawn_blocking`.

use chrono::Utc;
use marquee_db::entities::remote_path_mappings;
use marquee_domain::RemotePathMappingId;
use marquee_integrations::downloads::RemotePathMappingRule;
use sea_orm::{ActiveModelTrait, EntityTrait, QueryOrder, Set};

use crate::error::{CoreError, is_unique_violation};

use super::super::AcquisitionService;
use super::super::types::{RemotePathMappingView, SaveRemotePathMappingInput};
use super::super::validation::{
    model_to_mapping_view, validate_required_local_path_async, validate_required_name,
    validate_required_remote_path,
};

fn normalize_mapping_host(raw: &str) -> Result<String, CoreError> {
    let host = validate_required_name(raw, 255, "host")?;
    if host == "*" {
        Ok(host)
    } else {
        Ok(host.to_ascii_lowercase())
    }
}

fn normalize_mapping_remote_path(raw: &str) -> Result<String, CoreError> {
    let path = validate_required_remote_path(raw, "remote_path")?;
    if path == "/" {
        Ok(path)
    } else {
        Ok(path.trim_end_matches('/').to_string())
    }
}

impl AcquisitionService {
    pub async fn list_remote_path_mappings(&self) -> Result<Vec<RemotePathMappingView>, CoreError> {
        let rows = remote_path_mappings::Entity::find()
            .order_by_asc(remote_path_mappings::Column::Host)
            .order_by_asc(remote_path_mappings::Column::Id)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(model_to_mapping_view).collect())
    }

    pub async fn create_remote_path_mapping(
        &self,
        input: SaveRemotePathMappingInput,
    ) -> Result<RemotePathMappingView, CoreError> {
        let host = normalize_mapping_host(&input.host)?;
        let remote_path = normalize_mapping_remote_path(&input.remote_path)?;
        let local_path = validate_required_local_path_async(
            &input.local_path,
            "local_path",
            self.data_dir.as_deref(),
        )
        .await?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let host = host.clone();
                let remote_path = remote_path.clone();
                let local_path = local_path.clone();
                Box::pin(async move {
                    remote_path_mappings::ActiveModel {
                        host: Set(host),
                        remote_path: Set(remote_path),
                        local_path: Set(local_path),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A remote path mapping for that host and remote_path already exists"
                                    .into(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        Ok(model_to_mapping_view(saved))
    }

    pub async fn update_remote_path_mapping(
        &self,
        id: RemotePathMappingId,
        input: SaveRemotePathMappingInput,
    ) -> Result<RemotePathMappingView, CoreError> {
        let host = normalize_mapping_host(&input.host)?;
        let remote_path = normalize_mapping_remote_path(&input.remote_path)?;
        let local_path = validate_required_local_path_async(
            &input.local_path,
            "local_path",
            self.data_dir.as_deref(),
        )
        .await?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let host = host.clone();
                let remote_path = remote_path.clone();
                let local_path = local_path.clone();
                Box::pin(async move {
                    let Some(row) = remote_path_mappings::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Remote path mapping {} not found",
                            id.as_i64()
                        )));
                    };
                    let mut active: remote_path_mappings::ActiveModel = row.into();
                    active.host = Set(host);
                    active.remote_path = Set(remote_path);
                    active.local_path = Set(local_path);
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A remote path mapping for that host and remote_path already exists"
                                    .into(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        Ok(model_to_mapping_view(saved))
    }

    pub async fn delete_remote_path_mapping(
        &self,
        id: RemotePathMappingId,
    ) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = remote_path_mappings::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Remote path mapping {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    pub(crate) async fn load_remote_path_rules(
        &self,
    ) -> Result<Vec<RemotePathMappingRule>, CoreError> {
        let rows = remote_path_mappings::Entity::find()
            .order_by_asc(remote_path_mappings::Column::Id)
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| RemotePathMappingRule {
                host: r.host,
                remote_path: r.remote_path,
                local_path: r.local_path,
            })
            .collect())
    }
}

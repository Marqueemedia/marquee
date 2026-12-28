//! Global tag registry (`TagService`), name normalization, and cross-resource usage accounting.
//!
//! Owns tag CRUD (`tags`), usage aggregation across libraries, targets, indexers, clients,
//! profiles, routing rules, and import lists, and `TagSummary::has_admin_usages`. Does *not* own
//! per-resource tag assignment (owned by each resource's service).
//! Invariants: `rename_for_actor` and `delete_for_actor` enforce `system.settings` inside
//! `write_tx` (zero TOCTOU), guard sole-tag enabled release profiles, and disable emptied rules.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
    sea_query::{Expr, Func},
};
use serde::Serialize;

use marquee_db::{
    DbPools, PgLockExt, acquire_tx_advisory_locks,
    entities::{
        delay_profile_tags, download_client_tags, import_list_tags, indexer_tags,
        library_default_tags, library_routing_rule_tags, media_server_tags,
        notification_channel_tags, release_profile_tags, release_profiles, tags,
        version_target_tags,
    },
};
use marquee_domain::TagId;

use crate::error::{CoreError, is_unique_violation};
use crate::quality::QualityService;

const TAG_IN_CHUNK_SIZE: usize = 500;

#[derive(Debug, Clone, Serialize)]
pub struct TagSummary {
    pub id: TagId,
    pub name: String,
    pub libraries: u64,
    pub version_targets: u64,
    pub indexers: u64,
    pub download_clients: u64,
    pub delay_profiles: u64,
    pub release_profiles: u64,
    pub routing_rules: u64,
    pub import_lists: u64,
    pub notification_channels: u64,
    pub media_servers: u64,
    pub total_usages: u64,
    pub created_at: DateTime<Utc>,
}

impl TagSummary {
    /// Returns `true` if this tag is attached to any admin-managed configuration resource
    /// (requiring `system.settings` to rename or delete, F-13).
    pub fn has_admin_usages(&self) -> bool {
        self.indexers > 0
            || self.download_clients > 0
            || self.delay_profiles > 0
            || self.release_profiles > 0
            || self.routing_rules > 0
            || self.import_lists > 0
            || self.notification_channels > 0
            || self.media_servers > 0
    }
}

pub fn normalize_tag_name(raw: &str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Tag name must be 1..64 characters using only a-z, 0-9, spaces, '-', '_', or '.'",
            Some("name"),
        ));
    }
    let trimmed = raw.trim();
    let clean: String = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if clean.is_empty()
        || clean.len() > 64
        || !clean.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, ' ' | '-' | '_' | '.')
        })
    {
        return Err(CoreError::validation(
            "Tag name must be 1..64 characters using only a-z, 0-9, spaces, '-', '_', or '.'",
            Some("name"),
        ));
    }
    Ok(clean)
}

#[derive(Clone)]
pub struct TagService {
    db: DbPools,
    quality: Option<QualityService>,
}

impl TagService {
    pub fn new(db: DbPools) -> Self {
        Self { db, quality: None }
    }

    pub fn with_quality(mut self, quality: QualityService) -> Self {
        self.quality = Some(quality);
        self
    }

    /// Lightweight single-table tag list (`(id, name)`) skipping the 11 usage `GROUP BY` queries.
    pub async fn list_basic(&self) -> Result<Vec<(TagId, String)>, CoreError> {
        let rows: Vec<(i64, String)> = tags::Entity::find()
            .select_only()
            .column(tags::Column::Id)
            .column(tags::Column::Name)
            .order_by_asc(tags::Column::Name)
            .into_tuple()
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|(id, name)| (TagId::new(id), name))
            .collect())
    }

    /// Lightweight single-table tag lookup by ID.
    pub async fn get_basic(&self, id: TagId) -> Result<Option<(TagId, String)>, CoreError> {
        let row: Option<(i64, String)> = tags::Entity::find_by_id(id.as_i64())
            .select_only()
            .column(tags::Column::Id)
            .column(tags::Column::Name)
            .into_tuple()
            .one(self.db.read().conn())
            .await?;
        Ok(row.map(|(id, name)| (TagId::new(id), name)))
    }

    /// Lightweight single-table tag lookup by normalized name.
    pub async fn find_by_name(&self, name: &str) -> Result<Option<(TagId, String)>, CoreError> {
        let norm = normalize_tag_name(name)?;
        let row: Option<(i64, String)> = tags::Entity::find()
            .select_only()
            .column(tags::Column::Id)
            .column(tags::Column::Name)
            .filter(tags::Column::Name.eq(norm))
            .into_tuple()
            .one(self.db.read().conn())
            .await?;
        Ok(row.map(|(id, name)| (TagId::new(id), name)))
    }

    pub async fn list(&self) -> Result<Vec<TagSummary>, CoreError> {
        let conn = self.db.read().conn();
        let rows = tags::Entity::find()
            .order_by_asc(tags::Column::Name)
            .all(conn)
            .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }

        let (lib_r, vt_r, idx_r, dc_r, dp_r) = tokio::try_join!(
            library_default_tags::Entity::find()
                .select_only()
                .column(library_default_tags::Column::TagId)
                .expr_as(Func::count(Expr::col(library_default_tags::Column::LibraryId)), "cnt")
                .group_by(library_default_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
            version_target_tags::Entity::find()
                .select_only()
                .column(version_target_tags::Column::TagId)
                .expr_as(Func::count(Expr::col(version_target_tags::Column::VersionTargetId)), "cnt")
                .group_by(version_target_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
            indexer_tags::Entity::find()
                .select_only()
                .column(indexer_tags::Column::TagId)
                .expr_as(Func::count(Expr::col(indexer_tags::Column::IndexerId)), "cnt")
                .group_by(indexer_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
            download_client_tags::Entity::find()
                .select_only()
                .column(download_client_tags::Column::TagId)
                .expr_as(
                    Func::count(Expr::col(download_client_tags::Column::DownloadClientId)),
                    "cnt",
                )
                .group_by(download_client_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
            delay_profile_tags::Entity::find()
                .select_only()
                .column(delay_profile_tags::Column::TagId)
                .expr_as(Func::count(Expr::col(delay_profile_tags::Column::DelayProfileId)), "cnt")
                .group_by(delay_profile_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
        )?;
        let (rp_r, rr_r, il_r, notif_r, ms_r) = tokio::try_join!(
            release_profile_tags::Entity::find()
                .select_only()
                .column(release_profile_tags::Column::TagId)
                .expr_as(Func::count(Expr::col(release_profile_tags::Column::ReleaseProfileId)), "cnt")
                .group_by(release_profile_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
            library_routing_rule_tags::Entity::find()
                .select_only()
                .column(library_routing_rule_tags::Column::TagId)
                .expr_as(Func::count(Expr::col(library_routing_rule_tags::Column::RuleId)), "cnt")
                .group_by(library_routing_rule_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
            import_list_tags::Entity::find()
                .select_only()
                .column(import_list_tags::Column::TagId)
                .expr_as(Func::count(Expr::col(import_list_tags::Column::ImportListId)), "cnt")
                .group_by(import_list_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
            notification_channel_tags::Entity::find()
                .select_only()
                .column(notification_channel_tags::Column::TagId)
                .expr_as(
                    Func::count(Expr::col(notification_channel_tags::Column::ChannelId)),
                    "cnt",
                )
                .group_by(notification_channel_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
            media_server_tags::Entity::find()
                .select_only()
                .column(media_server_tags::Column::TagId)
                .expr_as(Func::count(Expr::col(media_server_tags::Column::MediaServerId)), "cnt")
                .group_by(media_server_tags::Column::TagId)
                .into_tuple::<(i64, i64)>()
                .all(conn),
        )?;
        let lib_counts = group_counts(lib_r);
        let vt_counts = group_counts(vt_r);
        let idx_counts = group_counts(idx_r);
        let dc_counts = group_counts(dc_r);
        let dp_counts = group_counts(dp_r);
        let rp_counts = group_counts(rp_r);
        let rr_counts = group_counts(rr_r);
        let il_counts = group_counts(il_r);
        let notif_counts = group_counts(notif_r);
        let ms_counts = group_counts(ms_r);

        Ok(rows
            .into_iter()
            .map(|r| {
                let libraries = lib_counts.get(&r.id).copied().unwrap_or(0);
                let version_targets = vt_counts.get(&r.id).copied().unwrap_or(0);
                let indexers = idx_counts.get(&r.id).copied().unwrap_or(0);
                let download_clients = dc_counts.get(&r.id).copied().unwrap_or(0);
                let delay_profiles = dp_counts.get(&r.id).copied().unwrap_or(0);
                let release_profiles = rp_counts.get(&r.id).copied().unwrap_or(0);
                let routing_rules = rr_counts.get(&r.id).copied().unwrap_or(0);
                let import_lists = il_counts.get(&r.id).copied().unwrap_or(0);
                let notification_channels = notif_counts.get(&r.id).copied().unwrap_or(0);
                let media_servers = ms_counts.get(&r.id).copied().unwrap_or(0);
                let total_usages = libraries
                    + version_targets
                    + indexers
                    + download_clients
                    + delay_profiles
                    + release_profiles
                    + routing_rules
                    + import_lists
                    + notification_channels
                    + media_servers;
                TagSummary {
                    id: TagId::new(r.id),
                    name: r.name,
                    libraries,
                    version_targets,
                    indexers,
                    download_clients,
                    delay_profiles,
                    release_profiles,
                    routing_rules,
                    import_lists,
                    notification_channels,
                    media_servers,
                    total_usages,
                    created_at: r.created_at.with_timezone(&Utc),
                }
            })
            .collect())
    }

    pub async fn create(&self, raw_name: &str) -> Result<TagSummary, CoreError> {
        let clean = normalize_tag_name(raw_name)?;
        let now = Utc::now().fixed_offset();

        let inserted = self
            .db
            .write_tx(|tx| {
                let name = clean.clone();
                Box::pin(async move {
                    tags::ActiveModel {
                        name: Set(name),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!("Tag '{clean}' already exists"))
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        Ok(TagSummary {
            id: TagId::new(inserted.id),
            name: inserted.name,
            libraries: 0,
            version_targets: 0,
            indexers: 0,
            download_clients: 0,
            delay_profiles: 0,
            release_profiles: 0,
            routing_rules: 0,
            import_lists: 0,
            notification_channels: 0,
            media_servers: 0,
            total_usages: 0,
            created_at: inserted.created_at.with_timezone(&Utc),
        })
    }

    /// Renames a tag in a single UPDATE statement; all join tables reference `tags.id`.
    pub async fn rename(&self, id: TagId, raw_name: &str) -> Result<TagSummary, CoreError> {
        self.rename_for_actor(id, raw_name, true).await
    }

    /// Renames a tag, enforcing inside `write_tx` that tags attached to admin-managed resources
    /// cannot be modified without `system.settings` (zero TOCTOU, F-13).
    pub async fn rename_for_actor(
        &self,
        id: TagId,
        raw_name: &str,
        can_manage_system: bool,
    ) -> Result<TagSummary, CoreError> {
        let clean = normalize_tag_name(raw_name)?;

        let tag_lock_key = format!("tag:{}", id.as_i64());
        let updated = self
            .db
            .write_tx(|tx| {
                let name = clean.clone();
                let tag_lock_key = tag_lock_key.clone();
                Box::pin(async move {
                    acquire_tx_advisory_locks(tx, &[tag_lock_key.as_str()]).await?;
                    let Some(existing) = tags::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!("Tag {} not found", id.as_i64())));
                    };
                    if !can_manage_system && tag_has_admin_usages_conn(tx, id.as_i64()).await? {
                        return Err(CoreError::Forbidden(
                            "Renaming a tag attached to indexers, download clients, delay/release profiles, routing rules, import lists, notification channels, or media servers requires 'system.settings' permission"
                                .to_string(),
                        ));
                    }
                    if existing.name == name {
                        return Ok(existing);
                    }
                    let mut active: tags::ActiveModel = existing.into();
                    active.name = Set(name.clone());
                    active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!("Tag '{name}' already exists"))
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        let summary = single_tag_usage(self.db.read().conn(), id, updated).await?;
        Ok(summary)
    }

    pub async fn delete(&self, id: TagId) -> Result<(), CoreError> {
        self.delete_for_actor(id, true).await
    }

    /// Deletes a tag, enforcing inside `write_tx` that tags attached to admin-managed resources
    /// cannot be deleted without `system.settings` (zero TOCTOU, F-13).
    pub async fn delete_for_actor(
        &self,
        id: TagId,
        can_manage_system: bool,
    ) -> Result<(), CoreError> {
        let tag_lock_key = format!("tag:{}", id.as_i64());
        self.db
            .write_tx_retry(|tx| {
                let tag_lock_key = tag_lock_key.clone();
                Box::pin(async move {
                    acquire_tx_advisory_locks(tx, &[tag_lock_key.as_str()]).await?;
                    if tags::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .is_none()
                    {
                        return Err(CoreError::NotFound(format!("Tag {} not found", id.as_i64())));
                    }
                    if !can_manage_system && tag_has_admin_usages_conn(tx, id.as_i64()).await? {
                        return Err(CoreError::Forbidden(
                            "Deleting a tag attached to indexers, download clients, delay/release profiles, routing rules, import lists, notification channels, or media servers requires 'system.settings' permission"
                                .to_string(),
                        ));
                    }
                    let rp_links = release_profile_tags::Entity::find()
                        .filter(release_profile_tags::Column::TagId.eq(id.as_i64()))
                        .all(tx)
                        .await?;
                    if !rp_links.is_empty() {
                        let rp_ids: Vec<i64> =
                            rp_links.into_iter().map(|r| r.release_profile_id).collect();
                        for chunk in rp_ids.chunks(TAG_IN_CHUNK_SIZE) {
                            let enabled_rps = release_profiles::Entity::find()
                                .filter(release_profiles::Column::Id.is_in(chunk.to_vec()))
                                .filter(release_profiles::Column::Enabled.eq(true))
                                .all(tx)
                                .await?;
                            if enabled_rps.is_empty() {
                                continue;
                            }
                            let enabled_ids: Vec<i64> = enabled_rps.iter().map(|rp| rp.id).collect();
                            let counts: HashMap<i64, i64> = release_profile_tags::Entity::find()
                                .select_only()
                                .column(release_profile_tags::Column::ReleaseProfileId)
                                .expr_as(
                                    Func::count(Expr::col(release_profile_tags::Column::TagId)),
                                    "cnt",
                                )
                                .filter(
                                    release_profile_tags::Column::ReleaseProfileId
                                        .is_in(enabled_ids),
                                )
                                .group_by(release_profile_tags::Column::ReleaseProfileId)
                                .into_tuple::<(i64, i64)>()
                                .all(tx)
                                .await?
                                .into_iter()
                                .collect();
                            for rp in enabled_rps {
                                let tag_count = counts.get(&rp.id).copied().unwrap_or(0);
                                if tag_count <= 1 {
                                    return Err(CoreError::Conflict(format!(
                                        "Cannot delete tag {}: it is the sole tag on enabled release profile '{}'",
                                        id.as_i64(),
                                        rp.name
                                    )));
                                }
                            }
                        }
                    }

                    let affected_rule_ids: Vec<i64> = library_routing_rule_tags::Entity::find()
                        .filter(library_routing_rule_tags::Column::TagId.eq(id.as_i64()))
                        .all(tx)
                        .await?
                        .into_iter()
                        .map(|r| r.rule_id)
                        .collect();

                    let res = tags::Entity::delete_by_id(id.as_i64()).exec(tx).await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!("Tag {} not found", id.as_i64())));
                    }
                    crate::routing::disable_emptied_routing_rules_tx(tx, &affected_rule_ids)
                        .await?;
                    Ok(())
                })
            })
            .await?;

        if let Some(ref quality) = self.quality {
            quality.invalidate_ruleset();
        }
        Ok(())
    }
}

fn group_counts(rows: Vec<(i64, i64)>) -> HashMap<i64, u64> {
    rows.into_iter()
        .map(|(tid, cnt)| (tid, cnt.max(0) as u64))
        .collect()
}

async fn tag_has_admin_usages_conn<C: sea_orm::ConnectionTrait>(
    conn: &C,
    raw_id: i64,
) -> Result<bool, CoreError> {
    Ok(indexer_tags::Entity::find()
        .filter(indexer_tags::Column::TagId.eq(raw_id))
        .one(conn)
        .await?
        .is_some()
        || download_client_tags::Entity::find()
            .filter(download_client_tags::Column::TagId.eq(raw_id))
            .one(conn)
            .await?
            .is_some()
        || delay_profile_tags::Entity::find()
            .filter(delay_profile_tags::Column::TagId.eq(raw_id))
            .one(conn)
            .await?
            .is_some()
        || release_profile_tags::Entity::find()
            .filter(release_profile_tags::Column::TagId.eq(raw_id))
            .one(conn)
            .await?
            .is_some()
        || library_routing_rule_tags::Entity::find()
            .filter(library_routing_rule_tags::Column::TagId.eq(raw_id))
            .one(conn)
            .await?
            .is_some()
        || import_list_tags::Entity::find()
            .filter(import_list_tags::Column::TagId.eq(raw_id))
            .one(conn)
            .await?
            .is_some()
        || notification_channel_tags::Entity::find()
            .filter(notification_channel_tags::Column::TagId.eq(raw_id))
            .one(conn)
            .await?
            .is_some()
        || media_server_tags::Entity::find()
            .filter(media_server_tags::Column::TagId.eq(raw_id))
            .one(conn)
            .await?
            .is_some())
}

async fn single_tag_usage(
    conn: &DatabaseConnection,
    id: TagId,
    tag_row: tags::Model,
) -> Result<TagSummary, CoreError> {
    use sea_orm::PaginatorTrait;
    let raw_id = id.as_i64();
    let libraries = library_default_tags::Entity::find()
        .filter(library_default_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let version_targets = version_target_tags::Entity::find()
        .filter(version_target_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let indexers = indexer_tags::Entity::find()
        .filter(indexer_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let download_clients = download_client_tags::Entity::find()
        .filter(download_client_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let delay_profiles = delay_profile_tags::Entity::find()
        .filter(delay_profile_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let release_profiles = release_profile_tags::Entity::find()
        .filter(release_profile_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let routing_rules = library_routing_rule_tags::Entity::find()
        .filter(library_routing_rule_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let import_lists = import_list_tags::Entity::find()
        .filter(import_list_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let notification_channels = notification_channel_tags::Entity::find()
        .filter(notification_channel_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let media_servers = media_server_tags::Entity::find()
        .filter(media_server_tags::Column::TagId.eq(raw_id))
        .count(conn)
        .await?;
    let total_usages = libraries
        + version_targets
        + indexers
        + download_clients
        + delay_profiles
        + release_profiles
        + routing_rules
        + import_lists
        + notification_channels
        + media_servers;
    Ok(TagSummary {
        id,
        name: tag_row.name,
        libraries,
        version_targets,
        indexers,
        download_clients,
        delay_profiles,
        release_profiles,
        routing_rules,
        import_lists,
        notification_channels,
        media_servers,
        total_usages,
        created_at: tag_row.created_at.with_timezone(&Utc),
    })
}

#[cfg(test)]
mod tests {
    use super::normalize_tag_name;

    #[test]
    fn normalize_tag_name_allows_spaces_and_normalizes() {
        assert_eq!(normalize_tag_name("Kid TV Shows").unwrap(), "kid tv shows");
        assert_eq!(
            normalize_tag_name("  Kid   TV   Shows  ").unwrap(),
            "kid tv shows"
        );
        assert_eq!(normalize_tag_name("Anime-4K").unwrap(), "anime-4k");
        assert_eq!(normalize_tag_name("v2.0_hd").unwrap(), "v2.0_hd");
        assert_eq!(
            normalize_tag_name(&"a".repeat(64)).unwrap(),
            "a".repeat(64)
        );
    }

    #[test]
    fn normalize_tag_name_rejects_invalid_inputs() {
        assert!(normalize_tag_name("").is_err());
        assert!(normalize_tag_name("   ").is_err());
        assert!(normalize_tag_name(&"a".repeat(65)).is_err());
        assert!(normalize_tag_name("kid,tv").is_err());
        assert!(normalize_tag_name("kid/tv").is_err());
        assert!(normalize_tag_name("kid\ntv").is_err());
        assert!(normalize_tag_name("kid\ttv").is_err());
    }
}

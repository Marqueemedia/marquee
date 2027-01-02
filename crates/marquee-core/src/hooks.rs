//! Core-to-Sidecar lifecycle hook contracts.
//!
//! Owns narrow, one-way trait interfaces (`RoleDeleteGuard`, `UserPrivilegeGuard`,
//! `IdentityLifecycleHook`, `TargetLifecycleHook`, `FileLifecycleHook`) so Core Kernel modules
//! (`iam`, `external_auth`, `catalog`, `targets`, `scanner`, `importer`) never import sidecar
//! modules or sidecar SeaORM entities (`requests`, `invites`, `watchlist`, `import_lists`).
//! Does *not* own any concrete sidecar implementations (those live inside each sidecar and are
//! wired during `AppRuntime` bootstrap).
//! Invariants: all hooks execute inside the caller's existing `DatabaseTransaction` — hooks must
//! never perform external network I/O or slow disk I/O inside `tx`.

use std::collections::{BTreeSet, HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sea_orm::{DatabaseConnection, DatabaseTransaction};

use marquee_domain::{
    ImportListProviderType, LibraryId, MediaFileId, MediaItemId, QualityProfileId, RootFolderId,
    TagId, UserId, VersionTargetId,
};

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::events::DomainEvent;

/// Hook invoked by `IamService::delete_role` inside the role-deletion write transaction.
///
/// Sidecars (such as `invites`) implement this trait to block role deletion when active
/// references exist and atomically clean up expired/inactive references without `iam/` ever
/// importing sidecar tables.
#[async_trait]
pub trait RoleDeleteGuard: Send + Sync {
    async fn before_role_delete_tx(
        &self,
        tx: &DatabaseTransaction,
        role_id: i64,
    ) -> Result<(), CoreError>;
}

/// Hook invoked by Core IAM (`create_user`, `update_user`, `delete_user`,
/// `set_user_permission_overrides`) inside the write transaction so sidecars (such as
/// `requests`) can enforce non-RBAC capability anti-escalation (e.g. request profile
/// grants, auto-approve, and quotas) without Core `iam/` importing sidecar entities.
#[async_trait]
pub trait UserPrivilegeGuard: Send + Sync {
    /// Verify that `live_actor` may assign `role_ids` to a user.
    async fn ensure_actor_can_assign_roles_tx(
        &self,
        _tx: &DatabaseTransaction,
        _live_actor: &AuthPrincipal,
        _role_ids: &[i64],
    ) -> Result<(), CoreError> {
        Ok(())
    }

    /// Verify that `live_actor` may mutate, take over credentials for, override, delete,
    /// or delegate automated actions to `target_principal`.
    async fn ensure_actor_can_manage_target_user_tx(
        &self,
        _tx: &DatabaseTransaction,
        _live_actor: &AuthPrincipal,
        _target_principal: &AuthPrincipal,
    ) -> Result<(), CoreError> {
        Ok(())
    }

    /// Verify that `live_actor` may edit or delete a role given its existing/post-update
    /// expanded RBAC permissions and any sidecar policies attached to `role_id`.
    async fn ensure_actor_can_manage_role_policy_tx(
        &self,
        _tx: &DatabaseTransaction,
        _live_actor: &AuthPrincipal,
        _role_id: i64,
        _effective_role_permissions: &BTreeSet<String>,
    ) -> Result<(), CoreError> {
        Ok(())
    }
}

/// Hook invoked by Core IAM (`delete_user`, `update_user`, `set_user_permission_overrides`,
/// `update_role`) inside the write transaction so sidecars (such as `invites`) can revoke active
/// invites whose inviter is deleted, disabled, demoted, or no longer authorized for a role.
#[async_trait]
pub trait IamLifecycleHook: Send + Sync {
    async fn before_user_deleted_tx(
        &self,
        _tx: &DatabaseTransaction,
        _user_id: UserId,
    ) -> Result<(), CoreError> {
        Ok(())
    }

    async fn after_user_updated_tx(
        &self,
        _tx: &DatabaseTransaction,
        _user_id: UserId,
        _disabled: bool,
    ) -> Result<(), CoreError> {
        Ok(())
    }

    async fn after_role_updated_tx(
        &self,
        _tx: &DatabaseTransaction,
        _role_id: i64,
    ) -> Result<(), CoreError> {
        Ok(())
    }
}

/// Hook invoked by `ExternalAuthService` when a login identity is unlinked or reassigned.
///
/// Sidecars (such as `watchlist`) implement this trait to clean up provider-synced rows
/// atomically inside the same write transaction without `external_auth/` importing sidecar tables.
#[async_trait]
pub trait IdentityLifecycleHook: Send + Sync {
    async fn on_identity_unlinked_tx(
        &self,
        _tx: &DatabaseTransaction,
        _user_id: UserId,
        _provider: &str,
    ) -> Result<(), CoreError> {
        Ok(())
    }

    async fn on_identity_reassigned_tx(
        &self,
        _tx: &DatabaseTransaction,
        _from_user_id: UserId,
        _to_user_id: UserId,
        _provider: &str,
    ) -> Result<(), CoreError> {
        Ok(())
    }

    /// Optional post-commit notification (e.g. publishing `DomainEvent::WatchlistUpdated`).
    async fn after_identity_changed(&self, _affected_users: &[UserId], _provider: &str) {}

    /// Optional read-only hook returning the most recent sync timestamp maintained by a sidecar
    /// for `(user_id, provider)` (e.g. Plex Watchlist last-synced timestamp).
    async fn last_synced_at_conn(
        &self,
        _conn: &DatabaseConnection,
        _user_id: UserId,
        _provider: &str,
    ) -> Result<Option<DateTime<Utc>>, CoreError> {
        Ok(None)
    }
}

/// Hook invoked by core media pipelines (`scanner`, `importer`, `targets`, `catalog`) when a
/// version target changes state, replaces a sibling target, is deleted, or media items merge.
///
/// Sidecars (such as `requests`) implement this trait to reconcile request status/links inside
/// the same write transaction without core media modules importing `media_requests`.
/// Each method returns post-commit [`DomainEvent`]s for the caller to publish after `write_tx`
/// succeeds.
#[async_trait]
pub trait TargetLifecycleHook: Send + Sync {
    async fn on_target_changed_tx(
        &self,
        _tx: &DatabaseTransaction,
        _version_target_id: VersionTargetId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }

    async fn on_target_replaced_tx(
        &self,
        _tx: &DatabaseTransaction,
        _replaced_target_id: VersionTargetId,
        _new_target_id: VersionTargetId,
        _new_library_id: LibraryId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }

    async fn before_target_deleted_tx(
        &self,
        _tx: &DatabaseTransaction,
        _version_target_id: VersionTargetId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }

    async fn before_media_deleted_tx(
        &self,
        _tx: &DatabaseTransaction,
        _media_item_id: MediaItemId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }

    async fn on_media_merged_tx(
        &self,
        _tx: &DatabaseTransaction,
        _from_media_item_id: MediaItemId,
        _to_media_item_id: MediaItemId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }

    async fn on_media_rematched_tx(
        &self,
        _tx: &DatabaseTransaction,
        _media_item_id: MediaItemId,
        _new_tmdb_id: Option<i32>,
        _new_tvdb_id: Option<i32>,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }
}

/// Hook invoked by core media file pipelines (`importer`, `targets`, `scanner`) when an
/// individual `media_files` row is imported, relocated/renamed, or deleted.
///
/// Sidecars (such as `requests/issues` and `subtitles`) implement this trait inside the caller's
/// existing write transaction without Core importing sidecar tables. Returned [`DomainEvent`]s
/// are published post-commit.
#[async_trait]
pub trait FileLifecycleHook: Send + Sync {
    async fn on_file_imported_tx(
        &self,
        _tx: &DatabaseTransaction,
        _version_target_id: VersionTargetId,
        _media_file_id: MediaFileId,
        _is_upgrade: bool,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }

    async fn on_file_discovered_tx(
        &self,
        _tx: &DatabaseTransaction,
        _version_target_id: VersionTargetId,
        _media_file_id: MediaFileId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }

    async fn on_file_relocated_tx(
        &self,
        _tx: &DatabaseTransaction,
        _media_file_id: MediaFileId,
        _old_relative_path: &str,
        _new_relative_path: &str,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }

    /// Variant of [`Self::on_file_relocated_tx`] allowing relocation callers to pass normalized
    /// old sidecar relative paths (or filenames) that failed/skipped moving on disk so sidecar
    /// hooks do not rewrite DB pointers for unmoved files.
    async fn on_file_relocated_with_skipped_tx(
        &self,
        tx: &DatabaseTransaction,
        media_file_id: MediaFileId,
        old_relative_path: &str,
        new_relative_path: &str,
        _skipped_sidecar_names: &HashSet<String>,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        self.on_file_relocated_tx(tx, media_file_id, old_relative_path, new_relative_path)
            .await
    }

    async fn before_file_deleted_tx(
        &self,
        _tx: &DatabaseTransaction,
        _media_file_id: MediaFileId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        Ok(Vec::new())
    }

    /// Optional post-commit notification invoked strictly outside any DB write transaction after
    /// a media file import commits cleanly (e.g. enqueueing `subtitle_post_import`).
    async fn after_file_imported(
        &self,
        _version_target_id: VersionTargetId,
        _media_file_id: MediaFileId,
        _is_upgrade: bool,
    ) {
    }

    /// Optional post-commit notification invoked after a library/target scan inserts or updates
    /// `media_file_id` (strictly outside any DB write transaction).
    async fn after_file_discovered(
        &self,
        _version_target_id: VersionTargetId,
        _media_file_id: MediaFileId,
    ) {
    }

    /// Optional post-commit notification invoked after a target scan completes for existing
    /// unchanged files present on disk (e.g. to reconcile newly dropped sidecar subtitles).
    async fn after_target_scanned(
        &self,
        _version_target_id: VersionTargetId,
        _media_file_ids: &[MediaFileId],
    ) {
    }
}

/// Narrow read-only health finding returned by [`SubtitleHealthLookup`].
#[derive(Debug, Clone)]
pub struct SubtitleProviderHealthIssue {
    pub provider_name: String,
    pub is_error: bool,
    pub message: String,
}

/// Narrow read-only contract allowing `system/health.rs` to surface subtitle provider quota and
/// backoff warnings without importing `subtitles/` entities directly.
#[async_trait]
pub trait SubtitleHealthLookup: Send + Sync {
    async fn subtitle_health_issues(&self) -> Result<Vec<SubtitleProviderHealthIssue>, CoreError>;
}

/// Resolved media target and file attached to an open/remediating `subtitle` media issue.
#[derive(Debug, Clone)]
pub struct SubtitleIssueTarget {
    pub issue_id: i64,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub episode_id: Option<i64>,
    pub media_file_id: MediaFileId,
}

/// Narrow contract allowing `subtitles/` to remediate and auto-resolve `subtitle`-category
/// `media_issues` rows without importing `requests/` modules or tables directly.
#[async_trait]
pub trait SubtitleIssueHook: Send + Sync {
    async fn load_subtitle_issue_target(
        &self,
        issue_id: i64,
    ) -> Result<SubtitleIssueTarget, CoreError>;

    async fn mark_subtitle_issue_remediating_tx(
        &self,
        tx: &DatabaseTransaction,
        target: &SubtitleIssueTarget,
        note: &str,
    ) -> Result<Option<DomainEvent>, CoreError>;

    async fn auto_resolve_subtitle_issues_tx(
        &self,
        tx: &DatabaseTransaction,
        media_file_id: MediaFileId,
        version_target_id: VersionTargetId,
        resolution_note: &str,
    ) -> Result<Vec<DomainEvent>, CoreError>;
}

/// Narrow read-only contract allowing `retention/` to check watchlist membership without
/// importing `watchlist/` entities directly.
#[async_trait]
pub trait WatchlistLookup: Send + Sync {
    async fn watchlisted_media_item_ids(
        &self,
        media_item_ids: &[MediaItemId],
    ) -> Result<HashSet<MediaItemId>, CoreError>;

    /// Returns a map from `media_item_id` to all users who currently have that item watchlisted.
    async fn watchlisted_users_by_media_item_ids(
        &self,
        _media_item_ids: &[MediaItemId],
    ) -> Result<HashMap<MediaItemId, Vec<UserId>>, CoreError> {
        Ok(HashMap::new())
    }
}

/// Request provenance summary returned by [`RequestProvenanceLookup`].
#[derive(Debug, Clone, Default)]
pub struct TargetRequestProvenance {
    pub requester_user_ids: Vec<UserId>,
}

/// Narrow read-only contract allowing `retention/` to inspect which users requested a
/// `version_target` without importing `requests/` entities directly.
#[async_trait]
pub trait RequestProvenanceLookup: Send + Sync {
    async fn request_provenance_for_targets(
        &self,
        target_ids: &[VersionTargetId],
    ) -> Result<HashMap<VersionTargetId, TargetRequestProvenance>, CoreError>;
}

/// Transition event emitted after `retention::watch_sync` commits an incremental `0 -> >0`
/// play-count completion so sibling sidecars (such as `requests`) can react without cross-sidecar
/// imports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchCompletionEvent {
    pub user_id: Option<UserId>,
    pub media_item_id: MediaItemId,
    pub episode_id: Option<i64>,
}

/// Post-commit hook invoked strictly outside DB write transactions when incremental watch sync
/// records newly completed titles or episodes.
#[async_trait]
pub trait WatchCompletionHook: Send + Sync {
    async fn on_watch_completions(&self, events: &[WatchCompletionEvent]);
}

/// Conflict-handling mode passed from Core `arr_migration` to [`ImportListMigrationHook`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigratedConflictMode {
    ReuseIdentical,
    PrefixWithSource,
    Skip,
}

/// Outcome classification returned by [`ImportListMigrationHook::commit_migrated_import_list`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigratedImportListStatus {
    Created,
    Reused,
    Renamed,
    Skipped,
}

/// Input payload for creating or reusing a migrated global import list via sidecar hook.
pub struct MigratedImportListInput {
    pub name: String,
    pub source_prefix: String,
    pub conflict_mode: MigratedConflictMode,
    pub provider: ImportListProviderType,
    pub enabled: bool,
    pub media_filter: String,
    pub config_json: serde_json::Value,
    pub secret: Option<secrecy::SecretString>,
    pub target_library_id: Option<LibraryId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub root_folder_id: Option<RootFolderId>,
    pub monitored: bool,
    pub search_on_add: bool,
    pub tag_ids: Vec<TagId>,
}

impl std::fmt::Debug for MigratedImportListInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigratedImportListInput")
            .field("name", &self.name)
            .field("source_prefix", &self.source_prefix)
            .field("conflict_mode", &self.conflict_mode)
            .field("provider", &self.provider)
            .field("enabled", &self.enabled)
            .field("media_filter", &self.media_filter)
            .field("has_secret", &self.secret.is_some())
            .field("target_library_id", &self.target_library_id)
            .field("quality_profile_id", &self.quality_profile_id)
            .field("root_folder_id", &self.root_folder_id)
            .finish()
    }
}

/// Result returned by [`ImportListMigrationHook::commit_migrated_import_list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigratedImportListOutcome {
    pub status: MigratedImportListStatus,
    pub local_id: Option<i64>,
    pub final_name: String,
}

/// Narrow Core-to-Sidecar hook enabling `arr_migration/` to preview and persist migrated global
/// import lists without importing `crate::import_lists` or `entities::import_lists`.
#[async_trait]
pub trait ImportListMigrationHook: Send + Sync {
    /// Returns a map of `name.to_ascii_lowercase() -> (provider, config_json)` for global import
    /// lists (`owner_user_id IS NULL`) using `ReadDb`.
    async fn existing_global_list_signatures(
        &self,
    ) -> Result<HashMap<String, (String, String)>, CoreError>;

    /// Creates, reuses, renames, or skips a migrated global import list inside its own
    /// `write_tx_retry`, encrypting any optional `secret` with the table's canonical per-row AAD.
    async fn commit_migrated_import_list(
        &self,
        input: MigratedImportListInput,
    ) -> Result<MigratedImportListOutcome, CoreError>;
}

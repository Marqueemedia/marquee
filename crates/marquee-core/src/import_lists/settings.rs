//! Import Lists persistent settings (`import_lists.settings`) and multi-user sharing banner state.
//!
//! Owns [`CONFIG_KEY_IMPORT_LISTS_SETTINGS`], [`ImportListsSettings`], [`MultiUserSharingMode`],
//! [`MultiUserImportListStatus`], and `ImportListService` methods for reading settings,
//! computing whether the 1-user → multi-user sharing banner should display, and applying an
//! admin's sharing choice transactionally.
//! Does *not* own per-user personal list CRUD (`import_lists::personal`) or raw `settings` SQL
//! (routes all persistence through Core `ConfigStore` and user counts through `IamService`).
//! Invariants: `max_personal_lists_per_user` defaults to 15 (`1..=50`); existing global lists
//! remain private (`shared_with_users = false`) until the admin explicitly shares them.

use chrono::Utc;
use marquee_db::entities::import_lists;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, sea_query::Expr};
use serde::{Deserialize, Serialize};

use super::ImportListService;
use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::iam::IamService;

pub const CONFIG_KEY_IMPORT_LISTS_SETTINGS: &str = "import_lists.settings";
pub const DEFAULT_MAX_PERSONAL_LISTS_PER_USER: i32 = 15;
pub const MIN_MAX_PERSONAL_LISTS_PER_USER: i32 = 1;
pub const MAX_MAX_PERSONAL_LISTS_PER_USER: i32 = 50;

pub const MULTI_USER_SHARE_PROMPT_PENDING: &str = "pending";
pub const MULTI_USER_SHARE_PROMPT_RESOLVED: &str = "resolved";

fn default_share_prompt() -> String {
    MULTI_USER_SHARE_PROMPT_PENDING.to_string()
}

fn default_max_personal_lists() -> i32 {
    DEFAULT_MAX_PERSONAL_LISTS_PER_USER
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportListsSettings {
    #[serde(default = "default_share_prompt")]
    pub multi_user_share_prompt: String,
    #[serde(default = "default_max_personal_lists")]
    pub max_personal_lists_per_user: i32,
    #[serde(default)]
    pub legacy_watchlist_migrated: bool,
}

impl Default for ImportListsSettings {
    fn default() -> Self {
        Self {
            multi_user_share_prompt: default_share_prompt(),
            max_personal_lists_per_user: default_max_personal_lists(),
            legacy_watchlist_migrated: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultiUserSharingMode {
    ShareAll,
    AdminOnly,
    PerList,
    Dismiss,
}

#[derive(Debug, Clone, Serialize)]
pub struct MultiUserImportListStatus {
    pub show_banner: bool,
    pub total_active_users: u64,
    pub non_admin_active_users: u64,
    pub max_personal_lists_per_user: i32,
}

impl ImportListService {
    pub(super) fn config_store(&self) -> ConfigStore {
        ConfigStore::new(self.db.clone(), self.secret_key.clone())
    }

    /// Reads persisted `import_lists.settings` (falling back to defaults if unset).
    pub async fn get_settings(&self) -> Result<ImportListsSettings, CoreError> {
        let store = self.config_store();
        Ok(store
            .get_json::<ImportListsSettings>(CONFIG_KEY_IMPORT_LISTS_SETTINGS)
            .await?
            .map(|(_, cfg)| cfg)
            .unwrap_or_default())
    }

    /// Persists updated `import_lists.settings` through `ConfigStore`.
    pub(super) async fn save_settings(
        &self,
        settings: &ImportListsSettings,
    ) -> Result<(), CoreError> {
        let mut normalized = settings.clone();
        normalized.max_personal_lists_per_user = normalized
            .max_personal_lists_per_user
            .clamp(MIN_MAX_PERSONAL_LISTS_PER_USER, MAX_MAX_PERSONAL_LISTS_PER_USER);
        self.config_store()
            .set_json(CONFIG_KEY_IMPORT_LISTS_SETTINGS, &normalized, 1)
            .await?;
        Ok(())
    }

    /// Computes read-only multi-user banner eligibility for Settings → Import Lists.
    pub async fn get_multi_user_status(&self) -> Result<MultiUserImportListStatus, CoreError> {
        let settings = self.get_settings().await?;
        let conn = self.db.read().conn();
        let counts = IamService::active_user_counts_conn(conn).await?;
        let global_list_count = import_lists::Entity::find()
            .filter(import_lists::Column::OwnerUserId.is_null())
            .count(conn)
            .await?;
        let show_banner = settings.multi_user_share_prompt == MULTI_USER_SHARE_PROMPT_PENDING
            && counts.total_active_users > 1
            && global_list_count > 0;
        Ok(MultiUserImportListStatus {
            show_banner,
            total_active_users: counts.total_active_users,
            non_admin_active_users: counts.non_admin_active_users,
            max_personal_lists_per_user: settings
                .max_personal_lists_per_user
                .clamp(MIN_MAX_PERSONAL_LISTS_PER_USER, MAX_MAX_PERSONAL_LISTS_PER_USER),
        })
    }

    /// Applies the admin's one-time multi-user global list visibility choice and marks the
    /// banner resolved inside a single atomic write sequence.
    pub async fn apply_multi_user_sharing_mode(
        &self,
        mode: MultiUserSharingMode,
    ) -> Result<MultiUserImportListStatus, CoreError> {
        let mut current = self.get_settings().await?;
        current.multi_user_share_prompt = MULTI_USER_SHARE_PROMPT_RESOLVED.to_string();
        let set_shared = match mode {
            MultiUserSharingMode::ShareAll => Some(true),
            MultiUserSharingMode::AdminOnly => Some(false),
            MultiUserSharingMode::PerList | MultiUserSharingMode::Dismiss => None,
        };
        let now = Utc::now().fixed_offset();
        let store = self.config_store();
        self.db
            .write_tx(|tx| {
                let current = current.clone();
                let store = store.clone();
                Box::pin(async move {
                    if let Some(shared) = set_shared {
                        import_lists::Entity::update_many()
                            .col_expr(import_lists::Column::SharedWithUsers, Expr::value(shared))
                            .col_expr(import_lists::Column::UpdatedAt, Expr::value(now))
                            .filter(import_lists::Column::OwnerUserId.is_null())
                            .exec(tx)
                            .await?;
                    }
                    store
                        .set_json_in_tx(tx, CONFIG_KEY_IMPORT_LISTS_SETTINGS, &current, 1)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        store.invalidate_key(CONFIG_KEY_IMPORT_LISTS_SETTINGS).await;

        self.get_multi_user_status().await
    }
}

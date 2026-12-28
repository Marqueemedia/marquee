//! Watchlist sync settings (`watchlist.settings`) and per-user auto-request preferences
//! (`user_watchlist_preferences`).
//!
//! Owns Plex watchlist sync schedule configuration (persisted through Core `ConfigStore` and
//! synchronized to `job_schedules` via Core `JobEngine::sync_schedule_db`) and per-user Plex
//! auto-request toggles (`plex_auto_request_movies`, `plex_auto_request_tv`).
//! Does *not* own request quotas or profile grants (`requests::policy`).
//! Invariants: validates interval bounds (`300..=86_400`); checks user existence via Core
//! `IamService::user_exists_conn` instead of importing `entities::users`.

use std::collections::HashMap;

use chrono::Utc;
use sea_orm::{ActiveModelTrait, DatabaseTransaction, EntityTrait, Set};
use serde::{Deserialize, Serialize};
use serde_json::json;

use marquee_db::{acquire_tx_advisory_locks, entities::user_watchlist_preferences};
use marquee_domain::UserId;

use crate::auth::{AuditContext, AuthMethod, AuthPrincipal, record_audit_tx};
use crate::error::CoreError;
use crate::hooks::UserPrivilegeGuard;
use crate::iam::{IamService, ManageUserOptions};
use crate::jobs::JobEngine;
use crate::requests::{
    RequestUserPrivilegeGuard, UpdateUserRequestPreferencesInput, UserRequestPreferencesView,
};

use super::{JOB_PLEX_WATCHLIST_SYNC, WatchlistService};

pub const CONFIG_KEY_WATCHLIST_SETTINGS: &str = "watchlist.settings";
pub const MIN_WATCHLIST_SYNC_INTERVAL_SECS: i32 = 300;
pub const MAX_WATCHLIST_SYNC_INTERVAL_SECS: i32 = 86_400;

fn default_plex_watchlist_sync_interval() -> i32 {
    1800
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WatchlistSettings {
    #[serde(default)]
    pub plex_watchlist_sync_enabled: bool,
    #[serde(default = "default_plex_watchlist_sync_interval")]
    pub plex_watchlist_sync_interval_secs: i32,
}

impl Default for WatchlistSettings {
    fn default() -> Self {
        Self {
            plex_watchlist_sync_enabled: false,
            plex_watchlist_sync_interval_secs: default_plex_watchlist_sync_interval(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateWatchlistSettingsInput {
    pub plex_watchlist_sync_enabled: Option<bool>,
    pub plex_watchlist_sync_interval_secs: Option<i32>,
}

impl WatchlistService {
    /// Returns persisted `watchlist.settings` (falling back to defaults if not configured yet).
    pub async fn get_settings(&self) -> Result<WatchlistSettings, CoreError> {
        let store = self.config_store();
        Ok(store
            .get_json::<WatchlistSettings>(CONFIG_KEY_WATCHLIST_SETTINGS)
            .await?
            .map(|(_, cfg)| cfg)
            .unwrap_or_default())
    }

    /// Updates `watchlist.settings` through `ConfigStore` and synchronizes the
    /// `plex_watchlist_sync` schedule via Core `JobEngine::sync_schedule_db`.
    pub async fn update_settings(
        &self,
        input: UpdateWatchlistSettingsInput,
    ) -> Result<WatchlistSettings, CoreError> {
        if let Some(interval) = input.plex_watchlist_sync_interval_secs
            && !(MIN_WATCHLIST_SYNC_INTERVAL_SECS..=MAX_WATCHLIST_SYNC_INTERVAL_SECS)
                .contains(&interval)
        {
            return Err(CoreError::validation(
                format!(
                    "plex_watchlist_sync_interval_secs must be between {MIN_WATCHLIST_SYNC_INTERVAL_SECS} and {MAX_WATCHLIST_SYNC_INTERVAL_SECS}"
                ),
                Some("plex_watchlist_sync_interval_secs"),
            ));
        }

        let store = self.config_store();
        let next = self
            .db
            .write_tx(|tx| {
                let store = store.clone();
                let input = input.clone();
                Box::pin(async move {
                    let lock_key = format!("setting:{CONFIG_KEY_WATCHLIST_SETTINGS}");
                    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let mut next = store
                        .get_json_tx::<WatchlistSettings>(tx, CONFIG_KEY_WATCHLIST_SETTINGS)
                        .await?
                        .unwrap_or_default();
                    if let Some(enabled) = input.plex_watchlist_sync_enabled {
                        next.plex_watchlist_sync_enabled = enabled;
                    }
                    if let Some(interval) = input.plex_watchlist_sync_interval_secs {
                        next.plex_watchlist_sync_interval_secs = interval;
                    }
                    store
                        .upsert_json_tx(tx, CONFIG_KEY_WATCHLIST_SETTINGS, &next, 1)
                        .await?;
                    Ok::<WatchlistSettings, CoreError>(next)
                })
            })
            .await?;

        self.config_store()
            .invalidate_key(CONFIG_KEY_WATCHLIST_SETTINGS)
            .await;

        JobEngine::sync_schedule_db(
            &self.db,
            JOB_PLEX_WATCHLIST_SYNC,
            next.plex_watchlist_sync_enabled,
            next.plex_watchlist_sync_interval_secs,
        )
        .await?;

        Ok(next)
    }

    /// Reads a user's Plex auto-request opt-in preferences from `user_watchlist_preferences`.
    pub async fn get_user_preferences(
        &self,
        user_id: UserId,
    ) -> Result<UserRequestPreferencesView, CoreError> {
        let row = user_watchlist_preferences::Entity::find_by_id(user_id.to_string())
            .one(self.db.read().conn())
            .await?;
        Ok(match row {
            Some(r) => UserRequestPreferencesView {
                plex_auto_request_movies: r.plex_auto_request_movies,
                plex_auto_request_tv: r.plex_auto_request_tv,
            },
            None => UserRequestPreferencesView {
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
            },
        })
    }

    /// Batch-loads all users' Plex auto-request preferences (`user_id -> (movies, tv)`).
    pub async fn batch_user_preferences(
        &self,
    ) -> Result<HashMap<String, (bool, bool)>, CoreError> {
        let rows = user_watchlist_preferences::Entity::find()
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.user_id, (r.plex_auto_request_movies, r.plex_auto_request_tv)))
            .collect())
    }

    /// Updates a user's Plex auto-request preferences under interactive-session enforcement,
    /// live-DB authorization (self or `system.users`/`requests.manage`), and transactional auditing.
    pub async fn put_user_preferences_for_actor(
        &self,
        actor: &AuthPrincipal,
        target_user_id: UserId,
        input: UpdateUserRequestPreferencesInput,
        audit: AuditContext,
    ) -> Result<UserRequestPreferencesView, CoreError> {
        actor.require_session()?;
        let actor_clone = actor.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let config_store = self.config_store.clone();
        let (movies, tv) = self
            .db
            .write_tx(|tx| {
                let actor_clone = actor_clone.clone();
                let audit = audit.clone();
                let config_store = config_store.clone();
                Box::pin(async move {
                    if actor_clone.user_id == target_user_id {
                        let live =
                            IamService::resolve_live_principal_tx(tx, &actor_clone).await?;
                        if !live.has_permission("requests.create")
                            && !live.has_permission("requests.manage")
                        {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'requests.create'".to_string(),
                            ));
                        }
                    } else {
                        let (_actor_ctx, target_principal) =
                            IamService::ensure_actor_can_manage_user_tx(
                                tx,
                                Some(actor_clone.user_id),
                                Some(&actor_clone.permissions),
                                actor_is_scoped_key,
                                target_user_id,
                                ManageUserOptions {
                                    required_any_perms: &["system.users", "requests.manage"],
                                    forbid_self: false,
                                },
                            )
                            .await?;
                        if let Some(ref cs) = config_store {
                            let live_actor =
                                IamService::resolve_live_principal_tx(tx, &actor_clone).await?;
                            RequestUserPrivilegeGuard::new(cs.clone())
                                .ensure_actor_can_manage_target_user_tx(
                                    tx,
                                    &live_actor,
                                    &target_principal,
                                )
                                .await?;
                        }
                    }
                    let (next_movies, next_tv) = Self::update_user_preferences_partial_tx(
                        tx,
                        target_user_id,
                        input.plex_auto_request_movies,
                        input.plex_auto_request_tv,
                    )
                    .await?;
                    let actor_uid = actor_clone.user_id.to_string();
                    record_audit_tx(
                        tx,
                        Some(&actor_uid),
                        "requests.preferences_updated",
                        Some("requests"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": target_user_id.to_string(),
                            "plex_auto_request_movies": next_movies,
                            "plex_auto_request_tv": next_tv,
                        })),
                    )
                    .await?;
                    Ok::<(bool, bool), CoreError>((next_movies, next_tv))
                })
            })
            .await?;

        Ok(UserRequestPreferencesView {
            plex_auto_request_movies: movies,
            plex_auto_request_tv: tv,
        })
    }

    /// Partially updates a user's Plex auto-request preferences inside an existing transaction
    /// (reused by `requests::policy::user_policies` for atomic combined policy updates).
    pub(crate) async fn update_user_preferences_partial_tx(
        tx: &DatabaseTransaction,
        user_id: UserId,
        plex_auto_request_movies: Option<bool>,
        plex_auto_request_tv: Option<bool>,
    ) -> Result<(bool, bool), CoreError> {
        let existing = user_watchlist_preferences::Entity::find_by_id(user_id.to_string())
            .one(tx)
            .await?;
        let cur_movies = existing.as_ref().is_some_and(|r| r.plex_auto_request_movies);
        let cur_tv = existing.as_ref().is_some_and(|r| r.plex_auto_request_tv);
        let next_movies = plex_auto_request_movies.unwrap_or(cur_movies);
        let next_tv = plex_auto_request_tv.unwrap_or(cur_tv);
        Self::set_user_preferences_tx(tx, user_id, next_movies, next_tv).await?;
        Ok((next_movies, next_tv))
    }

    /// Updates a user's Plex auto-request preferences in `user_watchlist_preferences`.
    pub async fn put_user_preferences(
        &self,
        user_id: UserId,
        input: UpdateUserRequestPreferencesInput,
    ) -> Result<UserRequestPreferencesView, CoreError> {
        let (movies, tv) = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if !IamService::user_exists_conn(tx, user_id).await? {
                        return Err(CoreError::NotFound(format!("User {user_id} not found")));
                    }
                    Self::update_user_preferences_partial_tx(
                        tx,
                        user_id,
                        input.plex_auto_request_movies,
                        input.plex_auto_request_tv,
                    )
                    .await
                })
            })
            .await?;

        Ok(UserRequestPreferencesView {
            plex_auto_request_movies: movies,
            plex_auto_request_tv: tv,
        })
    }

    /// Transactional upsert/delete helper for `user_watchlist_preferences` (reused by `invites`
    /// during invite redemption so invites never touch `user_watchlist_preferences` directly).
    pub(crate) async fn set_user_preferences_tx(
        tx: &DatabaseTransaction,
        user_id: UserId,
        plex_auto_request_movies: bool,
        plex_auto_request_tv: bool,
    ) -> Result<(), CoreError> {
        let uid_str = user_id.to_string();
        let existing = user_watchlist_preferences::Entity::find_by_id(&uid_str)
            .one(tx)
            .await?;
        if !plex_auto_request_movies && !plex_auto_request_tv {
            if existing.is_some() {
                user_watchlist_preferences::Entity::delete_by_id(&uid_str)
                    .exec(tx)
                    .await?;
            }
            return Ok(());
        }
        let now = Utc::now().fixed_offset();
        match existing {
            Some(row) => {
                let mut am: user_watchlist_preferences::ActiveModel = row.into();
                am.plex_auto_request_movies = Set(plex_auto_request_movies);
                am.plex_auto_request_tv = Set(plex_auto_request_tv);
                am.updated_at = Set(now);
                am.update(tx).await?;
            }
            None => {
                user_watchlist_preferences::ActiveModel {
                    user_id: Set(uid_str),
                    plex_auto_request_movies: Set(plex_auto_request_movies),
                    plex_auto_request_tv: Set(plex_auto_request_tv),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;
            }
        }
        Ok(())
    }
}

//! Request settings persistence (`requests.settings`) and policy module re-exports.
//!
//! Owns `CONFIG_KEY_REQUESTS_SETTINGS` and transactional read-modify-write for global request
//! settings via `ConfigStore`. Does *not* own role/user policy CRUD (`role_policies`,
//! `user_policies`) or policy evaluation/anti-escalation math (`evaluation`).
//! Invariants: `update_settings` serializes RMW under an advisory lock and invalidates cache
//! only after `write_tx` commits.

mod evaluation;
mod role_policies;
mod user_policies;

pub use evaluation::RequestUserPrivilegeGuard;
pub(crate) use evaluation::{
    compute_user_quota_conn, ensure_actor_can_grant_policy_privileges,
    ensure_actor_can_grant_request_policy_conn, is_unrestricted_manager,
    profile_matches_media_type, resolve_principal_profile_grants_conn,
    validate_and_dedup_user_overrides, validate_quota_override,
};
pub(crate) use role_policies::role_quota_to_spec;
pub(crate) use user_policies::user_quota_to_spec;

use marquee_db::acquire_tx_advisory_locks;
use marquee_domain::QuotaOverrideSpec;

use super::RequestService;
use super::types::{RequestSettings, UpdateRequestSettingsInput};
use crate::error::CoreError;

pub const CONFIG_KEY_REQUESTS_SETTINGS: &str = "requests.settings";

impl RequestService {
    pub async fn get_settings(&self) -> Result<RequestSettings, CoreError> {
        Ok(self
            .config_store
            .get_json::<RequestSettings>(CONFIG_KEY_REQUESTS_SETTINGS)
            .await?
            .map(|(_, cfg)| cfg)
            .unwrap_or_default())
    }

    /// Updates global request settings atomically under a PG advisory lock so concurrent
    /// partial updates never clobber one another, then invalidates `ConfigStore`'s cache.
    pub async fn update_settings(
        &self,
        input: UpdateRequestSettingsInput,
    ) -> Result<RequestSettings, CoreError> {
        validate_quota_override(&QuotaOverrideSpec {
            movie_limit: input.movie_limit,
            movie_window_days: input.movie_window_days,
            tv_limit: input.tv_limit,
            tv_window_days: input.tv_window_days,
        })?;

        let store = self.config_store.clone();
        let next = self
            .db
            .write_tx(|tx| {
                let store = store.clone();
                let input = input.clone();
                Box::pin(async move {
                    let lock_key = format!("setting:{CONFIG_KEY_REQUESTS_SETTINGS}");
                    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let mut current = store
                        .get_json_tx::<RequestSettings>(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                        .await?
                        .unwrap_or_default();
                    if let Some(v) = input.enabled {
                        current.enabled = v;
                    }
                    if let Some(v) = input.movie_limit {
                        current.movie_limit = v;
                    }
                    if let Some(v) = input.movie_window_days {
                        current.movie_window_days = v;
                    }
                    if let Some(v) = input.tv_limit {
                        current.tv_limit = v;
                    }
                    if let Some(v) = input.tv_window_days {
                        current.tv_window_days = v;
                    }
                    if let Some(v) = input.tv_quota_mode {
                        current.tv_quota_mode = v;
                    }
                    if let Some(v) = input.allow_requester_note {
                        current.allow_requester_note = v;
                    }
                    if let Some(v) = input.auto_search_on_approve {
                        current.auto_search_on_approve = v;
                    }
                    store
                        .upsert_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS, &current, 1)
                        .await?;
                    Ok::<RequestSettings, CoreError>(current)
                })
            })
            .await?;

        self.config_store
            .invalidate_key(CONFIG_KEY_REQUESTS_SETTINGS)
            .await;

        Ok(next)
    }
}

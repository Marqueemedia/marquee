//! Request settings persistence (`requests.settings`) and policy module re-exports.
//!
//! Owns `CONFIG_KEY_REQUESTS_SETTINGS` and transactional read-modify-write for global request
//! settings via `ConfigStore`. Does *not* own role/user policy CRUD (`role_policies`,
//! `user_policies`), policy evaluation math (`evaluation`), or `UserPrivilegeGuard`
//! (`privilege_guard`).
//! Invariants: `update_settings` / `update_settings_for_actor` serialize RMW under an advisory
//! lock, enforce quota anti-escalation for non-Admins, and invalidate cache only after commit.

mod evaluation;
mod privilege_guard;
mod role_policies;
mod user_policies;

pub use privilege_guard::RequestUserPrivilegeGuard;
pub(crate) use evaluation::{
    compute_effective_quota_limits_conn, compute_user_quota_conn,
    ensure_actor_can_grant_policy_privileges, ensure_actor_can_grant_request_policy_conn,
    ensure_quota_limits_within_actor, is_unlimited_quota, is_unrestricted_manager,
    profile_matches_media_type, resolve_principal_profile_grants_conn,
    validate_and_dedup_user_overrides, validate_quota_override,
};
pub(crate) use role_policies::role_quota_to_spec;
pub(crate) use user_policies::user_quota_to_spec;

use marquee_db::acquire_tx_advisory_locks;
use marquee_domain::{QuotaOverrideSpec, TvQuotaMode, resolve_effective_quotas};

use super::RequestService;
use super::types::{RequestSettings, UpdateRequestSettingsInput};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::iam::IamService;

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
        self.update_settings_inner(None, input).await
    }

    /// Updates global request settings on behalf of `actor`, reloading live permissions inside
    /// `write_tx` and preventing non-Admin `system.settings` holders from widening global quotas
    /// above their own effective cap or to unlimited (`0`).
    pub async fn update_settings_for_actor(
        &self,
        actor: &AuthPrincipal,
        input: UpdateRequestSettingsInput,
    ) -> Result<RequestSettings, CoreError> {
        actor.require_session()?;
        self.update_settings_inner(Some(actor), input).await
    }

    async fn update_settings_inner(
        &self,
        actor: Option<&AuthPrincipal>,
        input: UpdateRequestSettingsInput,
    ) -> Result<RequestSettings, CoreError> {
        validate_quota_override(&QuotaOverrideSpec {
            movie_limit: input.movie_limit,
            movie_window_days: input.movie_window_days,
            tv_limit: input.tv_limit,
            tv_window_days: input.tv_window_days,
        })?;

        let actor_clone = actor.cloned();
        let store = self.config_store.clone();
        let next = self
            .db
            .write_tx_retry(|tx| {
                let store = store.clone();
                let input = input.clone();
                let actor_clone = actor_clone.clone();
                Box::pin(async move {
                    let lock_key = format!("setting:{CONFIG_KEY_REQUESTS_SETTINGS}");
                    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let mut current = store
                        .get_json_tx::<RequestSettings>(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                        .await?
                        .unwrap_or_default();
                    let prev_snapshot = current.clone();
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

                    if let Some(ref actor_p) = actor_clone {
                        let live_actor = IamService::resolve_live_principal_tx(tx, actor_p).await?;
                        live_actor.require_permission("system.settings")?;
                        let quota_changed = current.movie_limit != prev_snapshot.movie_limit
                            || current.movie_window_days != prev_snapshot.movie_window_days
                            || current.tv_limit != prev_snapshot.tv_limit
                            || current.tv_window_days != prev_snapshot.tv_window_days
                            || current.tv_quota_mode != prev_snapshot.tv_quota_mode;
                        if quota_changed && !live_actor.is_effective_admin() {
                            if !live_actor.has_permission("requests.manage") {
                                return Err(CoreError::Forbidden(
                                    "Changing global request quotas requires Admin or 'requests.manage' permission"
                                        .to_string(),
                                ));
                            }
                            if !is_unlimited_quota(&live_actor) {
                                if prev_snapshot.tv_quota_mode == TvQuotaMode::Season
                                    && current.tv_quota_mode == TvQuotaMode::Series
                                {
                                    return Err(CoreError::Forbidden(
                                        "Switching tv_quota_mode from 'season' to 'series' requires Admin or 'requests.unlimited' permission"
                                            .to_string(),
                                    ));
                                }
                                let actor_limits = compute_effective_quota_limits_conn(
                                    tx,
                                    &live_actor,
                                    &prev_snapshot,
                                )
                                .await?;
                                let next_limits = resolve_effective_quotas(
                                    false,
                                    current.quota_defaults(),
                                    &[],
                                    None,
                                );
                                ensure_quota_limits_within_actor(
                                    next_limits,
                                    actor_limits,
                                    "configure",
                                )?;
                            }
                        }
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

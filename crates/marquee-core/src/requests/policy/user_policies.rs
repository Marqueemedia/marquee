//! Per-user request profile overrides, quota overrides, and live quota usage CRUD.
//!
//! Owns `list_user_policies`, `get_user_policy`, `put_user_policy_for_actor`, `get_user_quota`,
//! and transactional `apply_user_policy_tx` (reused by `invites::redeem`).
//! Does *not* own role defaults (`role_policies`) or policy evaluation math (`evaluation`).
//! Invariants: requires an interactive session, serializes writes under PG advisory lock
//! `marquee:req:policy:user:{user_id}`, updates optional watchlist auto-request toggles atomically
//! in the same `write_tx`, and writes `audit_logs` transactionally.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::{DateTime, Duration, FixedOffset, Utc};
use marquee_db::acquire_tx_advisory_locks;
use marquee_db::entities::{
    media_requests, role_request_quotas, user_request_profile_grants, user_request_quotas,
};
use marquee_domain::{
    MediaType, PermissionEffect, QualityProfileId, QuotaOverrideSpec, RequestStatus, RoleId,
    TvQuotaMode, UserId, UserProfileGrantOverrideSpec, resolve_effective_quotas,
};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::json;

use super::super::RequestService;
use super::super::types::{UpdateUserRequestPolicyInput, UserQuotaStatus, UserRequestPolicyView};
use super::evaluation::{
    compute_quota_usage_from_recent, compute_user_quota_conn,
    ensure_actor_can_grant_policy_privileges, is_unlimited_quota, load_request_season_counts,
    validate_and_dedup_user_overrides, validate_quota_override,
};
use super::privilege_guard::RequestUserPrivilegeGuard;
use super::role_quota_to_spec;
use crate::auth::{AuditContext, AuthMethod, AuthPrincipal, record_audit_tx};
use crate::error::CoreError;
use crate::external_auth::ExternalAuthService;
use crate::hooks::UserPrivilegeGuard;
use crate::iam::{IamService, ManageUserOptions};
use crate::watchlist::WatchlistService;

pub(crate) fn user_quota_to_spec(q: &user_request_quotas::Model) -> QuotaOverrideSpec {
    QuotaOverrideSpec {
        movie_limit: q.movie_limit,
        movie_window_days: q.movie_window_days,
        tv_limit: q.tv_limit,
        tv_window_days: q.tv_window_days,
    }
}

impl RequestService {
    /// Lists all users with their per-user request overrides, auth providers, and live rolling
    /// quota usage using O(1) batched `ReadDb` queries via Core `IamService` and `ExternalAuthService`.
    pub async fn list_user_policies(&self) -> Result<Vec<UserRequestPolicyView>, CoreError> {
        let conn = self.db.read().conn();
        let req_settings = self.get_settings().await?;
        let now = Utc::now();

        let all_users = IamService::batch_user_rbac_summaries_conn(conn).await?;
        if all_users.is_empty() {
            return Ok(Vec::new());
        }

        let mut provider_summaries =
            ExternalAuthService::batch_login_provider_summaries_conn(conn).await?;
        let all_overrides = user_request_profile_grants::Entity::find()
            .order_by_asc(user_request_profile_grants::Column::MediaType)
            .order_by_asc(user_request_profile_grants::Column::QualityProfileId)
            .all(conn)
            .await?;
        let all_role_quotas: HashMap<i64, QuotaOverrideSpec> = role_request_quotas::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|q| (q.role_id, role_quota_to_spec(&q)))
            .collect();
        let all_quotas: HashMap<String, user_request_quotas::Model> =
            user_request_quotas::Entity::find()
                .all(conn)
                .await?
                .into_iter()
                .map(|q| (q.user_id.clone(), q))
                .collect();

        let mut ov_by_user: HashMap<String, Vec<UserProfileGrantOverrideSpec>> = HashMap::new();
        for ov in all_overrides {
            if let (Ok(mt), Ok(effect)) = (
                MediaType::from_str(&ov.media_type),
                PermissionEffect::from_str(&ov.effect),
            ) {
                ov_by_user
                    .entry(ov.user_id)
                    .or_default()
                    .push(UserProfileGrantOverrideSpec {
                        media_type: mt,
                        quality_profile_id: QualityProfileId::new(ov.quality_profile_id),
                        effect,
                        auto_approve: ov.auto_approve,
                    });
            }
        }

        let mut max_window_days = req_settings
            .movie_window_days
            .max(req_settings.tv_window_days);
        for rq in all_role_quotas.values() {
            if let Some(d) = rq.movie_window_days {
                max_window_days = max_window_days.max(d);
            }
            if let Some(d) = rq.tv_window_days {
                max_window_days = max_window_days.max(d);
            }
        }
        for uq in all_quotas.values() {
            if let Some(d) = uq.movie_window_days {
                max_window_days = max_window_days.max(d);
            }
            if let Some(d) = uq.tv_window_days {
                max_window_days = max_window_days.max(d);
            }
        }
        let earliest_since = (now - Duration::days(i64::from(max_window_days))).fixed_offset();

        let all_recent_requests = media_requests::Entity::find()
            .filter(media_requests::Column::CreatedAt.gte(earliest_since))
            .order_by_asc(media_requests::Column::CreatedAt)
            .all(conn)
            .await?;

        let mut recent_by_user: HashMap<String, Vec<media_requests::Model>> = HashMap::new();
        let mut tv_req_ids: Vec<i64> = Vec::new();
        for req in all_recent_requests {
            let Ok(status) = RequestStatus::from_str(&req.status) else {
                continue;
            };
            if !status.counts_toward_quota() {
                continue;
            }
            if req_settings.tv_quota_mode == TvQuotaMode::Season
                && matches!(
                    MediaType::from_str(&req.media_type),
                    Ok(MediaType::Series | MediaType::Anime)
                )
            {
                tv_req_ids.push(req.id);
            }
            recent_by_user
                .entry(req.user_id.clone())
                .or_default()
                .push(req);
        }

        let season_counts = load_request_season_counts(conn, &tv_req_ids).await?;

        let mut views = Vec::with_capacity(all_users.len());
        for u in all_users {
            let uid_str = u.id.to_string();
            let user_role_quotas: Vec<QuotaOverrideSpec> = u
                .role_ids
                .iter()
                .filter_map(|rid| all_role_quotas.get(rid).copied())
                .collect();

            let principal = AuthPrincipal {
                user_id: u.id,
                username: u.username.clone(),
                email: u.email.clone(),
                roles: u.roles.clone(),
                permissions: u.effective_permissions,
                auth_method: AuthMethod::Session,
                api_key_id: None,
                session_token_hash: None,
                session_provider: None,
                session_subject: None,
                credential_expires_at: None,
                auth_epoch: 0,
            };

            let q = all_quotas.get(&uid_str);
            let user_quota_override = q.map(user_quota_to_spec);
            let unlimited_bypass = is_unlimited_quota(&principal);
            let effective = resolve_effective_quotas(
                unlimited_bypass,
                req_settings.quota_defaults(),
                if unlimited_bypass {
                    &[]
                } else {
                    &user_role_quotas
                },
                if unlimited_bypass {
                    None
                } else {
                    user_quota_override
                },
            );
            let user_recent = recent_by_user.remove(&uid_str).unwrap_or_default();
            let quota_usage = compute_quota_usage_from_recent(
                effective,
                &req_settings,
                &user_recent,
                &season_counts,
                now,
            );

            let id_summary = provider_summaries.remove(&uid_str).unwrap_or_default();
            let mut auth_providers = BTreeSet::new();
            if u.has_local_password {
                auth_providers.insert("local".to_string());
            }
            for p in id_summary.providers {
                auth_providers.insert(p);
            }

            views.push(UserRequestPolicyView {
                user_id: u.id,
                username: u.username,
                email: u.email,
                disabled: u.disabled,
                role_ids: u.role_ids.into_iter().map(RoleId::new).collect(),
                roles: u.roles,
                auth_providers: auth_providers.into_iter().collect(),
                plex_watchlist_connected: id_summary.plex_connected,
                plex_token_stale: id_summary.plex_token_stale,
                profile_overrides: ov_by_user.remove(&uid_str).unwrap_or_default(),
                quota_override: user_quota_override.unwrap_or_default(),
                quota_usage,
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
            });
        }
        Ok(views)
    }

    /// Reads a single user's request policy overrides and live rolling quota usage (`ReadDb`).
    pub async fn get_user_policy(&self, user_id: UserId) -> Result<UserRequestPolicyView, CoreError> {
        let conn = self.db.read().conn();
        let req_settings = self.get_settings().await?;
        let uid_str = user_id.to_string();
        let Some(u) = IamService::get_user_rbac_summary_conn(conn, user_id).await? else {
            return Err(CoreError::NotFound(format!("User {user_id} not found")));
        };

        let id_summary = ExternalAuthService::get_login_provider_summary_conn(conn, user_id).await?;
        let mut auth_providers = BTreeSet::new();
        if u.has_local_password {
            auth_providers.insert("local".to_string());
        }
        for p in id_summary.providers {
            auth_providers.insert(p);
        }

        let principal = AuthPrincipal {
            user_id,
            username: u.username.clone(),
            email: u.email.clone(),
            roles: u.roles.clone(),
            permissions: u.effective_permissions,
            auth_method: AuthMethod::Session,
            api_key_id: None,
            session_token_hash: None,
            session_provider: None,
            session_subject: None,
            credential_expires_at: None,
            auth_epoch: 0,
        };
        let quota_usage =
            compute_user_quota_conn(conn, &principal, &req_settings, Utc::now()).await?;

        let ov_rows = user_request_profile_grants::Entity::find()
            .filter(user_request_profile_grants::Column::UserId.eq(&uid_str))
            .order_by_asc(user_request_profile_grants::Column::MediaType)
            .order_by_asc(user_request_profile_grants::Column::QualityProfileId)
            .all(conn)
            .await?;
        let mut profile_overrides = Vec::with_capacity(ov_rows.len());
        for ov in ov_rows {
            if let (Ok(mt), Ok(effect)) = (
                MediaType::from_str(&ov.media_type),
                PermissionEffect::from_str(&ov.effect),
            ) {
                profile_overrides.push(UserProfileGrantOverrideSpec {
                    media_type: mt,
                    quality_profile_id: QualityProfileId::new(ov.quality_profile_id),
                    effect,
                    auto_approve: ov.auto_approve,
                });
            }
        }

        let q = user_request_quotas::Entity::find_by_id(&uid_str)
            .one(conn)
            .await?;

        Ok(UserRequestPolicyView {
            user_id,
            username: u.username,
            email: u.email,
            disabled: u.disabled,
            role_ids: u.role_ids.into_iter().map(RoleId::new).collect(),
            roles: u.roles,
            auth_providers: auth_providers.into_iter().collect(),
            plex_watchlist_connected: id_summary.plex_connected,
            plex_token_stale: id_summary.plex_token_stale,
            profile_overrides,
            quota_override: q.as_ref().map(user_quota_to_spec).unwrap_or_default(),
            quota_usage,
            plex_auto_request_movies: false,
            plex_auto_request_tv: false,
        })
    }

    /// Updates a user's request policy (and optional Plex auto-request preferences atomically)
    /// under interactive-session enforcement, live-DB anti-escalation, and transactional auditing.
    pub async fn put_user_policy_for_actor(
        &self,
        actor: &AuthPrincipal,
        user_id: UserId,
        input: UpdateUserRequestPolicyInput,
        audit: AuditContext,
    ) -> Result<UserRequestPolicyView, CoreError> {
        actor.require_session()?;
        if !actor.has_permission("system.users") && !actor.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "Missing required permission 'system.users' or 'requests.manage'".to_string(),
            ));
        }
        validate_quota_override(&input.quota_override)?;
        ensure_actor_can_grant_policy_privileges(
            actor,
            input.profile_overrides.iter().any(|ov| {
                ov.effect == PermissionEffect::Grant && ov.auto_approve == Some(true)
            }),
            input.quota_override.movie_limit == Some(0) || input.quota_override.tv_limit == Some(0),
        )?;

        let now = Utc::now().fixed_offset();
        let actor_clone = actor.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let config_store = self.config_store.clone();

        let wl_prefs = self
            .db
            .write_tx_retry(|tx| {
                let overrides = input.profile_overrides.clone();
                let quota = input.quota_override;
                let auto_movies = input.plex_auto_request_movies;
                let auto_tv = input.plex_auto_request_tv;
                let actor_clone = actor_clone.clone();
                let audit = audit.clone();
                let config_store = config_store.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:req:policy:user:{user_id}");
                    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let (_live_actor_ctx, target_principal) =
                        IamService::ensure_actor_can_manage_user_tx(
                            tx,
                            Some(actor_clone.user_id),
                            Some(&actor_clone.permissions),
                            actor_is_scoped_key,
                            user_id,
                            ManageUserOptions {
                                required_any_perms: &["system.users", "requests.manage"],
                                forbid_self: true,
                            },
                        )
                        .await?;
                    let live_actor =
                        IamService::resolve_live_principal_tx(tx, &actor_clone).await?;
                    let privilege_guard = RequestUserPrivilegeGuard::new(config_store.clone());
                    // Verify actor may manage target user's EXISTING effective request privileges.
                    privilege_guard
                        .ensure_actor_can_manage_target_user_tx(tx, &live_actor, &target_principal)
                        .await?;

                    let dedup_overrides = validate_and_dedup_user_overrides(tx, overrides).await?;
                    // Check explicit flag grants against live actor permissions before applying;
                    // post-write `ensure_actor_can_manage_target_user_tx` then validates the EXACT
                    // combined effective profile grants & 3-tier quotas across all target roles +
                    // new overrides + global defaults (rolling back `tx` on `Forbidden`).
                    ensure_actor_can_grant_policy_privileges(
                        &live_actor,
                        dedup_overrides
                            .iter()
                            .any(|o| o.effect == PermissionEffect::Grant && o.auto_approve == Some(true)),
                        quota.movie_limit == Some(0) || quota.tv_limit == Some(0),
                    )?;

                    Self::apply_user_policy_tx(tx, user_id, &dedup_overrides, quota, now).await?;
                    privilege_guard
                        .ensure_actor_can_manage_target_user_tx(tx, &live_actor, &target_principal)
                        .await?;

                    let wl_pair = if auto_movies.is_some() || auto_tv.is_some() {
                        Some(
                            WatchlistService::update_user_preferences_partial_tx(
                                tx,
                                user_id,
                                auto_movies,
                                auto_tv,
                            )
                            .await?,
                        )
                    } else {
                        None
                    };

                    let actor_uid = actor_clone.user_id.to_string();
                    record_audit_tx(
                        tx,
                        Some(&actor_uid),
                        "requests.user_policy_updated",
                        Some("requests"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": user_id.to_string(),
                            "username": target_principal.username,
                            "overrides_count": dedup_overrides.len(),
                            "profile_overrides": dedup_overrides,
                            "quota_override": quota,
                            "plex_auto_request_movies": auto_movies,
                            "plex_auto_request_tv": auto_tv,
                        })),
                    )
                    .await?;

                    Ok::<Option<(bool, bool)>, CoreError>(wl_pair)
                })
            })
            .await?;

        let mut view = self.get_user_policy(user_id).await?;
        if let Some((movies, tv)) = wl_prefs {
            view.plex_auto_request_movies = movies;
            view.plex_auto_request_tv = tv;
        }
        Ok(view)
    }

    /// Replaces a user's `user_request_profile_grants` and `user_request_quotas` inside `tx`.
    /// Reused by `invites::redeem` so invite acceptance delegates policy writes to `requests`.
    pub(crate) async fn apply_user_policy_tx(
        tx: &DatabaseTransaction,
        user_id: UserId,
        overrides: &[UserProfileGrantOverrideSpec],
        quota: QuotaOverrideSpec,
        now: DateTime<FixedOffset>,
    ) -> Result<(), CoreError> {
        let uid_str = user_id.to_string();
        let existing_grants = user_request_profile_grants::Entity::find()
            .filter(user_request_profile_grants::Column::UserId.eq(&uid_str))
            .all(tx)
            .await?;
        let existing_map: std::collections::BTreeMap<(String, i64), user_request_profile_grants::Model> =
            existing_grants
                .into_iter()
                .map(|g| ((g.media_type.clone(), g.quality_profile_id), g))
                .collect();
        let desired_map: std::collections::BTreeMap<(String, i64), (String, Option<bool>)> =
            overrides
                .iter()
                .map(|ov| {
                    (
                        (ov.media_type.as_str().to_string(), ov.quality_profile_id.as_i64()),
                        (ov.effect.as_str().to_string(), ov.auto_approve),
                    )
                })
                .collect();
        let removed_ids: Vec<i64> = existing_map
            .iter()
            .filter(|(k, _)| !desired_map.contains_key(*k))
            .map(|(_, m)| m.id)
            .collect();
        if !removed_ids.is_empty() {
            user_request_profile_grants::Entity::delete_many()
                .filter(user_request_profile_grants::Column::Id.is_in(removed_ids))
                .exec(tx)
                .await?;
        }
        for ((mt, pid), (effect, auto_approve)) in desired_map {
            if let Some(cur) = existing_map.get(&(mt.clone(), pid)) {
                if cur.effect != effect || cur.auto_approve != auto_approve {
                    let mut am: user_request_profile_grants::ActiveModel = cur.clone().into();
                    am.effect = Set(effect);
                    am.auto_approve = Set(auto_approve);
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                }
            } else {
                user_request_profile_grants::ActiveModel {
                    user_id: Set(uid_str.clone()),
                    media_type: Set(mt),
                    quality_profile_id: Set(pid),
                    effect: Set(effect),
                    auto_approve: Set(auto_approve),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
            }
        }

        if quota == QuotaOverrideSpec::default() {
            user_request_quotas::Entity::delete_by_id(&uid_str)
                .exec(tx)
                .await?;
        } else {
            let model = user_request_quotas::ActiveModel {
                user_id: Set(uid_str),
                movie_limit: Set(quota.movie_limit),
                movie_window_days: Set(quota.movie_window_days),
                tv_limit: Set(quota.tv_limit),
                tv_window_days: Set(quota.tv_window_days),
                updated_at: Set(now),
            };
            user_request_quotas::Entity::insert(model)
                .on_conflict(
                    OnConflict::column(user_request_quotas::Column::UserId)
                        .update_columns([
                            user_request_quotas::Column::MovieLimit,
                            user_request_quotas::Column::MovieWindowDays,
                            user_request_quotas::Column::TvLimit,
                            user_request_quotas::Column::TvWindowDays,
                            user_request_quotas::Column::UpdatedAt,
                        ])
                        .to_owned(),
                )
                .exec(tx)
                .await?;
        }
        Ok(())
    }

    /// Computes effective rolling-window quota usage for `principal` (`ReadDb` only).
    pub async fn get_user_quota(
        &self,
        principal: &AuthPrincipal,
    ) -> Result<UserQuotaStatus, CoreError> {
        let settings = self.get_settings().await?;
        compute_user_quota_conn(self.db.read().conn(), principal, &settings, Utc::now()).await
    }
}

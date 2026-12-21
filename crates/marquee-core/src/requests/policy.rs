//! Request policy, role/user profile grants, and rolling quota calculation.
//!
//! Owns effective profile grant resolution, rolling 7-day movie/TV quota computation, and
//! admin CRUD for role defaults and per-user overrides. Does *not* own request lifecycle
//! mutations (`requests::service`) or invite provisioning (`invites::service`).
//! Invariant: read helpers accept `&DatabaseConnection` (`ReadDb`) so both `GET` views and
//! write-tx pre-checks share identical precedence rules.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::{DateTime, Duration, Utc};
use marquee_db::entities::{
    media_request_seasons, media_requests, quality_profiles, role_permissions,
    role_request_profile_grants, role_request_quotas, roles, user_identities,
    user_permission_overrides, user_request_profile_grants, user_request_quotas, user_roles, users,
};
use marquee_domain::permissions::{
    PermissionOverride, RolePolicy, compute_effective_permissions, expand_role_permissions,
};
use marquee_domain::{
    EffectiveProfileGrant, EffectiveQuotaLimits, MAX_QUOTA_WINDOW_DAYS, MIN_QUOTA_WINDOW_DAYS,
    MediaType, PermissionEffect, QualityProfileId, QuotaOverrideSpec, RequestStatus, RoleId,
    RoleProfileGrantSpec, TvQuotaMode, UserId, UserProfileGrantOverrideSpec,
    resolve_effective_profile_grants, resolve_effective_quotas,
};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set,
};

use super::RequestService;
use super::types::{
    QuotaBucketUsage, RequestSettings, RoleRequestPolicyView, UpdateRequestSettingsInput,
    UpdateRoleRequestPolicyInput, UpdateUserRequestPolicyInput, UpdateUserRequestPreferencesInput,
    UserQuotaStatus, UserRequestPolicyView, UserRequestPreferencesView,
};
use crate::auth::{AuthMethod, AuthPrincipal};
use crate::error::CoreError;

pub const CONFIG_KEY_REQUESTS_SETTINGS: &str = "requests.settings";

const MIN_PLEX_SYNC_INTERVAL_SECS: i64 = 300;
const MAX_PLEX_SYNC_INTERVAL_SECS: i64 = 86_400;

pub(super) fn is_unrestricted_manager(principal: &AuthPrincipal) -> bool {
    principal.is_effective_admin()
        || (principal.has_permission("requests.manage")
            && principal.has_permission("library.manage"))
}

pub(super) fn is_unlimited_quota(principal: &AuthPrincipal) -> bool {
    principal.is_effective_admin() || principal.has_permission("requests.unlimited")
}

/// Anti-escalation guard shared across role policy updates, user policy updates, and invites:
/// a non-Admin actor may not grant auto-approve or unlimited quotas they do not themselves hold.
pub(crate) fn ensure_actor_can_grant_policy_privileges_from_parts(
    actor_is_admin: bool,
    actor_perms: &BTreeSet<String>,
    grants_auto_approve: bool,
    grants_unlimited_quota: bool,
) -> Result<(), CoreError> {
    if actor_is_admin {
        return Ok(());
    }
    if grants_auto_approve && !actor_perms.contains("requests.auto_approve") {
        return Err(CoreError::Forbidden(
            "Cannot grant auto-approve without 'requests.auto_approve' permission".to_string(),
        ));
    }
    if grants_unlimited_quota && !actor_perms.contains("requests.unlimited") {
        return Err(CoreError::Forbidden(
            "Cannot grant unlimited request quota without 'requests.unlimited' permission"
                .to_string(),
        ));
    }
    Ok(())
}

/// Anti-escalation guard shared across role policy updates, user policy updates, and invites:
/// a non-Admin actor may not grant auto-approve or unlimited quotas they do not themselves hold.
pub(crate) fn ensure_actor_can_grant_policy_privileges(
    actor: &AuthPrincipal,
    grants_auto_approve: bool,
    grants_unlimited_quota: bool,
) -> Result<(), CoreError> {
    ensure_actor_can_grant_policy_privileges_from_parts(
        actor.is_effective_admin(),
        &actor.permissions,
        grants_auto_approve,
        grants_unlimited_quota,
    )
}

pub(crate) fn validate_quota_override(spec: &QuotaOverrideSpec) -> Result<(), CoreError> {
    if let Some(lim) = spec.movie_limit
        && lim < 0
    {
        return Err(CoreError::validation(
            "movie_limit must be >= 0 (0 means unlimited)",
            Some("movie_limit"),
        ));
    }
    if let Some(days) = spec.movie_window_days
        && !(MIN_QUOTA_WINDOW_DAYS..=MAX_QUOTA_WINDOW_DAYS).contains(&days)
    {
        return Err(CoreError::validation(
            format!(
                "movie_window_days must be between {MIN_QUOTA_WINDOW_DAYS} and {MAX_QUOTA_WINDOW_DAYS}"
            ),
            Some("movie_window_days"),
        ));
    }
    if let Some(lim) = spec.tv_limit
        && lim < 0
    {
        return Err(CoreError::validation(
            "tv_limit must be >= 0 (0 means unlimited)",
            Some("tv_limit"),
        ));
    }
    if let Some(days) = spec.tv_window_days
        && !(MIN_QUOTA_WINDOW_DAYS..=MAX_QUOTA_WINDOW_DAYS).contains(&days)
    {
        return Err(CoreError::validation(
            format!(
                "tv_window_days must be between {MIN_QUOTA_WINDOW_DAYS} and {MAX_QUOTA_WINDOW_DAYS}"
            ),
            Some("tv_window_days"),
        ));
    }
    Ok(())
}

pub(crate) async fn sync_plex_watchlist_schedule(
    db: &marquee_db::DbPools,
    enabled: bool,
    interval_secs: i64,
) -> Result<(), CoreError> {
    let clamped = interval_secs.clamp(MIN_PLEX_SYNC_INTERVAL_SECS, MAX_PLEX_SYNC_INTERVAL_SECS);
    let clamped_i32 = clamped as i32;
    let max_next_run = (Utc::now() + Duration::seconds(clamped)).fixed_offset();
    db.write_tx(|tx| {
        Box::pin(async move {
            if let Some(row) = marquee_db::entities::job_schedules::Entity::find_by_id(
                crate::watchlist::JOB_PLEX_WATCHLIST_SYNC,
            )
            .one(tx)
            .await?
            {
                let clamped_next = row.next_run_at.min(max_next_run);
                let mut active: marquee_db::entities::job_schedules::ActiveModel = row.into();
                active.enabled = Set(enabled);
                active.interval_secs = Set(clamped_i32);
                active.next_run_at = Set(clamped_next);
                active.update(tx).await?;
            }
            Ok::<(), CoreError>(())
        })
    })
    .await
}

impl RequestService {
    pub async fn get_settings(&self) -> Result<RequestSettings, CoreError> {
        Ok(self
            .config_store
            .get_json::<RequestSettings>(CONFIG_KEY_REQUESTS_SETTINGS)
            .await?
            .map(|(_, cfg)| cfg)
            .unwrap_or_default())
    }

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
        if let Some(v) = input.plex_watchlist_sync_interval_secs
            && !(MIN_PLEX_SYNC_INTERVAL_SECS..=MAX_PLEX_SYNC_INTERVAL_SECS).contains(&v)
        {
            return Err(CoreError::validation(
                format!(
                    "plex_watchlist_sync_interval_secs must be between {MIN_PLEX_SYNC_INTERVAL_SECS} and {MAX_PLEX_SYNC_INTERVAL_SECS}"
                ),
                Some("plex_watchlist_sync_interval_secs"),
            ));
        }

        let mut current = self.get_settings().await?;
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
        if let Some(v) = input.plex_watchlist_sync_enabled {
            current.plex_watchlist_sync_enabled = v;
        }
        if let Some(v) = input.plex_watchlist_sync_interval_secs {
            current.plex_watchlist_sync_interval_secs = v;
        }

        self.config_store
            .set_json(CONFIG_KEY_REQUESTS_SETTINGS, &current, 1)
            .await?;

        // Keep the scheduled `plex_watchlist_sync` job aligned with the global setting.
        if input.plex_watchlist_sync_enabled.is_some()
            || input.plex_watchlist_sync_interval_secs.is_some()
        {
            sync_plex_watchlist_schedule(
                &self.db,
                current.plex_watchlist_sync_enabled,
                current.plex_watchlist_sync_interval_secs,
            )
            .await?;
        }
        Ok(current)
    }

    /// Lists all roles together with their request profile grants and quota defaults (`ReadDb`).
    pub async fn list_role_policies(&self) -> Result<Vec<RoleRequestPolicyView>, CoreError> {
        let conn = self.db.read().conn();
        let all_roles = roles::Entity::find()
            .order_by_asc(roles::Column::Id)
            .all(conn)
            .await?;
        let all_perms = role_permissions::Entity::find().all(conn).await?;
        let all_grants = role_request_profile_grants::Entity::find()
            .order_by_asc(role_request_profile_grants::Column::MediaType)
            .order_by_asc(role_request_profile_grants::Column::QualityProfileId)
            .all(conn)
            .await?;
        let all_quotas = role_request_quotas::Entity::find().all(conn).await?;

        let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
        for p in all_perms {
            perms_by_role.entry(p.role_id).or_default().push(p.permission);
        }
        for perms in perms_by_role.values_mut() {
            perms.sort();
        }

        let mut grants_by_role: HashMap<i64, Vec<RoleProfileGrantSpec>> = HashMap::new();
        for g in all_grants {
            if let Ok(mt) = MediaType::from_str(&g.media_type) {
                grants_by_role
                    .entry(g.role_id)
                    .or_default()
                    .push(RoleProfileGrantSpec {
                        media_type: mt,
                        quality_profile_id: QualityProfileId::new(g.quality_profile_id),
                        auto_approve: g.auto_approve,
                    });
            }
        }

        let quotas_by_role: HashMap<i64, QuotaOverrideSpec> = all_quotas
            .into_iter()
            .map(|q| (q.role_id, role_quota_to_spec(&q)))
            .collect();

        Ok(all_roles
            .into_iter()
            .map(|r| RoleRequestPolicyView {
                role_id: RoleId::new(r.id),
                role_name: r.name,
                is_system: r.is_system,
                permissions: perms_by_role.remove(&r.id).unwrap_or_default(),
                profile_grants: grants_by_role.remove(&r.id).unwrap_or_default(),
                quota: quotas_by_role.get(&r.id).copied().unwrap_or_default(),
            })
            .collect())
    }

    pub async fn get_role_policy(&self, role_id: RoleId) -> Result<RoleRequestPolicyView, CoreError> {
        let conn = self.db.read().conn();
        let Some(role) = roles::Entity::find_by_id(role_id.as_i64()).one(conn).await? else {
            return Err(CoreError::NotFound(format!(
                "Role {} not found",
                role_id.as_i64()
            )));
        };
        let mut permissions: Vec<String> = role_permissions::Entity::find()
            .filter(role_permissions::Column::RoleId.eq(role.id))
            .all(conn)
            .await?
            .into_iter()
            .map(|p| p.permission)
            .collect();
        permissions.sort();

        let grants = role_request_profile_grants::Entity::find()
            .filter(role_request_profile_grants::Column::RoleId.eq(role.id))
            .order_by_asc(role_request_profile_grants::Column::MediaType)
            .order_by_asc(role_request_profile_grants::Column::QualityProfileId)
            .all(conn)
            .await?;
        let mut profile_grants = Vec::with_capacity(grants.len());
        for g in grants {
            if let Ok(mt) = MediaType::from_str(&g.media_type) {
                profile_grants.push(RoleProfileGrantSpec {
                    media_type: mt,
                    quality_profile_id: QualityProfileId::new(g.quality_profile_id),
                    auto_approve: g.auto_approve,
                });
            }
        }

        let quota = role_request_quotas::Entity::find_by_id(role.id)
            .one(conn)
            .await?
            .map(|q| role_quota_to_spec(&q))
            .unwrap_or_default();

        Ok(RoleRequestPolicyView {
            role_id: RoleId::new(role.id),
            role_name: role.name,
            is_system: role.is_system,
            permissions,
            profile_grants,
            quota,
        })
    }

    pub async fn put_role_policy(
        &self,
        role_id: RoleId,
        input: UpdateRoleRequestPolicyInput,
    ) -> Result<RoleRequestPolicyView, CoreError> {
        self.put_role_policy_inner(None, role_id, input).await
    }

    pub async fn put_role_policy_for_actor(
        &self,
        actor: &AuthPrincipal,
        role_id: RoleId,
        input: UpdateRoleRequestPolicyInput,
    ) -> Result<RoleRequestPolicyView, CoreError> {
        if !actor.has_permission("system.users") && !actor.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "Missing required permission 'system.users' or 'requests.manage'".to_string(),
            ));
        }
        self.put_role_policy_inner(Some(actor), role_id, input).await
    }

    async fn put_role_policy_inner(
        &self,
        actor: Option<&AuthPrincipal>,
        role_id: RoleId,
        input: UpdateRoleRequestPolicyInput,
    ) -> Result<RoleRequestPolicyView, CoreError> {
        validate_quota_override(&input.quota)?;
        if let Some(actor) = actor {
            ensure_actor_can_grant_policy_privileges(
                actor,
                input
                    .profile_grants
                    .iter()
                    .any(|g| g.auto_approve == Some(true)),
                input.quota.movie_limit == Some(0) || input.quota.tv_limit == Some(0),
            )?;
        }
        let now = Utc::now().fixed_offset();
        let actor_clone = actor.cloned();

        self.db
            .write_tx(|tx| {
                let grants = input.profile_grants.clone();
                let quota = input.quota;
                let actor_clone = actor_clone.clone();
                Box::pin(async move {
                    let Some(role) = roles::Entity::find_by_id(role_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Role {} not found",
                            role_id.as_i64()
                        )));
                    };

                    if let Some(ref actor) = actor_clone {
                        let live_actor = crate::iam::users::resolve_actor_context_tx(
                            tx,
                            Some(actor.user_id),
                            Some(&actor.permissions),
                        )
                        .await?
                        .ok_or_else(|| {
                            CoreError::Forbidden("Acting user does not exist".to_string())
                        })?;
                        if !live_actor.permissions.contains("system.users")
                            && !live_actor.permissions.contains("requests.manage")
                        {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users' or 'requests.manage'"
                                    .to_string(),
                            ));
                        }
                        ensure_actor_can_grant_policy_privileges_from_parts(
                            live_actor.is_effective_admin,
                            &live_actor.permissions,
                            grants.iter().any(|g| g.auto_approve == Some(true)),
                            quota.movie_limit == Some(0) || quota.tv_limit == Some(0),
                        )?;
                        if !live_actor.is_effective_admin {
                            if role.is_system {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can modify request policies for system roles"
                                        .to_string(),
                                ));
                            }
                            let actor_holds_role = user_roles::Entity::find()
                                .filter(user_roles::Column::UserId.eq(actor.user_id.to_string()))
                                .filter(user_roles::Column::RoleId.eq(role.id))
                                .one(tx)
                                .await?
                                .is_some();
                            if actor_holds_role {
                                return Err(CoreError::Forbidden(
                                    "Cannot modify request policy for a role you hold".to_string(),
                                ));
                            }
                            let role_perm_rows: Vec<String> = role_permissions::Entity::find()
                                .filter(role_permissions::Column::RoleId.eq(role.id))
                                .all(tx)
                                .await?
                                .into_iter()
                                .map(|rp| rp.permission)
                                .collect();
                            let expanded = expand_role_permissions(&RolePolicy {
                                name: role.name.clone(),
                                is_system: role.is_system,
                                permissions: role_perm_rows,
                            });
                            crate::iam::users::ensure_perms_subset(
                                &live_actor.permissions,
                                &expanded,
                                "Cannot modify request policy for a role holding permissions you do not hold",
                            )?;
                        }
                    }

                    let dedup_grants = validate_and_dedup_role_grants(tx, grants).await?;

                    role_request_profile_grants::Entity::delete_many()
                        .filter(role_request_profile_grants::Column::RoleId.eq(role_id.as_i64()))
                        .exec(tx)
                        .await?;

                    for g in dedup_grants {
                        role_request_profile_grants::ActiveModel {
                            role_id: Set(role_id.as_i64()),
                            media_type: Set(g.media_type.as_str().to_string()),
                            quality_profile_id: Set(g.quality_profile_id.as_i64()),
                            auto_approve: Set(g.auto_approve),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }

                    if quota == QuotaOverrideSpec::default() {
                        role_request_quotas::Entity::delete_by_id(role_id.as_i64())
                            .exec(tx)
                            .await?;
                    } else {
                        let model = role_request_quotas::ActiveModel {
                            role_id: Set(role_id.as_i64()),
                            movie_limit: Set(quota.movie_limit),
                            movie_window_days: Set(quota.movie_window_days),
                            tv_limit: Set(quota.tv_limit),
                            tv_window_days: Set(quota.tv_window_days),
                            updated_at: Set(now),
                        };
                        role_request_quotas::Entity::insert(model)
                            .on_conflict(
                                OnConflict::column(role_request_quotas::Column::RoleId)
                                    .update_columns([
                                        role_request_quotas::Column::MovieLimit,
                                        role_request_quotas::Column::MovieWindowDays,
                                        role_request_quotas::Column::TvLimit,
                                        role_request_quotas::Column::TvWindowDays,
                                        role_request_quotas::Column::UpdatedAt,
                                    ])
                                    .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                    }

                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.get_role_policy(role_id).await
    }

    /// Lists all users with their per-user request overrides, auth providers, and live rolling
    /// quota usage using O(1) batched `ReadDb` queries (no N+1 per-user queries).
    pub async fn list_user_policies(&self) -> Result<Vec<UserRequestPolicyView>, CoreError> {
        let conn = self.db.read().conn();
        let req_settings = self.get_settings().await?;
        let now = Utc::now();

        let all_users = users::Entity::find()
            .order_by_asc(users::Column::Username)
            .all(conn)
            .await?;
        if all_users.is_empty() {
            return Ok(Vec::new());
        }

        let all_roles: HashMap<i64, roles::Model> = roles::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
        let all_role_perms = role_permissions::Entity::find().all(conn).await?;
        let all_user_roles = user_roles::Entity::find().all(conn).await?;
        let all_perm_overrides = user_permission_overrides::Entity::find()
            .order_by_asc(user_permission_overrides::Column::Permission)
            .all(conn)
            .await?;
        let all_identities = user_identities::Entity::find().all(conn).await?;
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

        let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
        for rp in all_role_perms {
            perms_by_role
                .entry(rp.role_id)
                .or_default()
                .push(rp.permission);
        }

        let mut role_ids_by_user: HashMap<String, Vec<i64>> = HashMap::new();
        for link in all_user_roles {
            if all_roles.contains_key(&link.role_id) {
                role_ids_by_user
                    .entry(link.user_id)
                    .or_default()
                    .push(link.role_id);
            }
        }
        for list in role_ids_by_user.values_mut() {
            list.sort_unstable();
            list.dedup();
        }

        let mut perm_ov_by_user: HashMap<String, Vec<PermissionOverride>> = HashMap::new();
        for ov in all_perm_overrides {
            if let Ok(effect) = ov.effect.parse::<PermissionEffect>() {
                perm_ov_by_user
                    .entry(ov.user_id)
                    .or_default()
                    .push(PermissionOverride {
                        permission: ov.permission,
                        effect,
                    });
            }
        }

        let mut idents_by_user: HashMap<String, Vec<user_identities::Model>> = HashMap::new();
        for ident in all_identities {
            idents_by_user
                .entry(ident.user_id.clone())
                .or_default()
                .push(ident);
        }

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

        // Compute max quota window across global/role/user overrides so we load recent requests once.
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
            let Ok(user_id) = u.id.parse::<UserId>() else {
                continue;
            };
            let user_role_ids = role_ids_by_user.remove(&u.id).unwrap_or_default();
            let mut role_names = Vec::with_capacity(user_role_ids.len());
            let mut role_policies = Vec::with_capacity(user_role_ids.len());
            let mut user_role_quotas = Vec::new();
            for &rid in &user_role_ids {
                if let Some(r) = all_roles.get(&rid) {
                    role_names.push(r.name.clone());
                    role_policies.push(RolePolicy {
                        name: r.name.clone(),
                        is_system: r.is_system,
                        permissions: perms_by_role.get(&rid).cloned().unwrap_or_default(),
                    });
                }
                if let Some(rq) = all_role_quotas.get(&rid) {
                    user_role_quotas.push(*rq);
                }
            }
            role_names.sort();

            let perm_overrides = perm_ov_by_user.remove(&u.id).unwrap_or_default();
            let permissions = compute_effective_permissions(&role_policies, &perm_overrides);
            let principal = AuthPrincipal {
                user_id,
                username: u.username.clone(),
                email: u.email.clone(),
                roles: role_names.clone(),
                permissions,
                auth_method: AuthMethod::Session,
                api_key_id: None,
                session_token_hash: None,
                session_provider: None,
                session_subject: None,
            };

            let q = all_quotas.get(&u.id);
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
            let user_recent = recent_by_user.remove(&u.id).unwrap_or_default();
            let quota_usage = compute_quota_usage_from_recent(
                effective,
                &req_settings,
                &user_recent,
                &season_counts,
                now,
            );

            let user_idents = idents_by_user.remove(&u.id).unwrap_or_default();
            let (auth_providers, plex_watchlist_connected, plex_token_stale) =
                summarize_user_auth_providers(u.password_hash.as_deref(), &user_idents);

            views.push(UserRequestPolicyView {
                user_id,
                username: u.username,
                email: u.email,
                disabled: u.disabled,
                role_ids: user_role_ids.into_iter().map(RoleId::new).collect(),
                roles: role_names,
                auth_providers,
                plex_watchlist_connected,
                plex_token_stale,
                profile_overrides: ov_by_user.remove(&u.id).unwrap_or_default(),
                quota_override: user_quota_override.unwrap_or_default(),
                quota_usage,
                plex_auto_request_movies: q.map(|r| r.plex_auto_request_movies).unwrap_or(false),
                plex_auto_request_tv: q.map(|r| r.plex_auto_request_tv).unwrap_or(false),
            });
        }
        Ok(views)
    }

    pub async fn get_user_policy(&self, user_id: UserId) -> Result<UserRequestPolicyView, CoreError> {
        let conn = self.db.read().conn();
        let req_settings = self.get_settings().await?;
        let uid_str = user_id.to_string();
        let Some(user) = users::Entity::find_by_id(&uid_str).one(conn).await? else {
            return Err(CoreError::NotFound(format!("User {user_id} not found")));
        };

        let mut role_ids_raw: Vec<i64> = user_roles::Entity::find()
            .filter(user_roles::Column::UserId.eq(&uid_str))
            .all(conn)
            .await?
            .into_iter()
            .map(|l| l.role_id)
            .collect();
        role_ids_raw.sort_unstable();
        role_ids_raw.dedup();
        let role_ids: Vec<RoleId> = role_ids_raw.iter().copied().map(RoleId::new).collect();
        let mut role_names = if role_ids_raw.is_empty() {
            Vec::new()
        } else {
            roles::Entity::find()
                .filter(roles::Column::Id.is_in(role_ids_raw))
                .all(conn)
                .await?
                .into_iter()
                .map(|r| r.name)
                .collect()
        };
        role_names.sort();

        let idents = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(&uid_str))
            .all(conn)
            .await?;
        let (auth_providers, plex_watchlist_connected, plex_token_stale) =
            summarize_user_auth_providers(user.password_hash.as_deref(), &idents);

        let quota_usage = match crate::auth::load_principal_conn(conn, &user).await {
            Ok(principal) => {
                compute_user_quota_conn(conn, &principal, &req_settings, Utc::now()).await?
            }
            Err(_) => empty_quota_status(&req_settings),
        };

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
            username: user.username,
            email: user.email,
            disabled: user.disabled,
            role_ids,
            roles: role_names,
            auth_providers,
            plex_watchlist_connected,
            plex_token_stale,
            profile_overrides,
            quota_override: q.as_ref().map(user_quota_to_spec).unwrap_or_default(),
            quota_usage,
            plex_auto_request_movies: q
                .as_ref()
                .map(|r| r.plex_auto_request_movies)
                .unwrap_or(false),
            plex_auto_request_tv: q.as_ref().map(|r| r.plex_auto_request_tv).unwrap_or(false),
        })
    }

    pub async fn put_user_policy(
        &self,
        user_id: UserId,
        input: UpdateUserRequestPolicyInput,
    ) -> Result<UserRequestPolicyView, CoreError> {
        self.put_user_policy_inner(None, user_id, input).await
    }

    pub async fn put_user_policy_for_actor(
        &self,
        actor: &AuthPrincipal,
        user_id: UserId,
        input: UpdateUserRequestPolicyInput,
    ) -> Result<UserRequestPolicyView, CoreError> {
        if !actor.has_permission("system.users") && !actor.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "Missing required permission 'system.users' or 'requests.manage'".to_string(),
            ));
        }
        self.put_user_policy_inner(Some(actor), user_id, input)
            .await
    }

    async fn put_user_policy_inner(
        &self,
        actor: Option<&AuthPrincipal>,
        user_id: UserId,
        input: UpdateUserRequestPolicyInput,
    ) -> Result<UserRequestPolicyView, CoreError> {
        validate_quota_override(&input.quota_override)?;
        if let Some(actor) = actor {
            ensure_actor_can_grant_policy_privileges(
                actor,
                input.profile_overrides.iter().any(|ov| {
                    ov.effect == PermissionEffect::Grant && ov.auto_approve == Some(true)
                }),
                input.quota_override.movie_limit == Some(0)
                    || input.quota_override.tv_limit == Some(0),
            )?;
        }
        let now = Utc::now().fixed_offset();
        let uid_str = user_id.to_string();
        let actor_clone = actor.cloned();

        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let overrides = input.profile_overrides.clone();
                let quota = input.quota_override;
                let plex_movies = input.plex_auto_request_movies;
                let plex_tv = input.plex_auto_request_tv;
                let actor_clone = actor_clone.clone();
                Box::pin(async move {
                    let Some(target_user) = users::Entity::find_by_id(&uid_str).one(tx).await?
                    else {
                        return Err(CoreError::NotFound(format!("User {user_id} not found")));
                    };

                    if let Some(ref actor) = actor_clone {
                        let live_actor = crate::iam::users::resolve_actor_context_tx(
                            tx,
                            Some(actor.user_id),
                            Some(&actor.permissions),
                        )
                        .await?
                        .ok_or_else(|| {
                            CoreError::Forbidden("Acting user does not exist".to_string())
                        })?;
                        if !live_actor.permissions.contains("system.users")
                            && !live_actor.permissions.contains("requests.manage")
                        {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users' or 'requests.manage'"
                                    .to_string(),
                            ));
                        }
                        ensure_actor_can_grant_policy_privileges_from_parts(
                            live_actor.is_effective_admin,
                            &live_actor.permissions,
                            overrides.iter().any(|ov| {
                                ov.effect == PermissionEffect::Grant
                                    && ov.auto_approve == Some(true)
                            }),
                            quota.movie_limit == Some(0) || quota.tv_limit == Some(0),
                        )?;
                        if !live_actor.is_effective_admin {
                            if target_user.id == actor.user_id.to_string() {
                                return Err(CoreError::Forbidden(
                                    "Cannot modify your own request policy".to_string(),
                                ));
                            }
                            let target_principal =
                                crate::auth::load_principal_conn(tx, &target_user).await?;
                            if crate::iam::users::principal_is_system_admin(&target_principal) {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can modify request policy for a system Admin user"
                                        .to_string(),
                                ));
                            }
                            crate::iam::users::ensure_perms_subset(
                                &live_actor.permissions,
                                &target_principal.permissions,
                                "Cannot modify request policy for a user holding permissions you do not hold",
                            )?;
                        }
                    }

                    let dedup_overrides = validate_and_dedup_user_overrides(tx, overrides).await?;

                    user_request_profile_grants::Entity::delete_many()
                        .filter(user_request_profile_grants::Column::UserId.eq(&uid_str))
                        .exec(tx)
                        .await?;

                    for ov in dedup_overrides {
                        user_request_profile_grants::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            media_type: Set(ov.media_type.as_str().to_string()),
                            quality_profile_id: Set(ov.quality_profile_id.as_i64()),
                            effect: Set(ov.effect.as_str().to_string()),
                            auto_approve: Set(ov.auto_approve),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }

                    let existing_q = user_request_quotas::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?;
                    let final_plex_movies = plex_movies.unwrap_or_else(|| {
                        existing_q
                            .as_ref()
                            .is_some_and(|e| e.plex_auto_request_movies)
                    });
                    let final_plex_tv = plex_tv.unwrap_or_else(|| {
                        existing_q.as_ref().is_some_and(|e| e.plex_auto_request_tv)
                    });

                    if quota == QuotaOverrideSpec::default()
                        && !final_plex_movies
                        && !final_plex_tv
                    {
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
                            plex_auto_request_movies: Set(final_plex_movies),
                            plex_auto_request_tv: Set(final_plex_tv),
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
                                        user_request_quotas::Column::PlexAutoRequestMovies,
                                        user_request_quotas::Column::PlexAutoRequestTv,
                                        user_request_quotas::Column::UpdatedAt,
                                    ])
                                    .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                    }

                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.get_user_policy(user_id).await
    }

    pub async fn get_user_preferences(
        &self,
        user_id: UserId,
    ) -> Result<UserRequestPreferencesView, CoreError> {
        let q = user_request_quotas::Entity::find_by_id(user_id.to_string())
            .one(self.db.read().conn())
            .await?;
        Ok(UserRequestPreferencesView {
            plex_auto_request_movies: q.as_ref().is_some_and(|r| r.plex_auto_request_movies),
            plex_auto_request_tv: q.as_ref().is_some_and(|r| r.plex_auto_request_tv),
        })
    }

    pub async fn put_user_preferences(
        &self,
        user_id: UserId,
        input: UpdateUserRequestPreferencesInput,
    ) -> Result<UserRequestPreferencesView, CoreError> {
        let now = Utc::now().fixed_offset();
        let uid_str = user_id.to_string();
        let updated = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let input = input.clone();
                Box::pin(async move {
                    if users::Entity::find_by_id(&uid_str).one(tx).await?.is_none() {
                        return Err(CoreError::NotFound(format!("User {user_id} not found")));
                    }
                    let existing = user_request_quotas::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?;
                    let plex_movies = input.plex_auto_request_movies.unwrap_or_else(|| {
                        existing
                            .as_ref()
                            .is_some_and(|e| e.plex_auto_request_movies)
                    });
                    let plex_tv = input
                        .plex_auto_request_tv
                        .unwrap_or_else(|| existing.as_ref().is_some_and(|e| e.plex_auto_request_tv));

                    let existing_quota = existing
                        .as_ref()
                        .map(user_quota_to_spec)
                        .unwrap_or_default();

                    if existing_quota == QuotaOverrideSpec::default() && !plex_movies && !plex_tv {
                        user_request_quotas::Entity::delete_by_id(&uid_str)
                            .exec(tx)
                            .await?;
                    } else {
                        let model = user_request_quotas::ActiveModel {
                            user_id: Set(uid_str),
                            movie_limit: Set(existing_quota.movie_limit),
                            movie_window_days: Set(existing_quota.movie_window_days),
                            tv_limit: Set(existing_quota.tv_limit),
                            tv_window_days: Set(existing_quota.tv_window_days),
                            plex_auto_request_movies: Set(plex_movies),
                            plex_auto_request_tv: Set(plex_tv),
                            updated_at: Set(now),
                        };
                        user_request_quotas::Entity::insert(model)
                            .on_conflict(
                                OnConflict::column(user_request_quotas::Column::UserId)
                                    .update_columns([
                                        user_request_quotas::Column::PlexAutoRequestMovies,
                                        user_request_quotas::Column::PlexAutoRequestTv,
                                        user_request_quotas::Column::UpdatedAt,
                                    ])
                                    .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                    }
                    Ok::<_, CoreError>(UserRequestPreferencesView {
                        plex_auto_request_movies: plex_movies,
                        plex_auto_request_tv: plex_tv,
                    })
                })
            })
            .await?;
        Ok(updated)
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

fn role_quota_to_spec(q: &role_request_quotas::Model) -> QuotaOverrideSpec {
    QuotaOverrideSpec {
        movie_limit: q.movie_limit,
        movie_window_days: q.movie_window_days,
        tv_limit: q.tv_limit,
        tv_window_days: q.tv_window_days,
    }
}

fn user_quota_to_spec(q: &user_request_quotas::Model) -> QuotaOverrideSpec {
    QuotaOverrideSpec {
        movie_limit: q.movie_limit,
        movie_window_days: q.movie_window_days,
        tv_limit: q.tv_limit,
        tv_window_days: q.tv_window_days,
    }
}

async fn load_profiles_by_id<C: ConnectionTrait>(
    conn: &C,
    profile_ids: impl IntoIterator<Item = QualityProfileId>,
) -> Result<HashMap<i64, quality_profiles::Model>, CoreError> {
    let ids: Vec<i64> = profile_ids
        .into_iter()
        .map(QualityProfileId::as_i64)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(quality_profiles::Entity::find()
        .filter(quality_profiles::Column::Id.is_in(ids))
        .all(conn)
        .await?
        .into_iter()
        .map(|p| (p.id, p))
        .collect())
}

fn validate_profile_compat(
    profiles: &HashMap<i64, quality_profiles::Model>,
    profile_id: QualityProfileId,
    media_type: MediaType,
    field: &'static str,
) -> Result<(), CoreError> {
    let Some(prof) = profiles.get(&profile_id.as_i64()) else {
        return Err(CoreError::validation(
            format!("Quality profile {} does not exist", profile_id.as_i64()),
            Some(field),
        ));
    };
    if !profile_matches_media_type(&prof.media_type, media_type) {
        return Err(CoreError::validation(
            format!(
                "Quality profile '{}' ({}) is incompatible with media_type '{}'",
                prof.name,
                prof.media_type,
                media_type.as_str()
            ),
            Some(field),
        ));
    }
    Ok(())
}

async fn validate_and_dedup_role_grants<C: ConnectionTrait>(
    conn: &C,
    grants: Vec<RoleProfileGrantSpec>,
) -> Result<Vec<RoleProfileGrantSpec>, CoreError> {
    if grants.is_empty() {
        return Ok(Vec::new());
    }
    let profiles =
        load_profiles_by_id(conn, grants.iter().map(|g| g.quality_profile_id)).await?;
    let mut seen = HashMap::new();
    let mut out = Vec::new();
    for g in grants {
        validate_profile_compat(&profiles, g.quality_profile_id, g.media_type, "profile_grants")?;
        let key = (g.media_type, g.quality_profile_id);
        if let Some(idx) = seen.get(&key).copied() {
            out[idx] = g;
        } else {
            seen.insert(key, out.len());
            out.push(g);
        }
    }
    Ok(out)
}

pub(crate) async fn validate_and_dedup_user_overrides<C: ConnectionTrait>(
    conn: &C,
    overrides: Vec<UserProfileGrantOverrideSpec>,
) -> Result<Vec<UserProfileGrantOverrideSpec>, CoreError> {
    if overrides.is_empty() {
        return Ok(Vec::new());
    }
    let profiles =
        load_profiles_by_id(conn, overrides.iter().map(|ov| ov.quality_profile_id)).await?;
    let mut seen = HashMap::new();
    let mut out = Vec::new();
    for ov in overrides {
        validate_profile_compat(
            &profiles,
            ov.quality_profile_id,
            ov.media_type,
            "profile_overrides",
        )?;
        let key = (ov.media_type, ov.quality_profile_id);
        if let Some(idx) = seen.get(&key).copied() {
            out[idx] = ov;
        } else {
            seen.insert(key, out.len());
            out.push(ov);
        }
    }
    Ok(out)
}

pub(super) fn profile_matches_media_type(profile_media_type: &str, requested: MediaType) -> bool {
    if profile_media_type == "any" {
        return true;
    }
    match requested {
        MediaType::Movie => profile_media_type == "movie",
        MediaType::Series => profile_media_type == "series",
        MediaType::Anime => profile_media_type == "anime" || profile_media_type == "series",
    }
}

/// Resolves the principal's effective requestable quality profiles for `media_type` using `conn`
/// (works on both `ReadDb` and inside `write_tx`).
pub(crate) async fn resolve_principal_profile_grants_conn<C: ConnectionTrait>(
    conn: &C,
    principal: &AuthPrincipal,
    media_type: MediaType,
) -> Result<(Vec<EffectiveProfileGrant>, HashMap<i64, String>), CoreError> {
    let candidate_profiles = quality_profiles::Entity::find()
        .order_by_asc(quality_profiles::Column::Id)
        .all(conn)
        .await?;

    let mut matching_ids = Vec::new();
    let mut names_by_id = HashMap::new();
    for p in candidate_profiles {
        if profile_matches_media_type(&p.media_type, media_type) {
            matching_ids.push(QualityProfileId::new(p.id));
            names_by_id.insert(p.id, p.name);
        }
    }

    let unrestricted = is_unrestricted_manager(principal);
    let has_global_auto = principal.has_permission("requests.auto_approve");

    if unrestricted {
        let grants = resolve_effective_profile_grants(
            media_type,
            true,
            true,
            &matching_ids,
            &[],
            &[],
        );
        return Ok((grants, names_by_id));
    }

    let uid_str = principal.user_id.to_string();
    let role_ids: Vec<i64> = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.eq(&uid_str))
        .all(conn)
        .await?
        .into_iter()
        .map(|l| l.role_id)
        .collect();

    let role_grants: Vec<RoleProfileGrantSpec> = if role_ids.is_empty() {
        Vec::new()
    } else {
        role_request_profile_grants::Entity::find()
            .filter(role_request_profile_grants::Column::RoleId.is_in(role_ids))
            .filter(role_request_profile_grants::Column::MediaType.eq(media_type.as_str()))
            .all(conn)
            .await?
            .into_iter()
            .filter_map(|g| {
                Some(RoleProfileGrantSpec {
                    media_type: MediaType::from_str(&g.media_type).ok()?,
                    quality_profile_id: QualityProfileId::new(g.quality_profile_id),
                    auto_approve: g.auto_approve,
                })
            })
            .collect()
    };

    let user_overrides: Vec<UserProfileGrantOverrideSpec> =
        user_request_profile_grants::Entity::find()
            .filter(user_request_profile_grants::Column::UserId.eq(&uid_str))
            .filter(user_request_profile_grants::Column::MediaType.eq(media_type.as_str()))
            .all(conn)
            .await?
            .into_iter()
            .filter_map(|ov| {
                Some(UserProfileGrantOverrideSpec {
                    media_type: MediaType::from_str(&ov.media_type).ok()?,
                    quality_profile_id: QualityProfileId::new(ov.quality_profile_id),
                    effect: PermissionEffect::from_str(&ov.effect).ok()?,
                    auto_approve: ov.auto_approve,
                })
            })
            .collect();

    let grants = resolve_effective_profile_grants(
        media_type,
        false,
        has_global_auto,
        &matching_ids,
        &role_grants,
        &user_overrides,
    );
    Ok((grants, names_by_id))
}

async fn load_request_season_counts<C: ConnectionTrait>(
    conn: &C,
    request_ids: &[i64],
) -> Result<HashMap<i64, i32>, CoreError> {
    if request_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let season_rows = media_request_seasons::Entity::find()
        .filter(media_request_seasons::Column::RequestId.is_in(request_ids.iter().copied()))
        .all(conn)
        .await?;
    let mut counts: HashMap<i64, i32> = HashMap::new();
    for s in season_rows {
        *counts.entry(s.request_id).or_insert(0) += 1;
    }
    Ok(counts)
}

fn compute_quota_usage_from_recent(
    effective: EffectiveQuotaLimits,
    settings: &RequestSettings,
    recent_requests: &[media_requests::Model],
    season_counts: &HashMap<i64, i32>,
    now: DateTime<Utc>,
) -> UserQuotaStatus {
    let movie_since = (now - Duration::days(i64::from(effective.movie.window_days))).fixed_offset();
    let tv_since = (now - Duration::days(i64::from(effective.tv.window_days))).fixed_offset();

    let mut movie_used: i32 = 0;
    let mut movie_oldest: Option<DateTime<Utc>> = None;
    let mut tv_reqs_in_window: Vec<(i64, DateTime<Utc>)> = Vec::new();

    for req in recent_requests {
        let Ok(status) = RequestStatus::from_str(&req.status) else {
            continue;
        };
        if !status.counts_toward_quota() {
            continue;
        }
        let Ok(mt) = MediaType::from_str(&req.media_type) else {
            continue;
        };
        let created_utc = req.created_at.with_timezone(&Utc);
        match mt {
            MediaType::Movie => {
                if req.created_at >= movie_since {
                    movie_used = movie_used.saturating_add(1);
                    if movie_oldest.is_none() {
                        movie_oldest = Some(created_utc);
                    }
                }
            }
            MediaType::Series | MediaType::Anime => {
                if req.created_at >= tv_since {
                    tv_reqs_in_window.push((req.id, created_utc));
                }
            }
        }
    }

    let tv_oldest = tv_reqs_in_window.first().map(|(_, ts)| *ts);
    let tv_used: i32 = if tv_reqs_in_window.is_empty() {
        0
    } else {
        match settings.tv_quota_mode {
            TvQuotaMode::Series => i32::try_from(tv_reqs_in_window.len()).unwrap_or(i32::MAX),
            TvQuotaMode::Season => tv_reqs_in_window.iter().fold(0i32, |acc, (id, _)| {
                acc.saturating_add(season_counts.get(id).copied().unwrap_or(1).max(1))
            }),
        }
    };

    let movie_bucket = QuotaBucketUsage {
        limit: effective.movie.limit,
        window_days: effective.movie.window_days,
        used: movie_used,
        remaining: if effective.movie.unlimited {
            None
        } else {
            Some((effective.movie.limit - movie_used).max(0))
        },
        unlimited: effective.movie.unlimited,
        resets_at: if !effective.movie.unlimited {
            movie_oldest.map(|ts| ts + Duration::days(i64::from(effective.movie.window_days)))
        } else {
            None
        },
    };

    let tv_bucket = QuotaBucketUsage {
        limit: effective.tv.limit,
        window_days: effective.tv.window_days,
        used: tv_used,
        remaining: if effective.tv.unlimited {
            None
        } else {
            Some((effective.tv.limit - tv_used).max(0))
        },
        unlimited: effective.tv.unlimited,
        resets_at: if !effective.tv.unlimited {
            tv_oldest.map(|ts| ts + Duration::days(i64::from(effective.tv.window_days)))
        } else {
            None
        },
    };

    UserQuotaStatus {
        movie: movie_bucket,
        tv: tv_bucket,
        tv_quota_mode: settings.tv_quota_mode,
    }
}

/// Computes the 3-tier rolling-window quota limits and current window usage for `principal`.
pub(super) async fn compute_user_quota_conn<C: ConnectionTrait>(
    conn: &C,
    principal: &AuthPrincipal,
    settings: &RequestSettings,
    now: DateTime<Utc>,
) -> Result<UserQuotaStatus, CoreError> {
    let uid_str = principal.user_id.to_string();
    let unlimited_bypass = is_unlimited_quota(principal);

    let role_ids: Vec<i64> = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.eq(&uid_str))
        .all(conn)
        .await?
        .into_iter()
        .map(|l| l.role_id)
        .collect();

    let role_quotas: Vec<QuotaOverrideSpec> = if role_ids.is_empty() || unlimited_bypass {
        Vec::new()
    } else {
        role_request_quotas::Entity::find()
            .filter(role_request_quotas::Column::RoleId.is_in(role_ids))
            .all(conn)
            .await?
            .into_iter()
            .map(|q| role_quota_to_spec(&q))
            .collect()
    };

    let user_override = if unlimited_bypass {
        None
    } else {
        user_request_quotas::Entity::find_by_id(&uid_str)
            .one(conn)
            .await?
            .map(|q| user_quota_to_spec(&q))
    };

    let effective = resolve_effective_quotas(
        unlimited_bypass,
        settings.quota_defaults(),
        &role_quotas,
        user_override,
    );

    let movie_since = (now - Duration::days(i64::from(effective.movie.window_days))).fixed_offset();
    let tv_since = (now - Duration::days(i64::from(effective.tv.window_days))).fixed_offset();
    let earliest_since = movie_since.min(tv_since);

    let recent_requests = media_requests::Entity::find()
        .filter(media_requests::Column::UserId.eq(&uid_str))
        .filter(media_requests::Column::CreatedAt.gte(earliest_since))
        .order_by_asc(media_requests::Column::CreatedAt)
        .all(conn)
        .await?;

    let tv_req_ids: Vec<i64> = if settings.tv_quota_mode == TvQuotaMode::Season {
        recent_requests
            .iter()
            .filter(|req| {
                req.created_at >= tv_since
                    && RequestStatus::from_str(&req.status)
                        .is_ok_and(|s| s.counts_toward_quota())
                    && matches!(
                        MediaType::from_str(&req.media_type),
                        Ok(MediaType::Series | MediaType::Anime)
                    )
            })
            .map(|r| r.id)
            .collect()
    } else {
        Vec::new()
    };
    let season_counts = load_request_season_counts(conn, &tv_req_ids).await?;

    Ok(compute_quota_usage_from_recent(
        effective,
        settings,
        &recent_requests,
        &season_counts,
        now,
    ))
}

fn summarize_user_auth_providers(
    password_hash: Option<&str>,
    idents: &[user_identities::Model],
) -> (Vec<String>, bool, bool) {
    let mut providers = BTreeSet::new();
    if password_hash.is_some_and(|h| !h.trim().is_empty()) {
        providers.insert("local".to_string());
    }
    let mut plex_connected = false;
    let mut plex_stale = false;
    for ident in idents {
        let p = ident.provider.trim().to_ascii_lowercase();
        if !p.is_empty() && marquee_domain::permissions::is_login_identity_provider(&p) {
            providers.insert(p.clone());
        }
        if p == "plex" {
            let has_token = ident
                .access_token_enc
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let is_stale = ident
                .metadata_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                .and_then(|v| v.get("token_stale").and_then(|b| b.as_bool()))
                .unwrap_or(false);
            if has_token {
                plex_connected = true;
            }
            if is_stale {
                plex_stale = true;
            }
        }
    }
    (providers.into_iter().collect(), plex_connected, plex_stale)
}

fn empty_quota_status(settings: &RequestSettings) -> UserQuotaStatus {
    UserQuotaStatus {
        movie: QuotaBucketUsage {
            limit: settings.movie_limit,
            window_days: settings.movie_window_days,
            used: 0,
            remaining: if settings.movie_limit == 0 {
                None
            } else {
                Some(settings.movie_limit)
            },
            unlimited: settings.movie_limit == 0,
            resets_at: None,
        },
        tv: QuotaBucketUsage {
            limit: settings.tv_limit,
            window_days: settings.tv_window_days,
            used: 0,
            remaining: if settings.tv_limit == 0 {
                None
            } else {
                Some(settings.tv_limit)
            },
            unlimited: settings.tv_limit == 0,
            resets_at: None,
        },
        tv_quota_mode: settings.tv_quota_mode,
    }
}

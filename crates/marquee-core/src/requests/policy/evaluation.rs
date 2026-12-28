//! Request policy validation, effective profile/quota calculation, and anti-escalation guards.
//!
//! Owns quota validation (`0..=MAX_QUOTA_LIMIT`), profile grant compatibility & deduplication,
//! rolling-window quota calculation, and live-DB privilege-escalation enforcement across role
//! policies, user policies, and invites. Does *not* own CRUD writes (`role_policies`, `user_policies`).
//! Invariants: chunks SQL `.is_in(...)` batches at 500 items for SQLite bind-variable safety.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;

use chrono::{DateTime, Duration, Utc};
use marquee_db::entities::{
    media_request_seasons, media_requests, quality_profiles, role_request_profile_grants,
    role_request_quotas, user_request_profile_grants, user_request_quotas,
};
use marquee_domain::{
    EffectiveProfileGrant, EffectiveQuotaLimits, MAX_QUOTA_LIMIT, MAX_QUOTA_WINDOW_DAYS,
    MIN_QUOTA_WINDOW_DAYS, MediaType, PermissionEffect, QualityProfileId, QuotaOverrideSpec,
    RequestStatus, RoleProfileGrantSpec, TvQuotaMode, UserProfileGrantOverrideSpec,
    resolve_effective_profile_grants, resolve_effective_quotas,
};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};

use super::super::types::{QuotaBucketUsage, RequestSettings, UserQuotaStatus};
use super::{role_quota_to_spec, user_quota_to_spec};
use crate::auth::{AuthMethod, AuthPrincipal};
use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::hooks::UserPrivilegeGuard;
use crate::iam::IamService;
use super::CONFIG_KEY_REQUESTS_SETTINGS;

const SQL_IN_CHUNK_SIZE: usize = 500;

pub(crate) fn is_unrestricted_manager(principal: &AuthPrincipal) -> bool {
    principal.is_effective_admin()
        || (principal.has_permission("requests.manage")
            && principal.has_permission("library.manage"))
}

pub(crate) fn is_unlimited_quota(principal: &AuthPrincipal) -> bool {
    principal.is_effective_admin() || principal.has_permission("requests.unlimited")
}

/// Fast pre-check verifying a non-Admin actor holds permissions for auto-approve / unlimited flags.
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

/// Fast pre-check verifying a non-Admin actor holds permissions for auto-approve / unlimited flags.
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

/// Live-DB anti-escalation guard shared across role policies, user policies, and invites.
///
/// Enforces that a non-Admin `live_actor` cannot grant:
/// 1. `auto_approve = true` without holding `requests.auto_approve`,
/// 2. any quality profile they do not themselves hold (unless unrestricted manager), or
/// 3. unlimited quota (`Some(0)`), a finite cap exceeding their own effective cap, or a rolling
///    window shorter than their own effective window (unless holding `requests.unlimited`).
pub(crate) async fn ensure_actor_can_grant_request_policy_conn<C: ConnectionTrait>(
    conn: &C,
    live_actor: &AuthPrincipal,
    settings: &RequestSettings,
    target_role_id: Option<i64>,
    role_grants: &[RoleProfileGrantSpec],
    user_overrides: &[UserProfileGrantOverrideSpec],
    quota_override: QuotaOverrideSpec,
) -> Result<(), CoreError> {
    if live_actor.is_effective_admin() {
        return Ok(());
    }

    let mut effective_grants: BTreeMap<(MediaType, QualityProfileId), Option<bool>> =
        BTreeMap::new();
    let merge_auto = |existing: &mut Option<bool>, next: Option<bool>| {
        *existing = match (*existing, next) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), _) | (_, Some(false)) => Some(false),
            (None, None) => None,
        };
    };

    if let Some(rid) = target_role_id {
        let rows = role_request_profile_grants::Entity::find()
            .filter(role_request_profile_grants::Column::RoleId.eq(rid))
            .all(conn)
            .await?;
        for g in rows {
            if let Ok(mt) = MediaType::from_str(&g.media_type) {
                let key = (mt, QualityProfileId::new(g.quality_profile_id));
                effective_grants
                    .entry(key)
                    .and_modify(|cur| merge_auto(cur, g.auto_approve))
                    .or_insert(g.auto_approve);
            }
        }
    }

    for g in role_grants {
        let key = (g.media_type, g.quality_profile_id);
        effective_grants
            .entry(key)
            .and_modify(|cur| merge_auto(cur, g.auto_approve))
            .or_insert(g.auto_approve);
    }

    for ov in user_overrides {
        if ov.effect == PermissionEffect::Grant {
            let key = (ov.media_type, ov.quality_profile_id);
            effective_grants
                .entry(key)
                .and_modify(|cur| {
                    if ov.auto_approve.is_some() {
                        *cur = ov.auto_approve;
                    }
                })
                .or_insert(ov.auto_approve);
        }
    }

    for ov in user_overrides {
        if ov.effect == PermissionEffect::Deny {
            effective_grants.remove(&(ov.media_type, ov.quality_profile_id));
        }
    }

    let grants_auto_approve = effective_grants.values().any(|a| *a == Some(true));
    if grants_auto_approve && !live_actor.has_permission("requests.auto_approve") {
        return Err(CoreError::Forbidden(
            "Cannot grant auto-approve without 'requests.auto_approve' permission".to_string(),
        ));
    }

    if !is_unrestricted_manager(live_actor) && !effective_grants.is_empty() {
        let mut needed_by_mt: BTreeMap<MediaType, Vec<(QualityProfileId, Option<bool>)>> =
            BTreeMap::new();
        for (&(mt, pid), &auto_opt) in &effective_grants {
            needed_by_mt.entry(mt).or_default().push((pid, auto_opt));
        }
        for (mt, entries) in needed_by_mt {
            let (actor_grants, _) =
                resolve_principal_profile_grants_conn(conn, live_actor, mt).await?;
            let actor_map: HashMap<QualityProfileId, bool> = actor_grants
                .into_iter()
                .map(|g| (g.quality_profile_id, g.auto_approve))
                .collect();
            for (pid, auto_opt) in entries {
                let Some(&actor_auto) = actor_map.get(&pid) else {
                    return Err(CoreError::Forbidden(format!(
                        "Cannot grant {} quality profile {} because you do not hold access to it",
                        mt.as_str(),
                        pid.as_i64()
                    )));
                };
                if auto_opt == Some(true) && !actor_auto {
                    return Err(CoreError::Forbidden(format!(
                        "Cannot grant auto-approve on {} quality profile {} because you do not hold auto-approve on it",
                        mt.as_str(),
                        pid.as_i64()
                    )));
                }
            }
        }
    }

    if !is_unlimited_quota(live_actor) {
        let target_role_quota = if let Some(rid) = target_role_id {
            role_request_quotas::Entity::find_by_id(rid)
                .one(conn)
                .await?
                .map(|q| role_quota_to_spec(&q))
                .unwrap_or_default()
        } else {
            QuotaOverrideSpec::default()
        };

        let eff_movie_limit = quota_override.movie_limit.or(target_role_quota.movie_limit);
        let eff_movie_window = quota_override
            .movie_window_days
            .or(target_role_quota.movie_window_days);
        let eff_tv_limit = quota_override.tv_limit.or(target_role_quota.tv_limit);
        let eff_tv_window = quota_override
            .tv_window_days
            .or(target_role_quota.tv_window_days);

        if eff_movie_limit == Some(0) || eff_tv_limit == Some(0) {
            return Err(CoreError::Forbidden(
                "Cannot grant unlimited request quota without 'requests.unlimited' permission"
                    .to_string(),
            ));
        }

        if eff_movie_limit.is_some()
            || eff_movie_window.is_some()
            || eff_tv_limit.is_some()
            || eff_tv_window.is_some()
        {
            let actor_limits =
                compute_effective_quota_limits_conn(conn, live_actor, settings).await?;
            if !actor_limits.movie.unlimited {
                if let Some(lim) = eff_movie_limit
                    && lim > actor_limits.movie.limit
                {
                    return Err(CoreError::Forbidden(
                        "Cannot grant a movie request quota higher than your own".to_string(),
                    ));
                }
                if let Some(win) = eff_movie_window
                    && win < actor_limits.movie.window_days
                {
                    return Err(CoreError::Forbidden(
                        "Cannot grant a movie quota window shorter than your own".to_string(),
                    ));
                }
            }
            if !actor_limits.tv.unlimited {
                if let Some(lim) = eff_tv_limit
                    && lim > actor_limits.tv.limit
                {
                    return Err(CoreError::Forbidden(
                        "Cannot grant a TV request quota higher than your own".to_string(),
                    ));
                }
                if let Some(win) = eff_tv_window
                    && win < actor_limits.tv.window_days
                {
                    return Err(CoreError::Forbidden(
                        "Cannot grant a TV quota window shorter than your own".to_string(),
                    ));
                }
            }
        }
    }

    Ok(())
}

pub(crate) fn validate_quota_override(spec: &QuotaOverrideSpec) -> Result<(), CoreError> {
    if let Some(lim) = spec.movie_limit
        && !(0..=MAX_QUOTA_LIMIT).contains(&lim)
    {
        return Err(CoreError::validation(
            format!("movie_limit must be between 0 and {MAX_QUOTA_LIMIT} (0 means unlimited)"),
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
        && !(0..=MAX_QUOTA_LIMIT).contains(&lim)
    {
        return Err(CoreError::validation(
            format!("tv_limit must be between 0 and {MAX_QUOTA_LIMIT} (0 means unlimited)"),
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
    let mut out = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(SQL_IN_CHUNK_SIZE) {
        let rows = quality_profiles::Entity::find()
            .filter(quality_profiles::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for p in rows {
            out.insert(p.id, p);
        }
    }
    Ok(out)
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

pub(crate) async fn validate_and_dedup_role_grants<C: ConnectionTrait>(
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

pub(crate) fn profile_matches_media_type(profile_media_type: &str, requested: MediaType) -> bool {
    if profile_media_type == "any" {
        return true;
    }
    match requested {
        MediaType::Movie => profile_media_type == "movie",
        MediaType::Series => profile_media_type == "series",
        MediaType::Anime => profile_media_type == "anime" || profile_media_type == "series",
    }
}

/// Resolves the principal's effective requestable quality profiles for `media_type` using `conn`.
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
    let role_ids = IamService::user_role_ids_conn(conn, principal.user_id).await?;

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

pub(super) async fn load_request_season_counts<C: ConnectionTrait>(
    conn: &C,
    request_ids: &[i64],
) -> Result<HashMap<i64, i32>, CoreError> {
    if request_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut counts: HashMap<i64, i32> = HashMap::new();
    for chunk in request_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let req_ids: Vec<i64> = media_request_seasons::Entity::find()
            .select_only()
            .column(media_request_seasons::Column::RequestId)
            .filter(media_request_seasons::Column::RequestId.is_in(chunk.to_vec()))
            .into_tuple::<i64>()
            .all(conn)
            .await?;
        for rid in req_ids {
            *counts.entry(rid).or_insert(0) += 1;
        }
    }
    Ok(counts)
}

pub(super) fn compute_quota_usage_from_recent(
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

/// Resolves effective 3-tier rolling-window quota limits for `principal` without counting usage.
pub(crate) async fn compute_effective_quota_limits_conn<C: ConnectionTrait>(
    conn: &C,
    principal: &AuthPrincipal,
    settings: &RequestSettings,
) -> Result<EffectiveQuotaLimits, CoreError> {
    let uid_str = principal.user_id.to_string();
    let unlimited_bypass = is_unlimited_quota(principal);
    let role_ids = IamService::user_role_ids_conn(conn, principal.user_id).await?;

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

    Ok(resolve_effective_quotas(
        unlimited_bypass,
        settings.quota_defaults(),
        &role_quotas,
        user_override,
    ))
}

/// Computes the 3-tier rolling-window quota limits and current window usage for `principal`.
pub(crate) async fn compute_user_quota_conn<C: ConnectionTrait>(
    conn: &C,
    principal: &AuthPrincipal,
    settings: &RequestSettings,
    now: DateTime<Utc>,
) -> Result<UserQuotaStatus, CoreError> {
    let uid_str = principal.user_id.to_string();
    let effective = compute_effective_quota_limits_conn(conn, principal, settings).await?;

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

fn ensure_quota_limits_within_actor(
    target_limits: EffectiveQuotaLimits,
    actor_limits: EffectiveQuotaLimits,
    action_label: &str,
) -> Result<(), CoreError> {
    for (label, t_bucket, a_bucket) in [
        ("movie", target_limits.movie, actor_limits.movie),
        ("TV", target_limits.tv, actor_limits.tv),
    ] {
        if !a_bucket.unlimited
            && (t_bucket.unlimited
                || t_bucket.limit > a_bucket.limit
                || t_bucket.window_days < a_bucket.window_days)
        {
            return Err(CoreError::Forbidden(format!(
                "Cannot {action_label} a higher {label} request quota than your own"
            )));
        }
    }
    Ok(())
}

/// Sidecar [`UserPrivilegeGuard`] enforcing non-RBAC request-policy anti-escalation
/// (`role_request_*`, `user_request_*`, `auto_approve`, and quotas) on Core IAM mutations
/// and automated-action delegation without Core `iam/` importing request tables.
pub struct RequestUserPrivilegeGuard {
    config_store: ConfigStore,
}

impl RequestUserPrivilegeGuard {
    pub fn new(config_store: ConfigStore) -> Self {
        Self { config_store }
    }
}

#[async_trait::async_trait]
impl UserPrivilegeGuard for RequestUserPrivilegeGuard {
    async fn ensure_actor_can_assign_roles_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        live_actor: &AuthPrincipal,
        role_ids: &[i64],
    ) -> Result<(), CoreError> {
        if live_actor.is_effective_admin() {
            return Ok(());
        }
        let (grant_rows, quota_rows) = if role_ids.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let grants = role_request_profile_grants::Entity::find()
                .filter(role_request_profile_grants::Column::RoleId.is_in(role_ids.to_vec()))
                .all(tx)
                .await?;
            let quotas = role_request_quotas::Entity::find()
                .filter(role_request_quotas::Column::RoleId.is_in(role_ids.to_vec()))
                .all(tx)
                .await?;
            (grants, quotas)
        };

        let actor_unlimited = is_unlimited_quota(live_actor);
        if grant_rows.is_empty() && actor_unlimited {
            return Ok(());
        }

        let req_settings: RequestSettings = self
            .config_store
            .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
            .await?
            .unwrap_or_default();

        if !grant_rows.is_empty() {
            let combined_grants: Vec<RoleProfileGrantSpec> = grant_rows
                .into_iter()
                .filter_map(|g| {
                    Some(RoleProfileGrantSpec {
                        media_type: MediaType::from_str(&g.media_type).ok()?,
                        quality_profile_id: QualityProfileId::new(g.quality_profile_id),
                        auto_approve: g.auto_approve,
                    })
                })
                .collect();
            ensure_actor_can_grant_request_policy_conn(
                tx,
                live_actor,
                &req_settings,
                None,
                &combined_grants,
                &[],
                QuotaOverrideSpec::default(),
            )
            .await?;
        }

        if !actor_unlimited {
            // Resolve post-assignment effective quota INCLUDING global-default fallback for
            // empty `role_ids` or `None` role-quota fields so removing/omitting a role cannot
            // silently escalate a user to higher/unlimited global defaults.
            let role_quota_specs: Vec<QuotaOverrideSpec> =
                quota_rows.iter().map(role_quota_to_spec).collect();
            let assigned_limits = resolve_effective_quotas(
                false,
                req_settings.quota_defaults(),
                &role_quota_specs,
                None,
            );
            let actor_limits =
                compute_effective_quota_limits_conn(tx, live_actor, &req_settings).await?;
            ensure_quota_limits_within_actor(assigned_limits, actor_limits, "assign")?;
        }

        Ok(())
    }

    async fn ensure_actor_can_manage_target_user_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        live_actor: &AuthPrincipal,
        target_principal: &AuthPrincipal,
    ) -> Result<(), CoreError> {
        if live_actor.is_effective_admin() {
            return Ok(());
        }
        // Unrestricted interactive sessions already hold all of their own privileges;
        // scoped API keys targeting self are NOT exempted.
        if live_actor.user_id == target_principal.user_id
            && matches!(live_actor.auth_method, AuthMethod::Session)
        {
            return Ok(());
        }

        for mt in [MediaType::Movie, MediaType::Series, MediaType::Anime] {
            let (target_grants, _) =
                resolve_principal_profile_grants_conn(tx, target_principal, mt).await?;
            if target_grants.is_empty() {
                continue;
            }
            let (actor_grants, _) =
                resolve_principal_profile_grants_conn(tx, live_actor, mt).await?;
            let actor_map: HashMap<QualityProfileId, bool> = actor_grants
                .into_iter()
                .map(|g| (g.quality_profile_id, g.auto_approve))
                .collect();
            for tg in target_grants {
                let Some(&actor_auto) = actor_map.get(&tg.quality_profile_id) else {
                    return Err(CoreError::Forbidden(
                        "Cannot manage a user who holds request quality profile access you do not hold"
                            .to_string(),
                    ));
                };
                if tg.auto_approve && !actor_auto {
                    return Err(CoreError::Forbidden(
                        "Cannot manage a user who holds auto-approve request privileges you do not hold"
                            .to_string(),
                    ));
                }
            }
        }

        if !is_unlimited_quota(live_actor) {
            let req_settings: RequestSettings = self
                .config_store
                .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                .await?
                .unwrap_or_default();
            let target_limits =
                compute_effective_quota_limits_conn(tx, target_principal, &req_settings).await?;
            let actor_limits =
                compute_effective_quota_limits_conn(tx, live_actor, &req_settings).await?;
            ensure_quota_limits_within_actor(
                target_limits,
                actor_limits,
                "manage a user who holds",
            )?;
        }

        Ok(())
    }

    async fn ensure_actor_can_manage_role_policy_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        live_actor: &AuthPrincipal,
        role_id: i64,
        effective_role_permissions: &BTreeSet<String>,
    ) -> Result<(), CoreError> {
        if live_actor.is_effective_admin() {
            return Ok(());
        }

        let grant_rows = role_request_profile_grants::Entity::find()
            .filter(role_request_profile_grants::Column::RoleId.eq(role_id))
            .all(tx)
            .await?;
        let role_quota = role_request_quotas::Entity::find_by_id(role_id)
            .one(tx)
            .await?
            .map(|q| role_quota_to_spec(&q))
            .unwrap_or_default();

        let role_has_global_auto = effective_role_permissions.contains("requests.auto_approve");
        let role_is_unlimited = effective_role_permissions.contains("requests.unlimited");

        if !grant_rows.is_empty() && !is_unrestricted_manager(live_actor) {
            let mut needed_by_mt: BTreeMap<MediaType, Vec<(QualityProfileId, bool)>> =
                BTreeMap::new();
            for g in &grant_rows {
                if let Ok(mt) = MediaType::from_str(&g.media_type) {
                    let eff_auto = g.auto_approve.unwrap_or(role_has_global_auto);
                    needed_by_mt
                        .entry(mt)
                        .or_default()
                        .push((QualityProfileId::new(g.quality_profile_id), eff_auto));
                }
            }
            for (mt, entries) in needed_by_mt {
                let (actor_grants, _) =
                    resolve_principal_profile_grants_conn(tx, live_actor, mt).await?;
                let actor_map: HashMap<QualityProfileId, bool> = actor_grants
                    .into_iter()
                    .map(|g| (g.quality_profile_id, g.auto_approve))
                    .collect();
                for (pid, eff_auto) in entries {
                    let Some(&actor_auto) = actor_map.get(&pid) else {
                        return Err(CoreError::Forbidden(format!(
                            "Cannot manage a role holding {} quality profile {} you do not hold",
                            mt.as_str(),
                            pid.as_i64()
                        )));
                    };
                    if eff_auto && !actor_auto {
                        return Err(CoreError::Forbidden(format!(
                            "Cannot manage a role holding auto-approve on {} quality profile {} you do not hold",
                            mt.as_str(),
                            pid.as_i64()
                        )));
                    }
                }
            }
        }

        if !is_unlimited_quota(live_actor) {
            if role_is_unlimited {
                return Err(CoreError::Forbidden(
                    "Cannot manage a role granting unlimited request quota without 'requests.unlimited' permission"
                        .to_string(),
                ));
            }
            let req_settings: RequestSettings = self
                .config_store
                .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                .await?
                .unwrap_or_default();
            let role_limits = resolve_effective_quotas(
                false,
                req_settings.quota_defaults(),
                &[role_quota],
                None,
            );
            let actor_limits =
                compute_effective_quota_limits_conn(tx, live_actor, &req_settings).await?;
            ensure_quota_limits_within_actor(role_limits, actor_limits, "manage a role holding")?;
        }

        Ok(())
    }
}

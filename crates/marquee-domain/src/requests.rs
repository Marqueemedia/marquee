//! Pure media-request profile-grant and rolling-quota resolution algorithms.
//!
//! Owns `RoleProfileGrantSpec`, `UserProfileGrantOverrideSpec`, `EffectiveProfileGrant`,
//! `QuotaGlobalDefaults`, `QuotaOverrideSpec`, `resolve_effective_profile_grants`, and
//! `resolve_effective_quotas`. Does *not* own request persistence or approval workflows (`marquee-core::requests`).
//! Invariant: precedence is unrestricted managers > role union > user `Grant` > user `Deny` > global auto-approve fallback.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{MediaType, PermissionEffect, QualityProfileId};

pub const MIN_QUOTA_WINDOW_DAYS: i32 = 1;
pub const MAX_QUOTA_WINDOW_DAYS: i32 = 365;
pub const DEFAULT_QUOTA_WINDOW_DAYS: i32 = 7;
pub const MAX_QUOTA_LIMIT: i32 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaIssueCategory {
    Video,
    Audio,
    Subtitle,
    WrongContent,
    Other,
}

impl MediaIssueCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Subtitle => "subtitle",
            Self::WrongContent => "wrong_content",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "video" => Some(Self::Video),
            "audio" => Some(Self::Audio),
            "subtitle" => Some(Self::Subtitle),
            "wrong_content" => Some(Self::WrongContent),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaIssueStatus {
    Open,
    Remediating,
    Resolved,
    Dismissed,
}

impl MediaIssueStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Remediating => "remediating",
            Self::Resolved => "resolved",
            Self::Dismissed => "dismissed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Some(Self::Open),
            "remediating" => Some(Self::Remediating),
            "resolved" => Some(Self::Resolved),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RoleProfileGrantSpec {
    pub media_type: MediaType,
    pub quality_profile_id: QualityProfileId,
    /// `None` defers to the user's `requests.auto_approve` RBAC permission.
    pub auto_approve: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UserProfileGrantOverrideSpec {
    pub media_type: MediaType,
    pub quality_profile_id: QualityProfileId,
    pub effect: PermissionEffect,
    /// `None` preserves the inherited auto-approve behavior (role grant or `requests.auto_approve`).
    pub auto_approve: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EffectiveProfileGrant {
    pub media_type: MediaType,
    pub quality_profile_id: QualityProfileId,
    pub auto_approve: bool,
}

/// Resolves the exact quality profiles a user may request for `media_type`, along with
/// whether each profile auto-approves on submission.
///
/// Precedence:
/// 1. Unrestricted managers (`Admin` or `requests.manage` + `library.manage`) receive every
///    candidate profile in `all_profiles_for_media_type` with `auto_approve = true`.
/// 2. Union of all `role_grants` for `media_type` (`Some(true)` wins over `Some(false)` over `None`).
/// 3. Apply `user_overrides` with `PermissionEffect::Grant` (adds profile and overrides `auto_approve`
///    when `Some`).
/// 4. Apply `user_overrides` with `PermissionEffect::Deny` (removes profile).
/// 5. Any remaining `None` auto-approve falls back to `has_global_auto_approve`.
pub fn resolve_effective_profile_grants(
    media_type: MediaType,
    is_unrestricted_manager: bool,
    has_global_auto_approve: bool,
    all_profiles_for_media_type: &[QualityProfileId],
    role_grants: &[RoleProfileGrantSpec],
    user_overrides: &[UserProfileGrantOverrideSpec],
) -> Vec<EffectiveProfileGrant> {
    if is_unrestricted_manager {
        let mut unique = BTreeMap::new();
        for &pid in all_profiles_for_media_type {
            unique.insert(pid, true);
        }
        return unique
            .into_iter()
            .map(|(quality_profile_id, auto_approve)| EffectiveProfileGrant {
                media_type,
                quality_profile_id,
                auto_approve,
            })
            .collect();
    }

    let valid_profiles: std::collections::BTreeSet<QualityProfileId> =
        all_profiles_for_media_type.iter().copied().collect();

    // Map profile_id -> Option<bool> explicit auto_approve setting
    let mut grants: BTreeMap<QualityProfileId, Option<bool>> = BTreeMap::new();

    for grant in role_grants {
        if grant.media_type != media_type || !valid_profiles.contains(&grant.quality_profile_id) {
            continue;
        }
        grants
            .entry(grant.quality_profile_id)
            .and_modify(|existing| {
                *existing = match (*existing, grant.auto_approve) {
                    (Some(true), _) | (_, Some(true)) => Some(true),
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (None, None) => None,
                };
            })
            .or_insert(grant.auto_approve);
    }

    for ov in user_overrides {
        if ov.media_type != media_type
            || ov.effect != PermissionEffect::Grant
            || !valid_profiles.contains(&ov.quality_profile_id)
        {
            continue;
        }
        grants
            .entry(ov.quality_profile_id)
            .and_modify(|existing| {
                if ov.auto_approve.is_some() {
                    *existing = ov.auto_approve;
                }
            })
            .or_insert(ov.auto_approve);
    }

    for ov in user_overrides {
        if ov.media_type != media_type || ov.effect != PermissionEffect::Deny {
            continue;
        }
        grants.remove(&ov.quality_profile_id);
    }

    grants
        .into_iter()
        .map(|(quality_profile_id, auto_opt)| EffectiveProfileGrant {
            media_type,
            quality_profile_id,
            auto_approve: auto_opt.unwrap_or(has_global_auto_approve),
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct QuotaGlobalDefaults {
    /// `0` means unlimited.
    pub movie_limit: i32,
    pub movie_window_days: i32,
    /// `0` means unlimited.
    pub tv_limit: i32,
    pub tv_window_days: i32,
}

impl Default for QuotaGlobalDefaults {
    fn default() -> Self {
        Self {
            movie_limit: 0,
            movie_window_days: DEFAULT_QUOTA_WINDOW_DAYS,
            tv_limit: 0,
            tv_window_days: DEFAULT_QUOTA_WINDOW_DAYS,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct QuotaOverrideSpec {
    /// `None` = inherit, `Some(0)` = unlimited, `Some(n > 0)` = explicit cap.
    pub movie_limit: Option<i32>,
    pub movie_window_days: Option<i32>,
    /// `None` = inherit, `Some(0)` = unlimited, `Some(n > 0)` = explicit cap.
    pub tv_limit: Option<i32>,
    pub tv_window_days: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EffectiveQuotaBucket {
    pub limit: i32,
    pub window_days: i32,
    pub unlimited: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EffectiveQuotaLimits {
    pub movie: EffectiveQuotaBucket,
    pub tv: EffectiveQuotaBucket,
}

fn clamp_window(days: i32) -> i32 {
    days.clamp(MIN_QUOTA_WINDOW_DAYS, MAX_QUOTA_WINDOW_DAYS)
}

fn resolve_bucket(
    global_limit: i32,
    global_window: i32,
    role_limits: impl Iterator<Item = Option<i32>>,
    role_windows: impl Iterator<Item = Option<i32>>,
    user_limit: Option<i32>,
    user_window: Option<i32>,
) -> EffectiveQuotaBucket {
    let limit = if let Some(u) = user_limit {
        u.max(0)
    } else {
        let mut any_role = false;
        let mut any_unlimited = false;
        let mut max_cap = 0i32;
        for rl in role_limits.flatten() {
            if rl < 0 {
                continue;
            }
            any_role = true;
            if rl == 0 {
                any_unlimited = true;
            } else if rl > max_cap {
                max_cap = rl;
            }
        }
        if any_role {
            if any_unlimited { 0 } else { max_cap }
        } else {
            global_limit.max(0)
        }
    };

    let window_days = if let Some(uw) = user_window {
        clamp_window(uw)
    } else {
        let min_role = role_windows.flatten().map(clamp_window).min();
        min_role.unwrap_or_else(|| clamp_window(global_window))
    };

    EffectiveQuotaBucket {
        limit,
        window_days,
        unlimited: limit == 0,
    }
}

/// Resolves 3-tier request quotas (`Global Defaults` -> `Role Defaults` -> `User Override`).
///
/// - `is_unlimited_bypass` (`Admin` or `requests.unlimited`) bypasses all quotas.
/// - Across multiple roles, the most generous limit wins (`0` unlimited > higher numeric cap),
///   and the shortest rolling window wins.
/// - Per-user overrides always take highest precedence (`Some(0)` = unlimited, `None` = inherit).
pub fn resolve_effective_quotas(
    is_unlimited_bypass: bool,
    global: QuotaGlobalDefaults,
    role_quotas: &[QuotaOverrideSpec],
    user_override: Option<QuotaOverrideSpec>,
) -> EffectiveQuotaLimits {
    if is_unlimited_bypass {
        return EffectiveQuotaLimits {
            movie: EffectiveQuotaBucket {
                limit: 0,
                window_days: clamp_window(global.movie_window_days),
                unlimited: true,
            },
            tv: EffectiveQuotaBucket {
                limit: 0,
                window_days: clamp_window(global.tv_window_days),
                unlimited: true,
            },
        };
    }

    let u = user_override.unwrap_or_default();
    let movie = resolve_bucket(
        global.movie_limit,
        global.movie_window_days,
        role_quotas.iter().map(|r| r.movie_limit),
        role_quotas.iter().map(|r| r.movie_window_days),
        u.movie_limit,
        u.movie_window_days,
    );
    let tv = resolve_bucket(
        global.tv_limit,
        global.tv_window_days,
        role_quotas.iter().map(|r| r.tv_limit),
        role_quotas.iter().map(|r| r.tv_window_days),
        u.tv_limit,
        u.tv_window_days,
    );
    EffectiveQuotaLimits { movie, tv }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_grants_respect_role_union_user_overrides_and_auto_approve() {
        let p1080 = QualityProfileId::new(1);
        let p4k = QualityProfileId::new(2);
        let p_remux = QualityProfileId::new(3);
        let all = vec![p1080, p4k, p_remux];

        let role_grants = vec![
            RoleProfileGrantSpec {
                media_type: MediaType::Movie,
                quality_profile_id: p1080,
                auto_approve: Some(true),
            },
            RoleProfileGrantSpec {
                media_type: MediaType::Movie,
                quality_profile_id: p4k,
                auto_approve: Some(false),
            },
            RoleProfileGrantSpec {
                media_type: MediaType::Series,
                quality_profile_id: p_remux,
                auto_approve: Some(true),
            },
        ];

        // Standard user without global auto_approve gets 1080p (auto) + 4K (manual)
        let eff = resolve_effective_profile_grants(
            MediaType::Movie,
            false,
            false,
            &all,
            &role_grants,
            &[],
        );
        assert_eq!(
            eff,
            vec![
                EffectiveProfileGrant {
                    media_type: MediaType::Movie,
                    quality_profile_id: p1080,
                    auto_approve: true,
                },
                EffectiveProfileGrant {
                    media_type: MediaType::Movie,
                    quality_profile_id: p4k,
                    auto_approve: false,
                },
            ]
        );

        // User override grants Remux (deferring to global auto_approve = true) and denies 4K
        let overrides = vec![
            UserProfileGrantOverrideSpec {
                media_type: MediaType::Movie,
                quality_profile_id: p_remux,
                effect: PermissionEffect::Grant,
                auto_approve: None,
            },
            UserProfileGrantOverrideSpec {
                media_type: MediaType::Movie,
                quality_profile_id: p4k,
                effect: PermissionEffect::Deny,
                auto_approve: None,
            },
        ];
        let eff2 = resolve_effective_profile_grants(
            MediaType::Movie,
            false,
            true,
            &all,
            &role_grants,
            &overrides,
        );
        assert_eq!(
            eff2,
            vec![
                EffectiveProfileGrant {
                    media_type: MediaType::Movie,
                    quality_profile_id: p1080,
                    auto_approve: true,
                },
                EffectiveProfileGrant {
                    media_type: MediaType::Movie,
                    quality_profile_id: p_remux,
                    auto_approve: true,
                },
            ]
        );

        // Unrestricted manager gets all candidate profiles with auto_approve = true
        let admin_eff = resolve_effective_profile_grants(
            MediaType::Movie,
            true,
            false,
            &all,
            &[],
            &overrides,
        );
        assert_eq!(admin_eff.len(), 3);
        assert!(admin_eff.iter().all(|g| g.auto_approve));
    }

    #[test]
    fn quotas_resolve_three_tier_inheritance_and_generous_multi_role() {
        let global = QuotaGlobalDefaults {
            movie_limit: 5,
            movie_window_days: 7,
            tv_limit: 2,
            tv_window_days: 14,
        };

        // Fallback to global
        let q0 = resolve_effective_quotas(false, global, &[], None);
        assert_eq!(q0.movie.limit, 5);
        assert_eq!(q0.movie.window_days, 7);
        assert!(!q0.movie.unlimited);
        assert_eq!(q0.tv.limit, 2);
        assert_eq!(q0.tv.window_days, 14);

        // Multiple roles: highest cap / unlimited wins, shortest window wins
        let roles = vec![
            QuotaOverrideSpec {
                movie_limit: Some(3),
                movie_window_days: Some(14),
                tv_limit: Some(0), // unlimited
                tv_window_days: None,
            },
            QuotaOverrideSpec {
                movie_limit: Some(10),
                movie_window_days: Some(7),
                tv_limit: Some(4),
                tv_window_days: Some(7),
            },
        ];
        let q1 = resolve_effective_quotas(false, global, &roles, None);
        assert_eq!(q1.movie.limit, 10);
        assert_eq!(q1.movie.window_days, 7);
        assert!(q1.tv.unlimited);
        assert_eq!(q1.tv.window_days, 7);

        // User override takes highest precedence (can tighten or make unlimited)
        let user_ov = QuotaOverrideSpec {
            movie_limit: Some(0),
            movie_window_days: None,
            tv_limit: Some(1),
            tv_window_days: Some(3),
        };
        let q2 = resolve_effective_quotas(false, global, &roles, Some(user_ov));
        assert!(q2.movie.unlimited);
        assert_eq!(q2.tv.limit, 1);
        assert_eq!(q2.tv.window_days, 3);
        assert!(!q2.tv.unlimited);

        // Bypass ignores all caps
        let q3 = resolve_effective_quotas(true, global, &roles, Some(user_ov));
        assert!(q3.movie.unlimited);
        assert!(q3.tv.unlimited);
    }

    #[test]
    fn negative_role_quota_limits_do_not_grant_unlimited() {
        let global = QuotaGlobalDefaults {
            movie_limit: 5,
            movie_window_days: 7,
            tv_limit: 2,
            tv_window_days: 14,
        };
        let roles = vec![QuotaOverrideSpec {
            movie_limit: Some(-1),
            movie_window_days: None,
            tv_limit: Some(-5),
            tv_window_days: None,
        }];
        let q = resolve_effective_quotas(false, global, &roles, None);
        assert_eq!(q.movie.limit, 5);
        assert!(!q.movie.unlimited);
        assert_eq!(q.tv.limit, 2);
        assert!(!q.tv.unlimited);
    }
}

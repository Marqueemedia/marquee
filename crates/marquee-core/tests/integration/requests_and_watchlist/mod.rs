//! Integration test suite for `RequestService`, `WatchlistService`, and `InviteService`.
//!
//! Shared user, profile, and library fixtures live here; tests are split into
//! `requests_and_quotas`, `watchlist`, `invites`, and `personal_lists`.

mod invites;
mod personal_lists;
mod requests_and_quotas;
mod watchlist;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Utc;
use marquee_core::{
    AddWatchlistItemInput, AppRuntime, ApproveRequestInput, AuditContext, AuthPrincipal,
    CreateLibraryInput, CreateRequestInput, CreateRoutingRuleInput, CreateUserInput,
    DeclineRequestInput, DomainEvent, ImportFileRequest, ImportMode, JOB_TARGET_SEARCH,
    OUTBOX_TOPIC_NOTIFICATION_DISPATCH, PageRequest, ROLE_REQUESTER, RequestFilter,
    SaveQualityProfileInput, SetupRequest, UpdateRequestSettingsInput,
    UpdateRoleRequestPolicyInput, UpdateUserRequestPolicyInput, UpdateUserRequestPreferencesInput,
    UpsertEpisodeInput, UpsertMediaFileInput, UpsertSeasonInput, UpsertSeriesInput,
};
use marquee_db::entities::{
    jobs, outbox_events, roles, user_watchlist_items, version_target_episodes,
};
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, ImportConflictPolicy, LibraryId, MediaType,
    MinimumAvailability, MonitorPreset, PermissionEffect, ProfileMode, QualityProfileId,
    QuotaOverrideSpec, RequestSource, RequestStatus, RoleId, RoleProfileGrantSpec,
    RoutingConditions, ScanLabelMode, ScanProfileMode, SeriesType, TvQuotaMode,
    UserProfileGrantOverrideSpec, VirtualMediaType, WatchlistSource,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use crate::common::test_runtime_without_ffprobe;

pub(super) async fn setup_admin_and_requester(
    rt: &Arc<AppRuntime>,
) -> (AuthPrincipal, AuthPrincipal, RoleId) {
    let (admin, _) = rt
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.test".to_string()),
                password: secrecy::SecretString::from("password1234".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("setup admin");

    let req_role = roles::Entity::find()
        .filter(roles::Column::Name.eq(ROLE_REQUESTER))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("Requester role seeded");
    let req_role_id = RoleId::new(req_role.id);

    let created = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "alice".to_string(),
                email: Some("alice@example.test".to_string()),
                password: Some(secrecy::SecretString::from("password1234".to_string())),
                role_ids: vec![req_role_id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .expect("create requester user");

    let (requester, _) = rt
        .auth
        .login_local("alice", "password1234", None, None)
        .await
        .expect("login requester");
    assert_eq!(requester.user_id, created.id);
    assert!(requester.has_permission("library.view"));
    assert!(requester.has_permission("requests.create"));
    assert!(!requester.has_permission("requests.manage"));
    assert!(!requester.has_permission("library.manage"));

    (admin, requester, req_role_id)
}

pub(super) async fn create_simple_profile(
    rt: &Arc<AppRuntime>,
    name: &str,
    media_type: VirtualMediaType,
) -> QualityProfileId {
    let p = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: name.to_string(),
            media_type,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "Bluray-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "WEBDL-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
            ],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .expect("create quality profile");
    p.id
}

pub(super) async fn create_test_library(
    rt: &Arc<AppRuntime>,
    name: &str,
    media_type: MediaType,
    default_profile: Option<QualityProfileId>,
    root_folders: Vec<String>,
) -> LibraryId {
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: name.to_string(),
            media_type,
            default_quality_profile_id: default_profile,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::LibraryName,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: media_type != MediaType::Movie,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders,
            default_tag_ids: Vec::new(),
        })
        .await
        .expect("create test library");
    lib.id
}


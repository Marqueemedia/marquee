//! Media Requests sidecar (`RequestService`), profile grants, quotas, fulfillment, and reconciliation.
//!
//! Owns `RequestService` and re-exports request DTOs, policy constants, and `RequestTargetLifecycleHook`.
//! Does *not* own Core media catalog/target tables (`catalog`, `targets`) or Core auth/IAM tables
//! (`auth`, `iam`, `external_auth`).
//! Invariants: strictly one-way sidecar — plugs into Core pipelines exclusively via `TargetLifecycleHook`
//! and never mutates Core IAM/RBAC tables directly.

mod fulfill;
mod fulfill_catalog;
pub mod issues;
mod options;
pub(crate) mod policy;
pub(crate) mod reconcile;
mod service;
mod types;

pub use issues::{
    CreateMediaIssueInput, MediaIssueCategory, MediaIssueCommentView, MediaIssueCreateResult,
    MediaIssueListFilter, MediaIssueReplaceResult, MediaIssueStatus, MediaIssueSummaryView,
    MediaIssueView, ReplaceIssueReleaseInput, RequestFileLifecycleHook, ResolveMediaIssueInput,
};
pub use policy::{CONFIG_KEY_REQUESTS_SETTINGS, RequestUserPrivilegeGuard};
pub use reconcile::RequestTargetLifecycleHook;
pub(crate) use policy::{
    ensure_actor_can_grant_policy_privileges, ensure_actor_can_grant_request_policy_conn,
    resolve_principal_profile_grants_conn, validate_and_dedup_user_overrides,
    validate_quota_override,
};
pub use types::{
    ApproveRequestInput, CreateRequestInput, DeclineRequestInput, GrantedProfileOption,
    MediaRequestView, QuotaBucketUsage, RequestFilter, RequestOptionsView, RequestSeasonView,
    RequestSettings, RequestSummaryView, RoleRequestPolicyView, SeasonProfileStatus,
    SeasonRequestOption, SeasonRequestOptionStatus, UpdateRequestSettingsInput,
    UpdateRoleRequestPolicyInput, UpdateUserRequestPolicyInput, UpdateUserRequestPreferencesInput,
    UserQuotaStatus, UserRequestPolicyView, UserRequestPreferencesView,
};

use marquee_db::DbPools;

use crate::catalog::CatalogService;
use crate::config_store::ConfigStore;
use crate::events::EventBus;
use crate::jobs::JobEngine;
use crate::routing::RoutingService;
use crate::settings::SettingsService;
use crate::targets::TargetService;

#[derive(Clone)]
pub struct RequestService {
    pub(super) db: DbPools,
    pub(super) config_store: ConfigStore,
    pub(super) catalog: CatalogService,
    pub(super) targets: TargetService,
    pub(super) routing: RoutingService,
    pub(super) settings: SettingsService,
    pub(super) jobs: JobEngine,
    pub(super) events: EventBus,
}

impl RequestService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: DbPools,
        config_store: ConfigStore,
        catalog: CatalogService,
        targets: TargetService,
        routing: RoutingService,
        settings: SettingsService,
        jobs: JobEngine,
        events: EventBus,
    ) -> Self {
        Self {
            db,
            config_store,
            catalog,
            targets,
            routing,
            settings,
            jobs,
            events,
        }
    }
}

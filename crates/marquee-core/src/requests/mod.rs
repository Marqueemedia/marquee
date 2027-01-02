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
mod sequels;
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
    ApproveRequestInput, BulkRequestAction, BulkRequestActionInput, BulkRequestActionItemResult,
    BulkRequestActionResult, CreateRequestInput, DeclineRequestInput, GrantedProfileOption,
    MediaRequestView, MissingPrequelView, QuotaBucketUsage, RequestFilter, RequestOptionsView,
    RequestSeasonView, RequestSettings, RequestSummaryView, RequesterOptionView,
    RoleRequestPolicyView, SeasonProfileStatus, SeasonRequestOption, SeasonRequestOptionStatus,
    UpdateRequestInput, UpdateRequestSettingsInput, UpdateRoleRequestPolicyInput,
    UpdateUserRequestPolicyInput, UpdateUserRequestPreferencesInput, UserQuotaStatus,
    UserRequestPolicyView, UserRequestPreferencesView,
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

#[async_trait::async_trait]
impl crate::hooks::RequestProvenanceLookup for RequestService {
    async fn request_provenance_for_targets(
        &self,
        target_ids: &[marquee_domain::VersionTargetId],
    ) -> Result<
        std::collections::HashMap<
            marquee_domain::VersionTargetId,
            crate::hooks::TargetRequestProvenance,
        >,
        crate::error::CoreError,
    > {
        use marquee_db::entities::media_requests;
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

        if target_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let conn = self.db.read().conn();
        let mut out: std::collections::HashMap<
            marquee_domain::VersionTargetId,
            crate::hooks::TargetRequestProvenance,
        > = std::collections::HashMap::new();
        for chunk in target_ids.chunks(400) {
            let raw_ids: Vec<i64> = chunk.iter().map(|id| id.as_i64()).collect();
            let rows = media_requests::Entity::find()
                .filter(media_requests::Column::VersionTargetId.is_in(raw_ids))
                .filter(media_requests::Column::Status.is_not_in(["declined", "cancelled"]))
                .all(conn)
                .await?;
            for r in rows {
                let Some(vt_id) = r.version_target_id else {
                    continue;
                };
                let Ok(uid) = r.user_id.parse::<marquee_domain::UserId>() else {
                    continue;
                };
                let entry = out
                    .entry(marquee_domain::VersionTargetId::new(vt_id))
                    .or_default();
                if !entry.requester_user_ids.contains(&uid) {
                    entry.requester_user_ids.push(uid);
                }
            }
        }
        Ok(out)
    }
}

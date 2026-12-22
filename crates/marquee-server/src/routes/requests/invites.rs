//! HTTP handlers for admin invite CRUD and public invite preview/redemption (`/api/v1/invites/*`).
//!
//! Owns invite creation, listing, revoking, deleting, and local/Plex PIN redemption endpoints
//! delegating to `InviteService`. Does *not* own invite business rules or token hashing (`marquee-core`).
//! Invariant: public redemption endpoints set `HttpOnly` session cookies and rate-limit failures.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};

use marquee_core::CreateInviteInput;
use marquee_domain::UserInviteId;

use super::dto::{CreateInviteBody, InviteEmailStatusResponse, UserInviteResponse};
use super::{SessionRequestPolicyAccess};
use super::{MAX_POLICY_GRANTS_INPUT, require_request_policy_access};
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{ServerState, SessionUser};
use crate::proxy::RequestContext;

#[utoipa::path(
    get,
    path = "/invites/email-status",
    tag = "Invites",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Whether outbound SMTP and Public URL are configured for invite emails", body = InviteEmailStatusResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_invite_email_status(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<InviteEmailStatusResponse>, ApiError> {
    require_request_policy_access(&principal)?;
    let email_view = state.runtime.settings.get_email().await?;
    Ok(Json(InviteEmailStatusResponse {
        smtp_configured: email_view.is_configured,
        public_url_configured: email_view.public_url_configured,
    }))
}

#[utoipa::path(
    get,
    path = "/invites",
    tag = "Invites",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "List of shareable user invites", body = [UserInviteResponse]),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_invites(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<Vec<UserInviteResponse>>, ApiError> {
    require_request_policy_access(&principal)?;
    let invites = state.runtime.invites.list_invites(&principal).await?;
    Ok(Json(invites.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/invites",
    tag = "Invites",
    request_body = CreateInviteBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 201, description = "Shareable user invite created", body = UserInviteResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn create_invite(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionRequestPolicyAccess(principal): SessionRequestPolicyAccess,
    Json(body): Json<CreateInviteBody>,
) -> Result<(StatusCode, Json<UserInviteResponse>), ApiError> {
    require_request_policy_access(&principal)?;
    if body.profile_overrides.len() > MAX_POLICY_GRANTS_INPUT {
        return Err(ApiError::validation(
            "profile_overrides",
            format!("profile_overrides cannot exceed {MAX_POLICY_GRANTS_INPUT} items"),
        ));
    }
    let created = state
        .runtime
        .invites
        .create_invite(
            &principal,
            CreateInviteInput {
                label: body.label,
                role_id: body.role_id,
                allow_local: body.allow_local,
                allow_plex: body.allow_plex,
                profile_overrides: body.profile_overrides,
                quota_override: body.quota_override,
                plex_auto_request_movies: body.plex_auto_request_movies,
                plex_auto_request_tv: body.plex_auto_request_tv,
                max_uses: body.max_uses,
                expires_in_hours: body.expires_in_hours,
                target_plex_id: body.target_plex_id,
                target_plex_username: body.target_plex_username,
                target_plex_email: body.target_plex_email,
                email: body.email,
                send_email: body.send_email,
            },
            ctx.audit_context(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    delete,
    path = "/invites/{id}",
    tag = "Invites",
    params(("id" = UserInviteId, Path, description = "Invite ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Invite revoked"),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Invite not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn revoke_invite(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    require_request_policy_access(&principal)?;
    state
        .runtime
        .invites
        .revoke_invite(&principal, UserInviteId::new(id), ctx.audit_context())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

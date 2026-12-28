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
use super::{MAX_POLICY_GRANTS_INPUT, SessionRequestPolicyAccess};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::ServerState;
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
    SessionRequestPolicyAccess(_principal): SessionRequestPolicyAccess,
) -> Result<Json<InviteEmailStatusResponse>, ApiError> {
    let email_view = state.runtime.settings.get_email().await?;
    let general = state.runtime.settings.get_general().await?;
    let trimmed_pub = general.public_url.trim().trim_end_matches('/');
    let public_url = (!trimmed_pub.is_empty()).then(|| trimmed_pub.to_string());
    Ok(Json(InviteEmailStatusResponse {
        smtp_configured: email_view.is_configured,
        public_url_configured: email_view.public_url_configured,
        public_url,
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
    SessionRequestPolicyAccess(principal): SessionRequestPolicyAccess,
) -> Result<Json<Vec<UserInviteResponse>>, ApiError> {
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
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn create_invite(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionRequestPolicyAccess(principal): SessionRequestPolicyAccess,
    JsonObject(body): JsonObject<CreateInviteBody>,
) -> Result<(StatusCode, Json<UserInviteResponse>), ApiError> {
    state
        .check_interactive_rate_limit("invites.create", principal.user_id)
        .await?;
    if body.send_email {
        state
            .check_ops_rate_limit("invites.send_email", principal.user_id)
            .await?;
    }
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
    SessionRequestPolicyAccess(principal): SessionRequestPolicyAccess,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .runtime
        .invites
        .revoke_invite(&principal, UserInviteId::new(id), ctx.audit_context())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

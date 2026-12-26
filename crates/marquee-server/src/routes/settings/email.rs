//! Outbound SMTP email settings and connectivity test HTTP routes (`/settings/email/*`).
//!
//! Owns `/settings/email` (`GET`/`PUT`) and `/settings/email/test` (`POST`) with typed
//! OpenAPI 3.1 DTOs, interactive-session-only mutation guards (`SessionSystemSettings`),
//! and security audit logging. Does *not* own SMTP persistence (`marquee-core::settings::email`)
//! or wire transport (`marquee-integrations::email`).

use std::sync::Arc;

use axum::{Extension, Json, extract::State};
use marquee_core::{
    EmailSettings, EmailSettingsView, EmailTestOutcome, UpdateEmailSettingsInput,
};
use marquee_integrations::SmtpEncryption;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState, SessionSystemSettings};
use crate::proxy::RequestContext;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EmailSettingsResponse {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub encryption: SmtpEncryption,
    pub from_address: String,
    pub from_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub allow_insecure_tls: bool,
    pub has_username: bool,
    pub has_password: bool,
    pub public_url_configured: bool,
    pub is_configured: bool,
}

impl From<EmailSettingsView> for EmailSettingsResponse {
    fn from(v: EmailSettingsView) -> Self {
        Self {
            enabled: v.settings.enabled,
            host: v.settings.host,
            port: v.settings.port,
            encryption: v.settings.encryption,
            from_address: v.settings.from_address,
            from_name: v.settings.from_name,
            reply_to: v.settings.reply_to,
            allow_insecure_tls: v.settings.allow_insecure_tls,
            has_username: v.has_username,
            has_password: v.has_password,
            public_url_configured: v.public_url_configured,
            is_configured: v.is_configured,
        }
    }
}

#[derive(Clone, Deserialize, ToSchema)]
pub struct UpdateEmailSettingsBody {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_smtp_port")]
    pub port: u16,
    #[serde(default)]
    pub encryption: SmtpEncryption,
    #[serde(default)]
    pub from_address: String,
    #[serde(default = "default_from_name")]
    pub from_name: String,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    /// `None` preserves existing SMTP username; `Some("")` clears it.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub username: Option<SecretString>,
    /// `None` preserves existing SMTP password; `Some("")` clears it.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub password: Option<SecretString>,
}

fn default_smtp_port() -> u16 {
    587
}

fn default_from_name() -> String {
    "Marquee".to_string()
}

impl std::fmt::Debug for UpdateEmailSettingsBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateEmailSettingsBody")
            .field("enabled", &self.enabled)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("encryption", &self.encryption)
            .field("from_address", &self.from_address)
            .field("from_name", &self.from_name)
            .field("reply_to", &self.reply_to)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("username", &self.username.as_ref().map(|_| "[REDACTED]"))
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl From<UpdateEmailSettingsBody> for UpdateEmailSettingsInput {
    fn from(b: UpdateEmailSettingsBody) -> Self {
        Self {
            settings: EmailSettings {
                enabled: b.enabled,
                host: b.host,
                port: b.port,
                encryption: b.encryption,
                from_address: b.from_address,
                from_name: b.from_name,
                reply_to: b.reply_to,
                allow_insecure_tls: b.allow_insecure_tls,
            },
            username: b.username,
            password: b.password,
        }
    }
}

#[derive(Clone, Deserialize, ToSchema)]
pub struct TestEmailSettingsBody {
    /// Destination email address that will receive the test message.
    pub recipient_email: String,
    /// Optional unsaved SMTP settings to test before saving.
    #[serde(default)]
    pub overrides: Option<UpdateEmailSettingsBody>,
}

impl std::fmt::Debug for TestEmailSettingsBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestEmailSettingsBody")
            .field("recipient_email", &self.recipient_email)
            .field("overrides", &self.overrides)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TestEmailSettingsResponse {
    pub ok: bool,
    pub latency_ms: u64,
    pub message: String,
}

impl From<EmailTestOutcome> for TestEmailSettingsResponse {
    fn from(o: EmailTestOutcome) -> Self {
        Self {
            ok: o.ok,
            latency_ms: o.latency_ms,
            message: o.message,
        }
    }
}

#[utoipa::path(
    get,
    path = "/settings/email",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Outbound SMTP email settings (secrets redacted)", body = EmailSettingsResponse))
)]
async fn get_email(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<EmailSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let view = state.runtime.settings.get_email().await?;
    Ok(Json(view.into()))
}

#[utoipa::path(
    put,
    path = "/settings/email",
    tag = "Settings",
    request_body = UpdateEmailSettingsBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Outbound SMTP email settings updated", body = EmailSettingsResponse),
        (status = 403, description = "Requires interactive session with system.settings", body = ErrorEnvelope)
    )
)]
async fn update_email(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Json(body): Json<UpdateEmailSettingsBody>,
) -> Result<Json<EmailSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let username_updated = body.username.is_some();
    let password_updated = body.password.is_some();
    let updated = state.runtime.settings.update_email(body.into()).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.email_updated",
            None,
            &ctx,
            json!({
                "enabled": updated.settings.enabled,
                "host": updated.settings.host,
                "port": updated.settings.port,
                "encryption": updated.settings.encryption.as_str(),
                "from_address": updated.settings.from_address,
                "allow_insecure_tls": updated.settings.allow_insecure_tls,
                "username_updated": username_updated,
                "password_updated": password_updated,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/settings/email/test",
    tag = "Settings",
    request_body = TestEmailSettingsBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Outbound SMTP test email result", body = TestEmailSettingsResponse),
        (status = 403, description = "Requires interactive session with system.settings", body = ErrorEnvelope)
    )
)]
async fn test_email(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Json(body): Json<TestEmailSettingsBody>,
) -> Result<Json<TestEmailSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .check_ops_rate_limit("settings.email_test", principal.user_id)
        .await?;
    let recipient_email = body.recipient_email.trim().to_string();
    let outcome = state
        .runtime
        .settings
        .test_email(&recipient_email, body.overrides.map(Into::into))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.email_tested",
            None,
            &ctx,
            json!({
                "recipient_email": recipient_email,
                "ok": outcome.ok,
                "latency_ms": outcome.latency_ms,
            }),
        )
        .await;
    Ok(Json(outcome.into()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_email, update_email))
        .routes(routes!(test_email))
}

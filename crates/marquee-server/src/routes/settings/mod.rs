//! Typed application settings route composition (`/settings/*`).
//!
//! Merges `general`, `auth`, `external_users`, `automation`, `email`, `metadata`, and `mobile` OpenAPI routers.
//! Delegates persistent setting reads/writes to `marquee-core::settings` (`ConfigStore`).

use std::sync::Arc;

use utoipa_axum::router::OpenApiRouter;

use crate::middleware::ServerState;

mod auth;
mod automation;
mod email;
mod external_users;
mod general;
mod metadata;
mod mobile;

pub use auth::{
    AuthSettingsResponse, ForwardAuthConfigDto, JellyfinAuthConfigDto, OidcPublicConfigDto,
    PlexAuthConfigDto, TestJellyfinAuthBody, TestJellyfinAuthResponse, TestOidcDiscoveryBody,
    TestOidcDiscoveryResponse, UpdateAuthSettingsBody,
};
pub use automation::AutomationSettingsDto;
pub use email::{
    EmailSettingsResponse, TestEmailSettingsBody, TestEmailSettingsResponse,
    UpdateEmailSettingsBody,
};
pub use external_users::{
    ExternalAuthUsersResponse, ExternalLinkedUserResponse, ExternalServerUserResponse,
    GrantExternalUserBody, JellyfinAuthUsersQuery, MarqueeUserOptionResponse, PlexAuthUsersBody,
};
pub use general::{GeneralSettingsDto, ObservedProxyHeadersDto, ProxyDiagnosticsResponse};
pub use metadata::{
    MetadataSettingsResponse, TestTmdbBody, TestTvdbBody, TvMazeTestResponse,
    UpdateMetadataSettingsBody,
};
pub use mobile::{MobileSettingsResponse, UpdateMobileSettingsBody};

pub(super) fn default_true_dto() -> bool {
    true
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .merge(general::router())
        .merge(auth::router())
        .merge(external_users::router())
        .merge(automation::router())
        .merge(email::router())
        .merge(metadata::router())
        .merge(mobile::router())
}

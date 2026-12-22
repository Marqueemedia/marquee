//! Media server and notification channel HTTP routes (`/media-servers/*`, `/notifications/*`).
//!
//! Splits the two independent integration resource groups into cohesive submodules (`media_servers`
//! and `notifications`) while preserving a unified `router()` and DTO re-exports for OpenAPI.
//! Does *not* own business rules, encryption, or external API dispatch (`marquee-core`).

mod media_servers;
mod notifications;

use std::sync::Arc;

use utoipa_axum::router::OpenApiRouter;

use crate::middleware::ServerState;

pub use media_servers::{
    MediaServerRefreshOutcomeResponse, MediaServerResponse, RefreshMediaServerBody,
    SaveMediaServerBody,
};
pub use notifications::{
    ChannelSecretBody, NotificationChannelResponse, SaveNotificationChannelBody,
};

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .merge(media_servers::router())
        .merge(notifications::router())
}

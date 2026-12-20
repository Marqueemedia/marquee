mod dto;
mod handlers;
mod request_media;

use std::sync::Arc;

use utoipa_axum::{router::OpenApiRouter, routes};

use crate::middleware::ServerState;

pub use dto::*;

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(handlers::list_media))
        .routes(routes!(request_media::request_media))
        .routes(routes!(handlers::upsert_movie))
        .routes(routes!(handlers::upsert_series))
        .routes(routes!(handlers::list_genres))
        .routes(routes!(
            handlers::get_media_item,
            handlers::update_media_item,
            handlers::delete_media_item
        ))
        .routes(routes!(handlers::sync_media_episodes))
        .routes(routes!(handlers::rescan_media_item))
        .routes(routes!(handlers::list_episodes))
        .routes(routes!(handlers::get_episode))
}

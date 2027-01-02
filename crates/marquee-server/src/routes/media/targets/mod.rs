//! Version target, monitoring, bulk edit, and media file route assembly (`/targets/*`, `/files/*`).
//!
//! Composes `dto`, `handlers`, `relocation`, and `files` submodules and re-exports DTO types
//! consumed by `routes::media`. Does *not* own business rules or DB access (delegates to
//! `marquee-core::targets` and `JobEngine`).
//! Invariants: typed RBAC extractors run before `Path`/`Query`/`JsonObject`; reads require
//! `library.view`, writes require `library.manage`, deletions require `library.delete`.

mod dto;
mod files;
mod handlers;
mod relocation;

use std::sync::Arc;

use utoipa_axum::{router::OpenApiRouter, routes};

use crate::middleware::ServerState;

pub use dto::{
    ApplyMonitorPresetBody, BulkEditTargetsBody, CreateTargetBody, DeleteTargetQuery,
    ListTargetsQuery, MediaFileResponse, MoveTargetBody, SetEpisodesMonitoringBody,
    SetSeasonMonitoringBody, TargetEpisodeResponse, UpdateTargetBody, VersionTargetDetailResponse,
    VersionTargetSummaryResponse,
};

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(handlers::create_target))
        .routes(routes!(handlers::list_targets))
        .routes(routes!(handlers::bulk_edit_targets))
        .routes(routes!(
            handlers::get_target,
            handlers::update_target,
            handlers::delete_target
        ))
        .routes(routes!(relocation::move_target))
        .routes(routes!(handlers::apply_target_monitor_preset))
        .routes(routes!(handlers::set_season_monitoring))
        .routes(routes!(handlers::set_episodes_monitoring))
        .routes(routes!(files::list_media_files))
        .routes(routes!(files::rescan_file_path))
        .routes(routes!(
            files::get_media_file,
            files::update_media_file,
            files::delete_media_file
        ))
}

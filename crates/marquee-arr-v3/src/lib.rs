//! Radarr/Sonarr v3 HTTP compatibility bridge mounted under `/api/v3`, `/radarr`, `/sonarr`,
//! and `/arr/library/{library_id}`.
//!
//! Owns module wiring and public re-exports across `auth`, `extractors`, `router`, `activity`,
//! `integrations`, `media`, `quality`, and `system`.
//! Does *not* own business logic or direct SeaORM queries (`marquee-core` services only).
//! Invariant: keeps `/api/v3/*` RBAC at least as strict as `/api/v1/*` and redacts secrets.

#![forbid(unsafe_code)]

mod activity;
mod auth;
mod extractors;
mod integrations;
mod media;
mod quality;
mod router;
mod system;

pub use auth::{ArrClientIp, FailedCredentialLimiter};
pub use extractors::{
    ArrAuditContext, ArrError, ArrFilenamePath, ArrId, ArrMediaCoverPath, ArrPrincipal,
    ArrProxyCoverPath, ArrQuery, ArrRequireAnyCommandPermission, ArrRequireCommandRead,
    ArrRequireLibraryDelete, ArrRequireLibraryManage, ArrRequireLibraryManageAndSystemSettings,
    ArrRequireLibraryView, ArrRequireQueueManage, ArrRequireSessionSystemSettings,
    ArrRequireSystemSettings, ArrScope, ArrScopeExt,
};
pub(crate) use extractors::{
    parse_optional_strict_positive_i64, parse_strict_positive_i64_array, resolve_scope_media_types,
    scope_is_sonarr,
};
pub use media::{
    serve_collection_mediacover, serve_proxy_mediacover, serve_scoped_mediacover,
};
pub use router::{
    ArrVersionInfo, api_version_info, arr_ping, library_scoped_router,
    library_scoped_router_with_limiter, router, router_with_limiter,
};

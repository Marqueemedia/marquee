//! HTTP server crate root for Marquee v2.
//!
//! Exposes the Axum router (`build_router`), OpenAPI 3.1 generator (`openapi_document`),
//! reverse-proxy configuration (`ProxyConfig`), security middleware, SPA serving, and `/api/v1/*` routes.
//! Delegates all business logic, persistence, and integrations to `marquee-core` and `marquee-arr-v3`.

#![forbid(unsafe_code)]

pub mod docs_ui;
pub mod error;
pub mod extractors;
pub mod logging;
pub mod middleware;
pub mod openapi_public;
pub mod proxy;
pub mod router;
pub mod routes;
pub mod spa;

pub use openapi_public::public_openapi_document;
pub use proxy::ProxyConfig;
pub use router::{build_router, openapi_document};

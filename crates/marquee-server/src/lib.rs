pub mod docs_ui;
pub mod error;
pub mod logging;
pub mod middleware;
pub mod proxy;
pub mod router;
pub mod routes;
pub mod spa;

pub use proxy::ProxyConfig;
pub use router::{build_router, openapi_document};

//! OpenAPI (`utoipa::ToSchema`) wire DTOs for requests, policies, invites, watchlists, and account links.
//!
//! Re-exports per-domain DTO submodules (`requests`, `policies`, `invites`, `watchlist`,
//! `account_links`). Does *not* contain route handlers or business validation logic (`marquee-core`).

mod account_links;
mod invites;
mod policies;
mod requests;
mod watchlist;

pub use account_links::*;
pub use invites::*;
pub use policies::*;
pub use requests::*;
pub use watchlist::*;

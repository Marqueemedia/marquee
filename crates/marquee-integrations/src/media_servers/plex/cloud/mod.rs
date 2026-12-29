//! Unified Plex.tv Cloud API client (`PlexTvClient`) and admin discovery store (`PlexDiscoveryStore`).
//!
//! Owns submodule re-exports for `types`, `client`, `discovery`, and `users` covering strong PIN
//! OAuth, user profiles, server discovery, and shared/Home user directories on `https://plex.tv`.
//! Does *not* own PMS local refreshes (`plex::mod`), Watchlist (`plex::watchlist`), or IAM
//! session issuance (`marquee-core::external_auth`).

mod client;
mod discovery;
mod types;
mod users;

#[cfg(test)]
mod tests;

pub use super::headers::DEFAULT_PLEX_TV_BASE_URL;
pub use client::PlexTvClient;
pub use discovery::{
    PlexDiscoveryStore, create_discovery_pin, discover_owned_machine_id, poll_discovery_pin,
};
pub use types::{
    DiscoveredPlexConnection, DiscoveredPlexServer, DiscoveredPlexUser, PlexDiscoveryPinError,
    PlexDiscoveryPollResponse, PlexPinCreated, PlexPinResponse, PlexTvError, PlexUserProfile,
};
pub use users::{fetch_server_users, fetch_server_users_with_token};

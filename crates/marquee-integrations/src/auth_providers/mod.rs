//! Pluggable external authentication HTTP adapters (OIDC; Plex/Jellyfin live in `media_servers`).
//!
//! Owns outbound HTTP protocol adapters for external identity providers so `marquee-core`
//! orchestrates IAM/sessions without depending on `reqwest`.

pub mod oidc;

pub use oidc::{
    OidcDiscoveryDoc, OidcDiscoveryFetch, OidcHttpClient, OidcHttpError, OidcTokenAuthMethod,
    OidcTokenExchangeRequest, OidcTokenResponse,
};

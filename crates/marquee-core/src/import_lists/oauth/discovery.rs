//! OAuth capability discovery for Import List providers.
//!
//! Owns [`ImportListOAuthProviders`] and `ImportListService::get_oauth_providers`, combining
//! direct Plex PIN availability, personal Trakt credentials, and live metadata-relay capability
//! flags cached for 5 minutes in an instance-owned `moka` cache keyed by relay base URL.
//! Does *not* own OAuth start/poll state transitions (`oauth::mod`) or grant persistence (`oauth::grants`).

use serde::{Deserialize, Serialize};

use crate::import_lists::ImportListService;

/// Live OAuth capability flags for Import List providers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportListOAuthProviders {
    /// Always `true` (direct `plex.tv` PIN OAuth requires no relay credentials).
    pub plex: bool,
    /// `true` when personal Trakt Client ID+Secret OR relay Trakt OAuth is enabled.
    pub trakt: bool,
    /// `true` when the metadata relay advertises TMDB v4 OAuth.
    pub tmdb: bool,
    /// `true` when the metadata relay advertises Simkl PIN OAuth.
    pub simkl: bool,
    /// `true` when the metadata relay advertises AniList OAuth.
    pub anilist: bool,
    /// `true` when the metadata relay advertises MyAnimeList OAuth.
    pub myanimelist: bool,
    /// `true` when the metadata relay advertises MDBList Device OAuth.
    pub mdblist: bool,
}

impl ImportListService {
    /// Returns which Import List providers currently support 1-click OAuth (direct Plex PIN,
    /// personal Trakt credentials, and live relay `/oauth/providers` capability flags cached for
    /// 5 minutes per relay base URL). Fails open to `false` if the relay is disabled or unreachable.
    pub async fn get_oauth_providers(&self) -> ImportListOAuthProviders {
        let mut out = ImportListOAuthProviders {
            plex: true,
            ..Default::default()
        };
        if let Ok(client) = self.settings.trakt_client().await
            && client.has_client_secret()
        {
            out.trakt = true;
        }
        if let Ok(Some(relay)) = self.settings.relay_oauth_client().await {
            let cache_key = relay.base_url().to_string();
            let caps = if let Some(cached) = self.oauth_providers_cache.get(&cache_key).await {
                Some(cached)
            } else if let Ok(fetched) = relay.fetch_providers().await {
                self.oauth_providers_cache
                    .insert(cache_key, fetched.clone())
                    .await;
                Some(fetched)
            } else {
                None
            };
            if let Some(caps) = caps {
                out.trakt = out.trakt || caps.trakt;
                out.tmdb = caps.tmdb;
                out.simkl = caps.simkl;
                out.anilist = caps.anilist;
                out.myanimelist = caps.mal;
                out.mdblist = caps.mdblist;
            }
        }
        out
    }
}

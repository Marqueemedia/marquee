//! Configured metadata provider client builders on [`SettingsService`].
//!
//! Owns `trakt_client`, `relay_oauth_client`, `mdblist_client*`, `tmdb_client`, `tvdb_client`,
//! `tvmaze_client`, and `anime_client`. Does *not* own settings validation (`metadata/mod.rs`)
//! or connectivity tests (`metadata/connection_tests.rs`).
//! Invariants: never forwards `metadata_relay_token` to arbitrary custom base URLs.

use secrecy::SecretString;

use marquee_integrations::http::{redact_secrets_in_text, redact_urls_in_text, same_url_origin};
use marquee_integrations::lists::RelayOAuthClient;
use marquee_integrations::metadata::{
    AnimeClient, DEFAULT_TMDB_BASE_URL, DEFAULT_TVDB_BASE_URL, MdbListClient, TmdbClient,
    TmdbPreferences, TraktClient, TvMazeClient, TvdbClient, TvdbPreferences,
};

use crate::error::CoreError;

use super::SettingsService;

impl SettingsService {
    pub async fn trakt_client(&self) -> Result<TraktClient, CoreError> {
        let (meta, secrets) = self.get_metadata_with_secrets().await?;
        let client_id = meta.settings.trakt_client_id.trim();
        if client_id.is_empty() {
            return Err(CoreError::validation(
                "Trakt Client ID is not configured in Settings → Metadata",
                Some("trakt_client_id"),
            ));
        }
        TraktClient::new(
            self.http.clone(),
            meta.settings.trakt_base_url.trim(),
            SecretString::from(client_id.to_string()),
            secrets.trakt_client_secret.clone().map(SecretString::from),
        )
        .map(|c| c.with_resilience(self.http_resilience.clone()))
        .map_err(|e| {
            CoreError::validation(
                redact_secrets_in_text(&e.to_string()),
                Some("trakt_client_id"),
            )
        })
    }

    /// Builds a [`RelayOAuthClient`] for the configured metadata relay when `use_marquee_relay`
    /// is enabled and a relay base URL is available. Returns `Ok(None)` when the relay is disabled.
    pub async fn relay_oauth_client(&self) -> Result<Option<RelayOAuthClient>, CoreError> {
        let meta = self.get_metadata().await?;
        if !meta.settings.use_marquee_relay {
            return Ok(None);
        }
        let Some(relay_root) = self.relay.metadata_relay_url.as_deref() else {
            return Ok(None);
        };
        let client = RelayOAuthClient::new(
            self.http.clone(),
            relay_root,
            self.relay.metadata_relay_token.clone(),
        )
        .map(|c| c.with_resilience(self.http_resilience.clone()))
        .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
        Ok(Some(client))
    }

    pub async fn mdblist_client(&self) -> Result<MdbListClient, CoreError> {
        self.mdblist_client_with_key(None).await
    }

    pub async fn mdblist_client_with_key(
        &self,
        override_api_key: Option<&str>,
    ) -> Result<MdbListClient, CoreError> {
        let (meta, secrets) = self.get_metadata_with_secrets().await?;
        let key = match override_api_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(k) => k.to_string(),
            None => secrets.mdblist_api_key.clone().ok_or_else(|| {
                CoreError::validation(
                    "MDBList API key is not configured",
                    Some("mdblist_api_key"),
                )
            })?,
        };
        // OAuth-connected MDBList lists store a JSON bundle `{"access_token": "..."}` in `secret_enc`
        // and authenticate via `Authorization: Bearer` instead of `?apikey=`.
        if key.starts_with('{')
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&key)
            && let Some(token) = val
                .get("access_token")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return MdbListClient::new_oauth_bearer(
                self.http.clone(),
                meta.settings.mdblist_base_url.trim(),
                SecretString::from(token.to_string()),
            )
            .map(|c| c.with_resilience(self.http_resilience.clone()))
            .map_err(|e| {
                CoreError::validation(
                    redact_secrets_in_text(&e.to_string()),
                    Some("mdblist_api_key"),
                )
            });
        }
        MdbListClient::new(
            self.http.clone(),
            meta.settings.mdblist_base_url.trim(),
            SecretString::from(key),
        )
        .map(|c| c.with_resilience(self.http_resilience.clone()))
        .map_err(|e| {
            CoreError::validation(
                redact_secrets_in_text(&e.to_string()),
                Some("mdblist_api_key"),
            )
        })
    }

    pub(crate) async fn tmdb_client(&self) -> Result<TmdbClient, CoreError> {
        let (meta, secrets) = self.get_metadata_with_secrets().await?;
        let prefs = TmdbPreferences {
            language: meta.settings.language.clone(),
            region: meta.settings.region.clone(),
            include_adult: meta.settings.include_adult,
        };
        if let Some(key) = secrets
            .tmdb_api_key
            .clone()
            .filter(|s| !s.trim().is_empty())
        {
            return TmdbClient::new(
                self.http.clone(),
                meta.settings.tmdb_base_url.trim(),
                SecretString::from(key),
                prefs,
            )
            .map(|c| c.with_resilience(self.http_resilience.clone()))
            .map_err(|e| {
                CoreError::validation(
                    redact_secrets_in_text(&e.to_string()),
                    Some("tmdb_api_key"),
                )
            });
        }
        let custom_url = meta.settings.tmdb_base_url.trim();
        if !custom_url.is_empty() && !same_url_origin(custom_url, DEFAULT_TMDB_BASE_URL) {
            return TmdbClient::new_relay(self.http.clone(), custom_url, prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| {
                    CoreError::validation(
                        redact_secrets_in_text(&e.to_string()),
                        Some("tmdb_base_url"),
                    )
                });
        }
        if meta.settings.use_marquee_relay
            && let Some(relay_root) = self.relay.metadata_relay_url.as_deref()
        {
            let relay_url = format!("{}/3", relay_root.trim_end_matches('/'));
            return TmdbClient::new_relay(self.http.clone(), relay_url, prefs)
                .map(|c| {
                    c.with_relay_bearer_token(self.relay.metadata_relay_token.clone())
                        .with_resilience(self.http_resilience.clone())
                })
                .map_err(|e| {
                    CoreError::validation(
                        redact_secrets_in_text(&e.to_string()),
                        Some("tmdb_base_url"),
                    )
                });
        }
        Err(CoreError::validation(
            "TMDB API key is not configured",
            Some("tmdb_api_key"),
        ))
    }

    pub(crate) async fn tvdb_client(&self) -> Result<TvdbClient, CoreError> {
        let (meta, secrets) = self.get_metadata_with_secrets().await?;
        let prefs = TvdbPreferences {
            language: meta.settings.language.clone(),
            region: meta.settings.region.clone(),
            prefer_english_titles: meta.settings.prefer_english_titles,
        };
        if let Some(key) = secrets
            .tvdb_api_key
            .clone()
            .filter(|s| !s.trim().is_empty())
        {
            return TvdbClient::new(
                self.http.clone(),
                meta.settings.tvdb_base_url.trim(),
                SecretString::from(key),
                secrets.tvdb_pin.clone().map(SecretString::from),
            )
            .map(|c| {
                c.with_preferences(prefs)
                    .with_resilience(self.http_resilience.clone())
            })
            .map_err(|e| {
                CoreError::validation(
                    redact_secrets_in_text(&e.to_string()),
                    Some("tvdb_api_key"),
                )
            });
        }
        let custom_url = meta.settings.tvdb_base_url.trim();
        if !custom_url.is_empty() && !same_url_origin(custom_url, DEFAULT_TVDB_BASE_URL) {
            return TvdbClient::new_relay(self.http.clone(), custom_url, prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| {
                    CoreError::validation(
                        redact_secrets_in_text(&e.to_string()),
                        Some("tvdb_base_url"),
                    )
                });
        }
        if meta.settings.use_marquee_relay
            && let Some(relay_root) = self.relay.metadata_relay_url.as_deref()
        {
            let relay_url = format!("{}/v4", relay_root.trim_end_matches('/'));
            return TvdbClient::new_relay(self.http.clone(), relay_url, prefs)
                .map(|c| {
                    c.with_relay_bearer_token(self.relay.metadata_relay_token.clone())
                        .with_resilience(self.http_resilience.clone())
                })
                .map_err(|e| {
                    CoreError::validation(
                        redact_secrets_in_text(&e.to_string()),
                        Some("tvdb_base_url"),
                    )
                });
        }
        Err(CoreError::validation(
            "TVDB API key is not configured",
            Some("tvdb_api_key"),
        ))
    }

    pub fn tvmaze_client(&self) -> Result<TvMazeClient, CoreError> {
        TvMazeClient::new(self.http.clone(), "")
            .map(|c| c.with_resilience(self.http_resilience.clone()))
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))
    }

    pub fn anime_client(&self) -> Result<AnimeClient, CoreError> {
        Ok(self.shared_anime_client.clone())
    }
}

//! Live connectivity tests for configured or overridden metadata providers.
//!
//! Owns `test_trakt_with_overrides`, `test_mdblist_with_url`, `test_tmdb*`, `test_tvdb*`, and
//! `test_tvmaze` on [`SettingsService`]. Does *not* own settings persistence (`metadata/mod.rs`).
//! Invariants: refuses to send stored credentials to a different override URL origin and redacts
//! secrets from external error messages.

use secrecy::SecretString;

use marquee_integrations::http::{redact_secrets_in_text, redact_urls_in_text, same_url_origin};
use marquee_integrations::metadata::{
    DEFAULT_MDBLIST_BASE_URL, DEFAULT_TMDB_BASE_URL, DEFAULT_TRAKT_BASE_URL, DEFAULT_TVDB_BASE_URL,
    MdbListClient, MdbListTestOutcome, TmdbClient, TmdbPreferences, TmdbTestOutcome, TraktClient,
    TraktTestOutcome, TvMazeClient, TvdbClient, TvdbPreferences, TvdbTestOutcome,
};

use crate::error::CoreError;

use super::super::{TvMazeTestOutcome, validate_clean_url};
use super::SettingsService;

impl SettingsService {
    pub async fn test_trakt_with_overrides(
        &self,
        override_client_id: Option<&str>,
        override_client_secret: Option<&str>,
        override_base_url: Option<&str>,
    ) -> Result<TraktTestOutcome, CoreError> {
        let (meta, secrets) = self.get_metadata_with_secrets().await?;
        let explicit_id = override_client_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let explicit_secret = override_client_secret
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let using_saved_secret = explicit_secret.is_none()
            && secrets
                .trakt_client_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        let client_id = explicit_id
            .or_else(|| {
                let s = meta.settings.trakt_client_id.trim();
                (!s.is_empty()).then(|| s.to_string())
            })
            .ok_or_else(|| {
                CoreError::validation("Trakt Client ID is not configured", Some("trakt_client_id"))
            })?;
        let client_secret = explicit_secret.or(secrets.trakt_client_secret.clone());
        let override_url = override_base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| validate_clean_url(u, "trakt_base_url"))
            .transpose()?;
        if using_saved_secret && let Some(ref candidate_url) = override_url {
            let saved_effective = if meta.settings.trakt_base_url.trim().is_empty() {
                DEFAULT_TRAKT_BASE_URL
            } else {
                meta.settings.trakt_base_url.trim()
            };
            if !same_url_origin(candidate_url, saved_effective) {
                return Err(CoreError::validation(
                    "Refusing to send stored Trakt Client Secret to a different base URL origin; provide client_secret explicitly",
                    Some("trakt_base_url"),
                ));
            }
        }
        let base_url = override_url
            .as_deref()
            .unwrap_or(meta.settings.trakt_base_url.trim());
        let client = TraktClient::new(
            self.http.clone(),
            base_url,
            SecretString::from(client_id),
            client_secret.map(SecretString::from),
        )
        .map(|c| c.with_resilience(self.http_resilience.clone()))
        .map_err(|e| {
            CoreError::validation(
                redact_secrets_in_text(&e.to_string()),
                Some("trakt_client_id"),
            )
        })?;
        client
            .test_connection(None)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }

    pub async fn test_mdblist_with_url(
        &self,
        override_api_key: Option<&str>,
        override_base_url: Option<&str>,
    ) -> Result<MdbListTestOutcome, CoreError> {
        let (meta, secrets) = self.get_metadata_with_secrets().await?;
        let explicit_key = override_api_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let using_saved_secret = explicit_key.is_none();
        let key = explicit_key
            .or(secrets.mdblist_api_key.clone())
            .ok_or_else(|| {
                CoreError::validation("MDBList API key is not configured", Some("mdblist_api_key"))
            })?;
        let override_url = override_base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| validate_clean_url(u, "mdblist_base_url"))
            .transpose()?;
        if using_saved_secret && let Some(ref candidate_url) = override_url {
            let saved_effective = if meta.settings.mdblist_base_url.trim().is_empty() {
                DEFAULT_MDBLIST_BASE_URL
            } else {
                meta.settings.mdblist_base_url.trim()
            };
            if !same_url_origin(candidate_url, saved_effective) {
                return Err(CoreError::validation(
                    "Refusing to send stored MDBList API key to a different base URL origin; provide api_key explicitly",
                    Some("mdblist_base_url"),
                ));
            }
        }
        let base_url = override_url
            .as_deref()
            .unwrap_or(meta.settings.mdblist_base_url.trim());
        let client = MdbListClient::new(self.http.clone(), base_url, SecretString::from(key))
            .map(|c| c.with_resilience(self.http_resilience.clone()))
            .map_err(|e| {
                CoreError::validation(
                    redact_secrets_in_text(&e.to_string()),
                    Some("mdblist_api_key"),
                )
            })?;
        client
            .test_connection()
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }

    pub async fn test_tmdb(
        &self,
        override_api_key: Option<&str>,
    ) -> Result<TmdbTestOutcome, CoreError> {
        self.test_tmdb_with_url(override_api_key, None).await
    }

    pub async fn test_tmdb_with_url(
        &self,
        override_api_key: Option<&str>,
        override_base_url: Option<&str>,
    ) -> Result<TmdbTestOutcome, CoreError> {
        let (meta, secrets) = self.get_metadata_with_secrets().await?;
        let explicit_key = override_api_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let stored_key = secrets
            .tmdb_api_key
            .clone()
            .filter(|s| !s.trim().is_empty());
        let using_saved_secret = explicit_key.is_none() && stored_key.is_some();
        let override_url = override_base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| validate_clean_url(u, "tmdb_base_url"))
            .transpose()?;
        if using_saved_secret && let Some(ref candidate_url) = override_url {
            let saved_effective = if meta.settings.tmdb_base_url.trim().is_empty() {
                DEFAULT_TMDB_BASE_URL
            } else {
                meta.settings.tmdb_base_url.trim()
            };
            if !same_url_origin(candidate_url, saved_effective) {
                return Err(CoreError::validation(
                    "Refusing to send stored TMDB API key to a different base URL origin; provide api_key explicitly",
                    Some("tmdb_base_url"),
                ));
            }
        }
        let prefs = TmdbPreferences {
            language: meta.settings.language.clone(),
            region: meta.settings.region.clone(),
            include_adult: meta.settings.include_adult,
        };
        let client = if let Some(key) = explicit_key.or(stored_key) {
            let base_url = override_url
                .as_deref()
                .unwrap_or(meta.settings.tmdb_base_url.trim());
            TmdbClient::new(self.http.clone(), base_url, SecretString::from(key), prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| {
                    CoreError::validation(
                        redact_secrets_in_text(&e.to_string()),
                        Some("tmdb_api_key"),
                    )
                })?
        } else if let Some(custom) = override_url
            .as_deref()
            .filter(|u| !same_url_origin(u, DEFAULT_TMDB_BASE_URL))
            .or_else(|| {
                let saved = meta.settings.tmdb_base_url.trim();
                (!saved.is_empty() && !same_url_origin(saved, DEFAULT_TMDB_BASE_URL))
                    .then_some(saved)
            })
        {
            TmdbClient::new_relay(self.http.clone(), custom, prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| {
                    CoreError::validation(
                        redact_secrets_in_text(&e.to_string()),
                        Some("tmdb_base_url"),
                    )
                })?
        } else if meta.settings.use_marquee_relay
            && let Some(relay_root) = self.relay.metadata_relay_url.as_deref()
        {
            let relay_url = format!("{}/3", relay_root.trim_end_matches('/'));
            TmdbClient::new_relay(self.http.clone(), relay_url, prefs)
                .map(|c| {
                    c.with_relay_bearer_token(self.relay.metadata_relay_token.clone())
                        .with_resilience(self.http_resilience.clone())
                })
                .map_err(|e| {
                    CoreError::validation(
                        redact_secrets_in_text(&e.to_string()),
                        Some("tmdb_base_url"),
                    )
                })?
        } else {
            return Err(CoreError::validation(
                "TMDB API key is not configured",
                Some("tmdb_api_key"),
            ));
        };
        client
            .test_connection()
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }

    pub async fn test_tvdb(
        &self,
        override_api_key: Option<&str>,
        override_pin: Option<&str>,
    ) -> Result<TvdbTestOutcome, CoreError> {
        self.test_tvdb_with_url(override_api_key, override_pin, None)
            .await
    }

    pub async fn test_tvdb_with_url(
        &self,
        override_api_key: Option<&str>,
        override_pin: Option<&str>,
        override_base_url: Option<&str>,
    ) -> Result<TvdbTestOutcome, CoreError> {
        let (meta, secrets) = self.get_metadata_with_secrets().await?;
        let explicit_key = override_api_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let explicit_pin = override_pin
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let stored_key = secrets
            .tvdb_api_key
            .clone()
            .filter(|s| !s.trim().is_empty());
        let stored_pin = secrets.tvdb_pin.clone().filter(|s| !s.trim().is_empty());
        let using_saved_secret = (explicit_key.is_none() && stored_key.is_some())
            || (explicit_pin.is_none() && stored_pin.is_some());
        let override_url = override_base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| validate_clean_url(u, "tvdb_base_url"))
            .transpose()?;
        if using_saved_secret && let Some(ref candidate_url) = override_url {
            let saved_effective = if meta.settings.tvdb_base_url.trim().is_empty() {
                DEFAULT_TVDB_BASE_URL
            } else {
                meta.settings.tvdb_base_url.trim()
            };
            if !same_url_origin(candidate_url, saved_effective) {
                return Err(CoreError::validation(
                    "Refusing to send stored TVDB credentials to a different base URL origin; provide api_key explicitly",
                    Some("tvdb_base_url"),
                ));
            }
        }
        let prefs = TvdbPreferences {
            language: meta.settings.language.clone(),
            region: meta.settings.region.clone(),
            prefer_english_titles: meta.settings.prefer_english_titles,
        };
        let client = if let Some(key) = explicit_key.or(stored_key) {
            let pin = explicit_pin.or(stored_pin);
            let base_url = override_url
                .as_deref()
                .unwrap_or(meta.settings.tvdb_base_url.trim());
            TvdbClient::new(
                self.http.clone(),
                base_url,
                SecretString::from(key),
                pin.map(SecretString::from),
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
            })?
        } else if let Some(custom) = override_url
            .as_deref()
            .filter(|u| !same_url_origin(u, DEFAULT_TVDB_BASE_URL))
            .or_else(|| {
                let saved = meta.settings.tvdb_base_url.trim();
                (!saved.is_empty() && !same_url_origin(saved, DEFAULT_TVDB_BASE_URL))
                    .then_some(saved)
            })
        {
            TvdbClient::new_relay(self.http.clone(), custom, prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| {
                    CoreError::validation(
                        redact_secrets_in_text(&e.to_string()),
                        Some("tvdb_base_url"),
                    )
                })?
        } else if meta.settings.use_marquee_relay
            && let Some(relay_root) = self.relay.metadata_relay_url.as_deref()
        {
            let relay_url = format!("{}/v4", relay_root.trim_end_matches('/'));
            TvdbClient::new_relay(self.http.clone(), relay_url, prefs)
                .map(|c| {
                    c.with_relay_bearer_token(self.relay.metadata_relay_token.clone())
                        .with_resilience(self.http_resilience.clone())
                })
                .map_err(|e| {
                    CoreError::validation(
                        redact_secrets_in_text(&e.to_string()),
                        Some("tvdb_base_url"),
                    )
                })?
        } else {
            return Err(CoreError::validation(
                "TVDB API key is not configured",
                Some("tvdb_api_key"),
            ));
        };
        client
            .test_connection()
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }

    pub async fn test_tvmaze(&self) -> Result<TvMazeTestOutcome, CoreError> {
        let client = TvMazeClient::new(self.http.clone(), "")
            .map(|c| c.with_resilience(self.http_resilience.clone()))
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;
        let latency_ms = client
            .test_connection()
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;
        Ok(TvMazeTestOutcome {
            ok: true,
            latency_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use marquee_db::DbPools;
    use marquee_integrations::http::HttpClientFactory;
    use tempfile::TempDir;

    use super::*;
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKey;

    #[tokio::test]
    async fn metadata_connection_tests_reject_credential_bearing_override_urls() {
        let dir = TempDir::new().unwrap();
        let url = marquee_db::pools::sqlite_url_for_path(&dir.path().join("meta_conn.sqlite"));
        let db = DbPools::connect_and_migrate(&url).await.unwrap();
        let config = ConfigStore::new(db, Arc::new(SecretKey::ephemeral_for_tests()));
        let svc = SettingsService::new(config, HttpClientFactory::new_default());

        let bad = "https://user:pass@evil.example";
        assert!(matches!(
            svc.test_tmdb_with_url(Some("key"), Some(bad)).await,
            Err(CoreError::Validation { field: Some(f), .. }) if f == "tmdb_base_url"
        ));
        assert!(matches!(
            svc.test_tvdb_with_url(Some("key"), None, Some(bad)).await,
            Err(CoreError::Validation { field: Some(f), .. }) if f == "tvdb_base_url"
        ));
        assert!(matches!(
            svc.test_mdblist_with_url(Some("key"), Some(bad)).await,
            Err(CoreError::Validation { field: Some(f), .. }) if f == "mdblist_base_url"
        ));
        assert!(matches!(
            svc.test_trakt_with_overrides(Some("cid"), None, Some(bad)).await,
            Err(CoreError::Validation { field: Some(f), .. }) if f == "trakt_base_url"
        ));
    }
}

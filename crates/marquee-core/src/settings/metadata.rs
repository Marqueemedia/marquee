//! Metadata settings persistence and provider client builders/testers on [`SettingsService`].
//!
//! Owns TMDB/TVDB/TVMaze/MDBList/Trakt/Anime settings validation, encrypted API-key handling,
//! and live connection tests. Does *not* own HTTP ETag caching (`crate::http_cache`) or
//! catalog sync job handlers (`crate::catalog::sync_jobs`).

use std::str::FromStr;

use secrecy::SecretString;

use marquee_domain::EpisodeOrdering;
use marquee_integrations::http::{redact_secrets_in_text, redact_urls_in_text, same_url_origin};
use marquee_integrations::lists::RelayOAuthClient;
use marquee_integrations::metadata::{
    AnimeClient, DEFAULT_MDBLIST_BASE_URL, DEFAULT_TMDB_BASE_URL, DEFAULT_TRAKT_BASE_URL,
    DEFAULT_TVDB_BASE_URL, MdbListClient, MdbListTestOutcome, TmdbClient, TmdbPreferences,
    TmdbTestOutcome, TraktClient, TraktTestOutcome, TvMazeClient, TvdbClient, TvdbPreferences,
    TvdbTestOutcome,
};

use crate::error::CoreError;

use super::{
    CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS, MetadataSecrets, MetadataSettings,
    MetadataSettingsView, SCHEMA_VERSION, SettingsService, TvMazeTestOutcome,
    UpdateMetadataSettingsInput, validate_clean_url,
};

impl SettingsService {
    fn build_metadata_view(
        &self,
        settings: MetadataSettings,
        secrets: &MetadataSecrets,
    ) -> MetadataSettingsView {
        let has_tmdb_api_key = secrets
            .tmdb_api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_tvdb_api_key = secrets
            .tvdb_api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_tvdb_pin = secrets
            .tvdb_pin
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_mdblist_api_key = secrets
            .mdblist_api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_trakt_client_secret = secrets
            .trakt_client_secret
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        let relay_available = self
            .metadata_relay_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        let tmdb_mode = if has_tmdb_api_key {
            "api_key"
        } else if !settings.tmdb_base_url.trim().is_empty()
            && !same_url_origin(settings.tmdb_base_url.trim(), DEFAULT_TMDB_BASE_URL)
        {
            "custom_relay"
        } else if settings.use_marquee_relay && relay_available {
            "relay"
        } else {
            "disabled"
        };

        let tvdb_mode = if has_tvdb_api_key {
            "api_key"
        } else if !settings.tvdb_base_url.trim().is_empty()
            && !same_url_origin(settings.tvdb_base_url.trim(), DEFAULT_TVDB_BASE_URL)
        {
            "custom_relay"
        } else if settings.use_marquee_relay && relay_available {
            "relay"
        } else {
            "disabled"
        };

        MetadataSettingsView {
            settings,
            has_tmdb_api_key,
            has_tvdb_api_key,
            has_tvdb_pin,
            has_mdblist_api_key,
            has_trakt_client_secret,
            relay_available,
            tmdb_mode: tmdb_mode.to_string(),
            tvdb_mode: tvdb_mode.to_string(),
        }
    }

    pub async fn get_metadata_secrets(&self) -> Result<MetadataSecrets, CoreError> {
        Ok(self
            .config
            .get_json::<MetadataSecrets>(CONFIG_KEY_METADATA_SECRETS)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn get_metadata(&self) -> Result<MetadataSettingsView, CoreError> {
        let saved = self
            .config
            .get_json::<MetadataSettings>(CONFIG_KEY_METADATA)
            .await?
            .map(|(_, v)| v);
        let secrets = self.get_metadata_secrets().await?;
        let mut settings = saved.clone().unwrap_or_default();
        // On a fresh install (no saved metadata settings yet) when the built-in relay is active,
        // default new TV series to `tvdb_aired` automatically.
        if saved.is_none()
            && settings.use_marquee_relay
            && self.metadata_relay_url.is_some()
            && secrets
                .tvdb_api_key
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        {
            settings.default_episode_ordering = EpisodeOrdering::TvdbAired.as_str().to_string();
        }
        Ok(self.build_metadata_view(settings, &secrets))
    }

    /// Resolves the instance's configured default episode ordering for newly added TV/Anime items.
    pub async fn default_episode_ordering(&self) -> EpisodeOrdering {
        let Ok(meta) = self.get_metadata().await else {
            return EpisodeOrdering::TmdbAired;
        };
        EpisodeOrdering::from_str(meta.settings.default_episode_ordering.trim())
            .unwrap_or(EpisodeOrdering::TmdbAired)
    }

    pub async fn update_metadata(
        &self,
        mut input: UpdateMetadataSettingsInput,
    ) -> Result<MetadataSettingsView, CoreError> {
        input.settings.language = input.settings.language.trim().to_string();
        if input.settings.language.is_empty() {
            input.settings.language = "en-US".to_string();
        }
        if input.settings.language.len() > 32
            || input.settings.language.chars().any(char::is_control)
        {
            return Err(CoreError::validation(
                "Invalid metadata language",
                Some("language"),
            ));
        }

        input.settings.region = input.settings.region.trim().to_string();
        if input.settings.region.is_empty() {
            input.settings.region = "US".to_string();
        }
        if input.settings.region.len() > 16 || input.settings.region.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Invalid metadata region",
                Some("region"),
            ));
        }

        let ordering = input.settings.default_episode_ordering.trim();
        if ordering.is_empty() {
            input.settings.default_episode_ordering = EpisodeOrdering::TmdbAired.as_str().to_string();
        } else {
            let parsed = EpisodeOrdering::from_str(ordering).map_err(|_| {
                CoreError::validation(
                    format!("Unsupported default_episode_ordering '{ordering}'"),
                    Some("default_episode_ordering"),
                )
            })?;
            input.settings.default_episode_ordering = parsed.as_str().to_string();
        }

        input.settings.tmdb_base_url = input.settings.tmdb_base_url.trim().to_string();
        if !input.settings.tmdb_base_url.is_empty() {
            input.settings.tmdb_base_url =
                validate_clean_url(&input.settings.tmdb_base_url, "tmdb_base_url")?;
        }
        input.settings.tvdb_base_url = input.settings.tvdb_base_url.trim().to_string();
        if !input.settings.tvdb_base_url.is_empty() {
            input.settings.tvdb_base_url =
                validate_clean_url(&input.settings.tvdb_base_url, "tvdb_base_url")?;
        }
        input.settings.mdblist_base_url = input.settings.mdblist_base_url.trim().to_string();
        if !input.settings.mdblist_base_url.is_empty() {
            input.settings.mdblist_base_url =
                validate_clean_url(&input.settings.mdblist_base_url, "mdblist_base_url")?;
        }
        input.settings.mdblist_daily_request_budget =
            input.settings.mdblist_daily_request_budget.clamp(50, 50_000);
        input.settings.mdblist_ratings_ttl_days =
            input.settings.mdblist_ratings_ttl_days.clamp(1, 90);
        input.settings.trakt_base_url = input.settings.trakt_base_url.trim().to_string();
        if !input.settings.trakt_base_url.is_empty() {
            input.settings.trakt_base_url =
                validate_clean_url(&input.settings.trakt_base_url, "trakt_base_url")?;
        }
        input.settings.trakt_client_id = input.settings.trakt_client_id.trim().to_string();
        if input.settings.trakt_client_id.len() > 256
            || input.settings.trakt_client_id.chars().any(char::is_control)
        {
            return Err(CoreError::validation(
                "Invalid trakt_client_id",
                Some("trakt_client_id"),
            ));
        }

        let prev = self.get_metadata().await?;
        let mut secrets = self.get_metadata_secrets().await?;

        let prev_tmdb_effective = if prev.settings.tmdb_base_url.trim().is_empty() {
            DEFAULT_TMDB_BASE_URL
        } else {
            prev.settings.tmdb_base_url.trim()
        };
        let next_tmdb_effective = if input.settings.tmdb_base_url.is_empty() {
            DEFAULT_TMDB_BASE_URL
        } else {
            input.settings.tmdb_base_url.as_str()
        };
        if input.tmdb_api_key.is_none()
            && secrets
                .tmdb_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && !same_url_origin(prev_tmdb_effective, next_tmdb_effective)
        {
            return Err(CoreError::validation(
                "Changing tmdb_base_url origin requires providing a new tmdb_api_key or clearing it explicitly",
                Some("tmdb_api_key"),
            ));
        }

        let prev_tvdb_effective = if prev.settings.tvdb_base_url.trim().is_empty() {
            DEFAULT_TVDB_BASE_URL
        } else {
            prev.settings.tvdb_base_url.trim()
        };
        let next_tvdb_effective = if input.settings.tvdb_base_url.is_empty() {
            DEFAULT_TVDB_BASE_URL
        } else {
            input.settings.tvdb_base_url.as_str()
        };
        let has_stored_tvdb_key = secrets
            .tvdb_api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_stored_tvdb_pin = secrets
            .tvdb_pin
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !same_url_origin(prev_tvdb_effective, next_tvdb_effective)
            && ((input.tvdb_api_key.is_none() && has_stored_tvdb_key)
                || (input.tvdb_pin.is_none() && has_stored_tvdb_pin))
        {
            return Err(CoreError::validation(
                "Changing tvdb_base_url origin requires providing new TVDB credentials or clearing them explicitly",
                Some("tvdb_api_key"),
            ));
        }

        let prev_mdblist_effective = if prev.settings.mdblist_base_url.trim().is_empty() {
            DEFAULT_MDBLIST_BASE_URL
        } else {
            prev.settings.mdblist_base_url.trim()
        };
        let next_mdblist_effective = if input.settings.mdblist_base_url.is_empty() {
            DEFAULT_MDBLIST_BASE_URL
        } else {
            input.settings.mdblist_base_url.as_str()
        };
        if input.mdblist_api_key.is_none()
            && secrets
                .mdblist_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && !same_url_origin(prev_mdblist_effective, next_mdblist_effective)
        {
            return Err(CoreError::validation(
                "Changing mdblist_base_url origin requires providing a new mdblist_api_key or clearing it explicitly",
                Some("mdblist_api_key"),
            ));
        }

        let prev_trakt_effective = if prev.settings.trakt_base_url.trim().is_empty() {
            DEFAULT_TRAKT_BASE_URL
        } else {
            prev.settings.trakt_base_url.trim()
        };
        let next_trakt_effective = if input.settings.trakt_base_url.is_empty() {
            DEFAULT_TRAKT_BASE_URL
        } else {
            input.settings.trakt_base_url.as_str()
        };
        if input.trakt_client_secret.is_none()
            && secrets
                .trakt_client_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && !same_url_origin(prev_trakt_effective, next_trakt_effective)
        {
            return Err(CoreError::validation(
                "Changing trakt_base_url origin requires providing a new trakt_client_secret or clearing it explicitly",
                Some("trakt_client_secret"),
            ));
        }

        let mut secrets_changed = false;
        if let Some(raw) = input.tmdb_api_key {
            let trimmed = raw.trim().to_string();
            secrets.tmdb_api_key = (!trimmed.is_empty()).then_some(trimmed);
            secrets_changed = true;
        }
        if let Some(raw) = input.tvdb_api_key {
            let trimmed = raw.trim().to_string();
            let clearing_key = trimmed.is_empty();
            secrets.tvdb_api_key = (!clearing_key).then_some(trimmed);
            // Clearing TVDB API key also clears any orphaned Subscriber PIN unless a new PIN was supplied.
            if clearing_key && input.tvdb_pin.is_none() {
                secrets.tvdb_pin = None;
            }
            secrets_changed = true;
        }
        if let Some(raw) = input.tvdb_pin {
            let trimmed = raw.trim().to_string();
            secrets.tvdb_pin = (!trimmed.is_empty()).then_some(trimmed);
            secrets_changed = true;
        }
        if let Some(raw) = input.mdblist_api_key {
            let trimmed = raw.trim().to_string();
            secrets.mdblist_api_key = (!trimmed.is_empty()).then_some(trimmed);
            secrets_changed = true;
        }
        if let Some(raw) = input.trakt_client_secret {
            let trimmed = raw.trim().to_string();
            secrets.trakt_client_secret = (!trimmed.is_empty()).then_some(trimmed);
            secrets_changed = true;
        }
        if secrets_changed {
            self.config
                .set_json_and_secret_json(
                    CONFIG_KEY_METADATA,
                    &input.settings,
                    CONFIG_KEY_METADATA_SECRETS,
                    &secrets,
                    SCHEMA_VERSION,
                )
                .await?;
        } else {
            self.config
                .set_json(CONFIG_KEY_METADATA, &input.settings, SCHEMA_VERSION)
                .await?;
        }

        Ok(self.build_metadata_view(input.settings, &secrets))
    }

    pub async fn trakt_client(&self) -> Result<TraktClient, CoreError> {
        let meta = self.get_metadata().await?;
        let secrets = self.get_metadata_secrets().await?;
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
        .map_err(|e| CoreError::validation(e.to_string(), Some("trakt_client_id")))
    }

    pub async fn test_trakt_with_overrides(
        &self,
        override_client_id: Option<&str>,
        override_client_secret: Option<&str>,
        override_base_url: Option<&str>,
    ) -> Result<TraktTestOutcome, CoreError> {
        let meta = self.get_metadata().await?;
        let secrets = self.get_metadata_secrets().await?;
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
        let override_url = override_base_url.map(str::trim).filter(|s| !s.is_empty());
        if using_saved_secret && let Some(candidate_url) = override_url {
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
        let base_url = override_url.unwrap_or(meta.settings.trakt_base_url.trim());
        let client = TraktClient::new(
            self.http.clone(),
            base_url,
            SecretString::from(client_id),
            client_secret.map(SecretString::from),
        )
        .map(|c| c.with_resilience(self.http_resilience.clone()))
        .map_err(|e| CoreError::validation(e.to_string(), Some("trakt_client_id")))?;
        client
            .test_connection(None)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }

    /// Builds a [`RelayOAuthClient`] for the configured metadata relay when `use_marquee_relay`
    /// is enabled and a relay base URL is available. Returns `Ok(None)` when the relay is disabled.
    pub async fn relay_oauth_client(&self) -> Result<Option<RelayOAuthClient>, CoreError> {
        let meta = self.get_metadata().await?;
        if !meta.settings.use_marquee_relay {
            return Ok(None);
        }
        let Some(relay_root) = self.metadata_relay_url.as_deref() else {
            return Ok(None);
        };
        let client = RelayOAuthClient::new(
            self.http.clone(),
            relay_root,
            (*self.metadata_relay_token).clone(),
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
        let meta = self.get_metadata().await?;
        let key = match override_api_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(k) => k.to_string(),
            None => {
                let secrets = self.get_metadata_secrets().await?;
                secrets.mdblist_api_key.clone().ok_or_else(|| {
                    CoreError::validation(
                        "MDBList API key is not configured",
                        Some("mdblist_api_key"),
                    )
                })?
            }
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
            .map_err(|e| CoreError::validation(e.to_string(), Some("mdblist_api_key")));
        }
        MdbListClient::new(
            self.http.clone(),
            meta.settings.mdblist_base_url.trim(),
            SecretString::from(key),
        )
        .map(|c| c.with_resilience(self.http_resilience.clone()))
        .map_err(|e| CoreError::validation(e.to_string(), Some("mdblist_api_key")))
    }

    pub async fn test_mdblist_with_url(
        &self,
        override_api_key: Option<&str>,
        override_base_url: Option<&str>,
    ) -> Result<MdbListTestOutcome, CoreError> {
        let meta = self.get_metadata().await?;
        let secrets = self.get_metadata_secrets().await?;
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
        let override_url = override_base_url.map(str::trim).filter(|s| !s.is_empty());
        if using_saved_secret && let Some(candidate_url) = override_url {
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
        let base_url = override_url.unwrap_or(meta.settings.mdblist_base_url.trim());
        let client = MdbListClient::new(self.http.clone(), base_url, SecretString::from(key))
            .map(|c| c.with_resilience(self.http_resilience.clone()))
            .map_err(|e| CoreError::validation(e.to_string(), Some("mdblist_api_key")))?;
        client
            .test_connection()
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }

    pub(crate) async fn tmdb_client(&self) -> Result<TmdbClient, CoreError> {
        let meta = self.get_metadata().await?;
        let secrets = self.get_metadata_secrets().await?;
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
            .map_err(|e| CoreError::validation(e.to_string(), Some("tmdb_api_key")));
        }
        let custom_url = meta.settings.tmdb_base_url.trim();
        if !custom_url.is_empty() && !same_url_origin(custom_url, DEFAULT_TMDB_BASE_URL) {
            return TmdbClient::new_relay(self.http.clone(), custom_url, prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| CoreError::validation(e.to_string(), Some("tmdb_base_url")));
        }
        if meta.settings.use_marquee_relay
            && let Some(relay_root) = self.metadata_relay_url.as_deref()
        {
            let relay_url = format!("{}/3", relay_root.trim_end_matches('/'));
            return TmdbClient::new_relay(self.http.clone(), relay_url, prefs)
                .map(|c| {
                    c.with_relay_bearer_token((*self.metadata_relay_token).clone())
                        .with_resilience(self.http_resilience.clone())
                })
                .map_err(|e| CoreError::validation(e.to_string(), Some("tmdb_base_url")));
        }
        Err(CoreError::validation(
            "TMDB API key is not configured",
            Some("tmdb_api_key"),
        ))
    }

    pub(crate) async fn tvdb_client(&self) -> Result<TvdbClient, CoreError> {
        let meta = self.get_metadata().await?;
        let secrets = self.get_metadata_secrets().await?;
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
            .map_err(|e| CoreError::validation(e.to_string(), Some("tvdb_api_key")));
        }
        let custom_url = meta.settings.tvdb_base_url.trim();
        if !custom_url.is_empty() && !same_url_origin(custom_url, DEFAULT_TVDB_BASE_URL) {
            return TvdbClient::new_relay(self.http.clone(), custom_url, prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| CoreError::validation(e.to_string(), Some("tvdb_base_url")));
        }
        if meta.settings.use_marquee_relay
            && let Some(relay_root) = self.metadata_relay_url.as_deref()
        {
            let relay_url = format!("{}/v4", relay_root.trim_end_matches('/'));
            return TvdbClient::new_relay(self.http.clone(), relay_url, prefs)
                .map(|c| {
                    c.with_relay_bearer_token((*self.metadata_relay_token).clone())
                        .with_resilience(self.http_resilience.clone())
                })
                .map_err(|e| CoreError::validation(e.to_string(), Some("tvdb_base_url")));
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
        AnimeClient::new(self.http.clone(), "", "", "")
            .map(|c| c.with_resilience(self.http_resilience.clone()))
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))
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
        let meta = self.get_metadata().await?;
        let secrets = self.get_metadata_secrets().await?;
        let explicit_key = override_api_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let stored_key = secrets
            .tmdb_api_key
            .clone()
            .filter(|s| !s.trim().is_empty());
        let using_saved_secret = explicit_key.is_none() && stored_key.is_some();
        let override_url = override_base_url.map(str::trim).filter(|s| !s.is_empty());
        if using_saved_secret && let Some(candidate_url) = override_url {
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
            let base_url = override_url.unwrap_or(meta.settings.tmdb_base_url.trim());
            TmdbClient::new(self.http.clone(), base_url, SecretString::from(key), prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| CoreError::validation(e.to_string(), Some("tmdb_api_key")))?
        } else if let Some(custom) = override_url
            .filter(|u| !same_url_origin(u, DEFAULT_TMDB_BASE_URL))
            .or_else(|| {
                let saved = meta.settings.tmdb_base_url.trim();
                (!saved.is_empty() && !same_url_origin(saved, DEFAULT_TMDB_BASE_URL))
                    .then_some(saved)
            })
        {
            TmdbClient::new_relay(self.http.clone(), custom, prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| CoreError::validation(e.to_string(), Some("tmdb_base_url")))?
        } else if meta.settings.use_marquee_relay
            && let Some(relay_root) = self.metadata_relay_url.as_deref()
        {
            let relay_url = format!("{}/3", relay_root.trim_end_matches('/'));
            TmdbClient::new_relay(self.http.clone(), relay_url, prefs)
                .map(|c| {
                    c.with_relay_bearer_token((*self.metadata_relay_token).clone())
                        .with_resilience(self.http_resilience.clone())
                })
                .map_err(|e| CoreError::validation(e.to_string(), Some("tmdb_base_url")))?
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
        let meta = self.get_metadata().await?;
        let secrets = self.get_metadata_secrets().await?;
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
        let override_url = override_base_url.map(str::trim).filter(|s| !s.is_empty());
        if using_saved_secret && let Some(candidate_url) = override_url {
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
            let base_url = override_url.unwrap_or(meta.settings.tvdb_base_url.trim());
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
            .map_err(|e| CoreError::validation(e.to_string(), Some("tvdb_api_key")))?
        } else if let Some(custom) = override_url
            .filter(|u| !same_url_origin(u, DEFAULT_TVDB_BASE_URL))
            .or_else(|| {
                let saved = meta.settings.tvdb_base_url.trim();
                (!saved.is_empty() && !same_url_origin(saved, DEFAULT_TVDB_BASE_URL))
                    .then_some(saved)
            })
        {
            TvdbClient::new_relay(self.http.clone(), custom, prefs)
                .map(|c| c.with_resilience(self.http_resilience.clone()))
                .map_err(|e| CoreError::validation(e.to_string(), Some("tvdb_base_url")))?
        } else if meta.settings.use_marquee_relay
            && let Some(relay_root) = self.metadata_relay_url.as_deref()
        {
            let relay_url = format!("{}/v4", relay_root.trim_end_matches('/'));
            TvdbClient::new_relay(self.http.clone(), relay_url, prefs)
                .map(|c| {
                    c.with_relay_bearer_token((*self.metadata_relay_token).clone())
                        .with_resilience(self.http_resilience.clone())
                })
                .map_err(|e| CoreError::validation(e.to_string(), Some("tvdb_base_url")))?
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

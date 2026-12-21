//! Metadata settings persistence and provider client builders/testers on [`SettingsService`].
//!
//! Owns TMDB/TVDB/TVMaze/MDBList/Anime settings validation, encrypted API-key handling,
//! and live connection tests. Does *not* own HTTP ETag caching (`crate::http_cache`) or
//! catalog sync job handlers (`crate::catalog::sync_jobs`).

use std::str::FromStr;

use secrecy::SecretString;

use marquee_domain::EpisodeOrdering;
use marquee_integrations::http::{redact_urls_in_text, same_url_origin};
use marquee_integrations::metadata::{
    AnimeClient, DEFAULT_MDBLIST_BASE_URL, DEFAULT_TMDB_BASE_URL, DEFAULT_TVDB_BASE_URL,
    MdbListClient, MdbListTestOutcome, TmdbClient, TmdbPreferences, TmdbTestOutcome, TvMazeClient,
    TvdbClient, TvdbTestOutcome,
};

use crate::error::CoreError;

use super::{
    CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS, MetadataSecrets, MetadataSettings,
    MetadataSettingsView, SCHEMA_VERSION, SettingsService, TvMazeTestOutcome,
    UpdateMetadataSettingsInput, validate_clean_url,
};

impl SettingsService {
    pub async fn get_metadata_secrets(&self) -> Result<MetadataSecrets, CoreError> {
        Ok(self
            .config
            .get_json::<MetadataSecrets>(CONFIG_KEY_METADATA_SECRETS)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn get_metadata(&self) -> Result<MetadataSettingsView, CoreError> {
        let settings = self
            .config
            .get_json::<MetadataSettings>(CONFIG_KEY_METADATA)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default();
        let secrets = self.get_metadata_secrets().await?;
        Ok(MetadataSettingsView {
            settings,
            has_tmdb_api_key: secrets
                .tmdb_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_tvdb_api_key: secrets
                .tvdb_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_tvdb_pin: secrets
                .tvdb_pin
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_mdblist_api_key: secrets
                .mdblist_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        })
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

        let mut secrets_changed = false;
        if let Some(raw) = input.tmdb_api_key {
            let trimmed = raw.trim().to_string();
            secrets.tmdb_api_key = (!trimmed.is_empty()).then_some(trimmed);
            secrets_changed = true;
        }
        if let Some(raw) = input.tvdb_api_key {
            let trimmed = raw.trim().to_string();
            secrets.tvdb_api_key = (!trimmed.is_empty()).then_some(trimmed);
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

        Ok(MetadataSettingsView {
            settings: input.settings,
            has_tmdb_api_key: secrets
                .tmdb_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_tvdb_api_key: secrets
                .tvdb_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_tvdb_pin: secrets
                .tvdb_pin
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_mdblist_api_key: secrets
                .mdblist_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        })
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
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))
    }

    pub(crate) async fn tmdb_client(&self) -> Result<TmdbClient, CoreError> {
        let meta = self.get_metadata().await?;
        let secrets = self.get_metadata_secrets().await?;
        let key = secrets.tmdb_api_key.clone().ok_or_else(|| {
            CoreError::validation("TMDB API key is not configured", Some("tmdb_api_key"))
        })?;
        let prefs = TmdbPreferences {
            language: meta.settings.language,
            region: meta.settings.region,
            include_adult: meta.settings.include_adult,
        };
        TmdbClient::new(
            self.http.clone(),
            meta.settings.tmdb_base_url.trim(),
            SecretString::from(key),
            prefs,
        )
        .map(|c| c.with_resilience(self.http_resilience.clone()))
        .map_err(|e| CoreError::validation(e.to_string(), Some("tmdb_api_key")))
    }

    pub(crate) async fn tvdb_client(&self) -> Result<TvdbClient, CoreError> {
        let meta = self.get_metadata().await?;
        let secrets = self.get_metadata_secrets().await?;
        let key = secrets.tvdb_api_key.clone().ok_or_else(|| {
            CoreError::validation("TVDB API key is not configured", Some("tvdb_api_key"))
        })?;
        TvdbClient::new(
            self.http.clone(),
            meta.settings.tvdb_base_url.trim(),
            SecretString::from(key),
            secrets.tvdb_pin.clone().map(SecretString::from),
        )
        .map(|c| c.with_resilience(self.http_resilience.clone()))
        .map_err(|e| CoreError::validation(e.to_string(), Some("tvdb_api_key")))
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
        let using_saved_secret = explicit_key.is_none();
        let key = explicit_key
            .or(secrets.tmdb_api_key.clone())
            .ok_or_else(|| {
                CoreError::validation("TMDB API key is not configured", Some("tmdb_api_key"))
            })?;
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
        let base_url = override_url.unwrap_or(meta.settings.tmdb_base_url.trim());
        let prefs = TmdbPreferences {
            language: meta.settings.language,
            region: meta.settings.region,
            include_adult: meta.settings.include_adult,
        };
        let client = TmdbClient::new(self.http.clone(), base_url, SecretString::from(key), prefs)
            .map(|c| c.with_resilience(self.http_resilience.clone()))
            .map_err(|e| CoreError::validation(e.to_string(), Some("tmdb_api_key")))?;
        client
            .test_connection()
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))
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
        let using_saved_secret = explicit_key.is_none()
            || (explicit_pin.is_none()
                && secrets
                    .tvdb_pin
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()));
        let key = explicit_key
            .or(secrets.tvdb_api_key.clone())
            .ok_or_else(|| {
                CoreError::validation("TVDB API key is not configured", Some("tvdb_api_key"))
            })?;
        let pin = explicit_pin.or(secrets.tvdb_pin.clone());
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
        let base_url = override_url.unwrap_or(meta.settings.tvdb_base_url.trim());
        let client = TvdbClient::new(
            self.http.clone(),
            base_url,
            SecretString::from(key),
            pin.map(SecretString::from),
        )
        .map(|c| c.with_resilience(self.http_resilience.clone()))
        .map_err(|e| CoreError::validation(e.to_string(), Some("tvdb_api_key")))?;
        client
            .test_connection()
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))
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

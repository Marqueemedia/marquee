use std::str::FromStr;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use sea_orm::{EntityTrait, Set, sea_query::OnConflict};
use secrecy::SecretString;
use serde_json::{Value, json};

use marquee_db::entities::http_metadata_cache;
use marquee_domain::EpisodeOrdering;
use marquee_integrations::http::{redact_urls_in_text, same_url_origin};
use marquee_integrations::metadata::{
    AnimeClient, DEFAULT_IMDB_RATINGS_URL, DEFAULT_MDBLIST_BASE_URL, DEFAULT_TMDB_BASE_URL,
    DEFAULT_TVDB_BASE_URL, ImdbRatingsClient, ImdbRatingsSyncResult, MdbListClient,
    MdbListTestOutcome, TmdbClient, TmdbPreferences, TmdbTestOutcome, TvMazeClient, TvdbClient,
    TvdbTestOutcome,
};

use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};

use super::{
    CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS, MetadataSecrets, MetadataSettings,
    MetadataSettingsView, SCHEMA_VERSION, SettingsService, TvMazeTestOutcome,
    UpdateMetadataSettingsInput, validate_clean_url,
};

const CACHE_KEY_FRIBB_ANIME_MAPPINGS: &str = "anime:fribb_mappings";
const FRIBB_ETAG_TTL_DAYS: i64 = 30;
const CACHE_KEY_IMDB_RATINGS: &str = "imdb:title_ratings";
const IMDB_ETAG_TTL_DAYS: i64 = 14;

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

    /// Read a non-expired cached HTTP ETag from `http_metadata_cache` (read-only).
    pub async fn load_cached_etag(&self, cache_key: &str) -> Result<Option<String>, CoreError> {
        let row = http_metadata_cache::Entity::find_by_id(cache_key)
            .one(self.config.db().read().conn())
            .await?;
        let now = Utc::now().fixed_offset();
        Ok(row
            .filter(|r| r.expires_at > now)
            .and_then(|r| r.etag)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()))
    }

    /// Upsert an HTTP ETag into `http_metadata_cache` (dual SQLite + PostgreSQL compatible).
    pub async fn store_cached_etag(
        &self,
        cache_key: &str,
        etag: &str,
        ttl: Duration,
    ) -> Result<(), CoreError> {
        let clean_etag = etag.trim();
        if clean_etag.is_empty() {
            return Ok(());
        }
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let expires_at = (now + ttl).fixed_offset();
        let key_owned = cache_key.to_string();
        let etag_owned = clean_etag.to_string();
        self.config
            .db()
            .write_tx(|tx| {
                Box::pin(async move {
                    let model = http_metadata_cache::ActiveModel {
                        cache_key: Set(key_owned),
                        etag: Set(Some(etag_owned)),
                        payload_json: Set("{}".to_string()),
                        expires_at: Set(expires_at),
                        updated_at: Set(now_fixed),
                    };
                    http_metadata_cache::Entity::insert(model)
                        .on_conflict(
                            OnConflict::column(http_metadata_cache::Column::CacheKey)
                                .update_columns([
                                    http_metadata_cache::Column::Etag,
                                    http_metadata_cache::Column::PayloadJson,
                                    http_metadata_cache::Column::ExpiresAt,
                                    http_metadata_cache::Column::UpdatedAt,
                                ])
                                .to_owned(),
                        )
                        .exec_without_returning(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }
}

/// Scheduled/on-demand job handler for syncing Fribb anime ID mappings into `anime_id_mappings`.
pub struct AnimeMappingSyncJobHandler;

#[async_trait]
impl JobHandler for AnimeMappingSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Anime mapping sync cancelled");
        }
        let is_scheduled = ctx
            .payload
            .get("schedule_task_key")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if is_scheduled {
            let meta = ctx.runtime.settings.get_metadata().await?;
            if !meta.settings.anime_mapping_sync_enabled {
                return Ok(Some(json!({
                    "status": "skipped_disabled",
                    "skipped": true,
                    "upserted": 0,
                    "message": "Anime mapping sync skipped (disabled in metadata settings)",
                })));
            }
        }
        let anime_client = AnimeClient::new(ctx.runtime.http_factory.clone(), "", "", "")?
            .with_resilience(ctx.runtime.http_resilience.clone());
        let cached_etag = ctx
            .runtime
            .settings
            .load_cached_etag(CACHE_KEY_FRIBB_ANIME_MAPPINGS)
            .await
            .unwrap_or(None);
        let sync_res = tokio::select! {
            _ = ctx.cancel.cancelled() => anyhow::bail!("Anime mapping sync cancelled"),
            r = anime_client.sync_fribb_index(cached_etag.as_deref()) => r?,
        };
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Anime mapping sync cancelled");
        }
        match sync_res {
            marquee_integrations::metadata::FribbSyncResult::Updated {
                etag,
                total_parsed,
                skipped_malformed,
                indexed,
                index,
            } => {
                if index.entries().is_empty() {
                    tracing::warn!(
                        total_parsed,
                        skipped_malformed,
                        "skipping Fribb anime mapping replacement because upstream feed returned zero entries"
                    );
                    return Ok(Some(json!({
                        "status": "skipped_empty",
                        "total_parsed": total_parsed,
                        "skipped_malformed": skipped_malformed,
                        "indexed": indexed,
                        "upserted": 0,
                        "etag": etag,
                    })));
                }
                let count = ctx
                    .runtime
                    .catalog
                    .replace_fribb_mappings(index.entries())
                    .await?;
                if let Some(ref new_etag) = etag
                    && let Err(err) = ctx
                        .runtime
                        .settings
                        .store_cached_etag(
                            CACHE_KEY_FRIBB_ANIME_MAPPINGS,
                            new_etag,
                            Duration::days(FRIBB_ETAG_TTL_DAYS),
                        )
                        .await
                {
                    tracing::warn!(error = %err, "failed persisting Fribb anime mapping ETag");
                }
                Ok(Some(json!({
                    "status": "updated",
                    "total_parsed": total_parsed,
                    "skipped_malformed": skipped_malformed,
                    "indexed": indexed,
                    "upserted": count,
                    "etag": etag,
                })))
            }
            marquee_integrations::metadata::FribbSyncResult::SkippedNotModified => Ok(Some(json!({
                "status": "not_modified",
                "upserted": 0,
            }))),
        }
    }
}

pub struct ImdbRatingsSyncJobHandler;
#[async_trait]
impl JobHandler for ImdbRatingsSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("IMDb ratings sync cancelled");
        }
        let is_scheduled = ctx
            .payload
            .get("schedule_task_key")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if is_scheduled {
            let meta = ctx.runtime.settings.get_metadata().await?;
            if !meta.settings.imdb_ratings_sync_enabled {
                return Ok(Some(json!({
                    "status": "skipped_disabled",
                    "skipped": true,
                    "updated": 0,
                    "message": "IMDb ratings sync skipped (disabled in metadata settings)",
                })));
            }
        }

        let (imdb_ids, has_unrated) = ctx.runtime.catalog.list_imdb_rating_targets().await?;
        if imdb_ids.is_empty() {
            return Ok(Some(json!({
                "status": "skipped_empty",
                "matched": 0,
                "updated": 0,
                "message": "No library titles with IMDb IDs to rate",
            })));
        }

        let _ = ctx
            .report_progress(
                0,
                2,
                Some(format!(
                    "Downloading IMDb ratings dataset for {} title(s)…",
                    imdb_ids.len()
                )),
            )
            .await;

        let dataset_url = ctx
            .payload
            .get("dataset_url")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_IMDB_RATINGS_URL);
        let client = ImdbRatingsClient::new(ctx.runtime.http_factory.clone(), dataset_url)?
            .with_resilience(ctx.runtime.http_resilience.clone());

        // Bypass cached ETag on manual runs or whenever newly added titles still lack an IMDb rating.
        let cached_etag = if is_scheduled && !has_unrated {
            ctx.runtime
                .settings
                .load_cached_etag(CACHE_KEY_IMDB_RATINGS)
                .await
                .unwrap_or(None)
        } else {
            None
        };

        let sync_res = tokio::select! {
            _ = ctx.cancel.cancelled() => anyhow::bail!("IMDb ratings sync cancelled"),
            r = client.sync_ratings(&imdb_ids, cached_etag.as_deref()) => r?,
        };
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("IMDb ratings sync cancelled");
        }

        match sync_res {
            ImdbRatingsSyncResult::NotModified => {
                let _ = ctx
                    .report_progress(2, 2, Some("IMDb ratings dataset unchanged".to_string()))
                    .await;
                Ok(Some(json!({
                    "status": "not_modified",
                    "matched": 0,
                    "updated": 0,
                })))
            }
            ImdbRatingsSyncResult::Updated {
                etag,
                total_rows,
                matched,
            } => {
                let _ = ctx
                    .report_progress(
                        1,
                        2,
                        Some(format!(
                            "Applying IMDb ratings to {} matched title(s)…",
                            matched.len()
                        )),
                    )
                    .await;
                let updated = ctx.runtime.catalog.apply_imdb_ratings(&matched).await?;
                if let Some(ref new_etag) = etag
                    && let Err(err) = ctx
                        .runtime
                        .settings
                        .store_cached_etag(
                            CACHE_KEY_IMDB_RATINGS,
                            new_etag,
                            Duration::days(IMDB_ETAG_TTL_DAYS),
                        )
                        .await
                {
                    tracing::warn!(error = %err, "failed persisting IMDb ratings ETag");
                }
                let msg = format!(
                    "Synced IMDb ratings: {} matched, {} updated",
                    matched.len(),
                    updated
                );
                let _ = ctx.report_progress(2, 2, Some(msg.clone())).await;
                Ok(Some(json!({
                    "status": "updated",
                    "total_rows": total_rows,
                    "matched": matched.len(),
                    "updated": updated,
                    "etag": etag,
                    "message": msg,
                })))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::resilience::HttpResilience;
    use tempfile::TempDir;

    use super::*;
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKey;

    #[tokio::test]
    async fn http_metadata_cache_etag_round_trip_and_expiry() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("meta_etag.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools, key);
        let svc = SettingsService::new(cfg, HttpClientFactory::new_default())
            .with_http_resilience(HttpResilience::new());

        assert_eq!(
            svc.load_cached_etag(CACHE_KEY_FRIBB_ANIME_MAPPINGS)
                .await
                .unwrap(),
            None
        );

        svc.store_cached_etag(
            CACHE_KEY_FRIBB_ANIME_MAPPINGS,
            "\"v1-etag\"",
            Duration::days(1),
        )
        .await
        .unwrap();
        assert_eq!(
            svc.load_cached_etag(CACHE_KEY_FRIBB_ANIME_MAPPINGS)
                .await
                .unwrap()
                .as_deref(),
            Some("\"v1-etag\"")
        );

        // Upsert replaces existing ETag.
        svc.store_cached_etag(
            CACHE_KEY_FRIBB_ANIME_MAPPINGS,
            "\"v2-etag\"",
            Duration::days(1),
        )
        .await
        .unwrap();
        assert_eq!(
            svc.load_cached_etag(CACHE_KEY_FRIBB_ANIME_MAPPINGS)
                .await
                .unwrap()
                .as_deref(),
            Some("\"v2-etag\"")
        );

        // Expired entry is ignored.
        svc.store_cached_etag(
            CACHE_KEY_FRIBB_ANIME_MAPPINGS,
            "\"expired\"",
            Duration::seconds(-10),
        )
        .await
        .unwrap();
        assert_eq!(
            svc.load_cached_etag(CACHE_KEY_FRIBB_ANIME_MAPPINGS)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn anime_mapping_sync_skips_scheduled_run_when_disabled() {
        use marquee_domain::{JobState, QueueClass};

        use crate::jobs::EnqueueJobRequest;
        use crate::runtime::AppRuntime;
        use crate::settings::{JOB_ANIME_MAPPING_SYNC, MetadataSettings};

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let rt = Arc::new(AppRuntime::new(
            db,
            Arc::new(SecretKey::ephemeral_for_tests()),
        ));
        rt.settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: MetadataSettings {
                    anime_mapping_sync_enabled: false,
                    ..Default::default()
                },
                tmdb_api_key: None,
                tvdb_api_key: None,
                tvdb_pin: None,
                mdblist_api_key: None,
            })
            .await
            .unwrap();

        let enq = rt
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_ANIME_MAPPING_SYNC.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: None,
                priority: 10,
                payload: json!({ "schedule_task_key": "anime_mapping_sync" }),
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await
            .unwrap();
        rt.jobs.dispatch_due_once(&rt).await.unwrap();

        let mut out = Value::Null;
        for _ in 0..50 {
            let view = rt.jobs.get(enq.job_id).await.unwrap();
            if view.state == JobState::Succeeded {
                out = view.result.unwrap_or(Value::Null);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(out["status"], "skipped_disabled");
        assert_eq!(out["skipped"], true);
    }
}

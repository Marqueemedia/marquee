//! Metadata provider settings validation, origin-binding, and atomic persistence.
//!
//! Owns [`validate_and_normalize_metadata_settings`], [`check_metadata_secret_origin_binding`],
//! `SettingsService::{get_metadata, get_metadata_secrets, default_episode_ordering, update_metadata}`,
//! and re-exports client builders (`clients`) and live testers (`connection_tests`).
//! Does *not* own HTTP ETag caching (`crate::http_cache`) or catalog sync jobs (`crate::catalog::sync_jobs`).
//! Invariants: origin-binding checks and public+secret upserts run inside one `write_tx` with
//! PG advisory locks, followed by post-commit cache invalidation.

mod clients;
mod connection_tests;

use std::str::FromStr;

use marquee_db::acquire_tx_advisory_locks;
use marquee_domain::EpisodeOrdering;
use marquee_integrations::http::same_url_origin;
use marquee_integrations::metadata::{
    DEFAULT_MDBLIST_BASE_URL, DEFAULT_TMDB_BASE_URL, DEFAULT_TRAKT_BASE_URL, DEFAULT_TVDB_BASE_URL,
};

use crate::error::CoreError;

use super::{
    CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS, MetadataSecrets, MetadataSettings,
    MetadataSettingsView, SCHEMA_VERSION, SettingsService, UpdateMetadataSettingsInput,
    validate_clean_url, validate_optional_secret,
};

/// Validates and normalizes `MetadataSettings` in place.
/// Shared by `SettingsService::update_metadata` and backup restore validation.
pub fn validate_and_normalize_metadata_settings(
    settings: &mut MetadataSettings,
) -> Result<(), CoreError> {
    settings.language = settings.language.trim().to_string();
    if settings.language.is_empty() {
        settings.language = "en-US".to_string();
    }
    if settings.language.len() > 32
        || !settings
            .language
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(CoreError::validation(
            "Invalid metadata language",
            Some("language"),
        ));
    }

    settings.region = settings.region.trim().to_string();
    if settings.region.is_empty() {
        settings.region = "US".to_string();
    }
    if settings.region.len() > 16
        || !settings
            .region
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(CoreError::validation(
            "Invalid metadata region",
            Some("region"),
        ));
    }

    let ordering = settings.default_episode_ordering.trim();
    if ordering.is_empty() {
        settings.default_episode_ordering = EpisodeOrdering::TmdbAired.as_str().to_string();
    } else {
        let parsed = EpisodeOrdering::from_str(ordering).map_err(|_| {
            CoreError::validation(
                format!("Unsupported default_episode_ordering '{ordering}'"),
                Some("default_episode_ordering"),
            )
        })?;
        settings.default_episode_ordering = parsed.as_str().to_string();
    }

    settings.tmdb_base_url = settings.tmdb_base_url.trim().to_string();
    if !settings.tmdb_base_url.is_empty() {
        settings.tmdb_base_url = validate_clean_url(&settings.tmdb_base_url, "tmdb_base_url")?;
    }
    settings.tvdb_base_url = settings.tvdb_base_url.trim().to_string();
    if !settings.tvdb_base_url.is_empty() {
        settings.tvdb_base_url = validate_clean_url(&settings.tvdb_base_url, "tvdb_base_url")?;
    }
    settings.mdblist_base_url = settings.mdblist_base_url.trim().to_string();
    if !settings.mdblist_base_url.is_empty() {
        settings.mdblist_base_url =
            validate_clean_url(&settings.mdblist_base_url, "mdblist_base_url")?;
    }
    if !(50..=50_000).contains(&settings.mdblist_daily_request_budget) {
        return Err(CoreError::validation(
            "mdblist_daily_request_budget must be between 50 and 50000",
            Some("mdblist_daily_request_budget"),
        ));
    }
    if !(1..=90).contains(&settings.mdblist_ratings_ttl_days) {
        return Err(CoreError::validation(
            "mdblist_ratings_ttl_days must be between 1 and 90",
            Some("mdblist_ratings_ttl_days"),
        ));
    }
    settings.trakt_base_url = settings.trakt_base_url.trim().to_string();
    if !settings.trakt_base_url.is_empty() {
        settings.trakt_base_url = validate_clean_url(&settings.trakt_base_url, "trakt_base_url")?;
    }
    settings.trakt_client_id = settings.trakt_client_id.trim().to_string();
    if settings.trakt_client_id.len() > 256
        || settings.trakt_client_id.chars().any(char::is_control)
    {
        return Err(CoreError::validation(
            "Invalid trakt_client_id",
            Some("trakt_client_id"),
        ));
    }
    if settings.artwork_cache_max_mb > 1_048_576 {
        return Err(CoreError::validation(
            "artwork_cache_max_mb must be at most 1048576 MB (1 TiB)",
            Some("artwork_cache_max_mb"),
        ));
    }
    Ok(())
}

/// Flags indicating which metadata secrets were explicitly supplied in an update request.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct IncomingMetadataSecrets {
    pub(crate) tmdb: bool,
    pub(crate) tvdb_key: bool,
    pub(crate) tvdb_pin: bool,
    pub(crate) mdblist: bool,
    pub(crate) trakt: bool,
}

/// Checks whether updating metadata provider base URLs without replacing stored secrets would
/// redirect an existing credential to a different origin.
pub(crate) fn check_metadata_secret_origin_binding(
    prev: &MetadataSettings,
    next: &MetadataSettings,
    secrets: &MetadataSecrets,
    incoming: IncomingMetadataSecrets,
) -> Result<(), CoreError> {
    fn eff<'a>(val: &'a str, default: &'a str) -> &'a str {
        let t = val.trim();
        if t.is_empty() { default } else { t }
    }
    if !incoming.tmdb
        && secrets
            .tmdb_api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        && !same_url_origin(
            eff(&prev.tmdb_base_url, DEFAULT_TMDB_BASE_URL),
            eff(&next.tmdb_base_url, DEFAULT_TMDB_BASE_URL),
        )
    {
        return Err(CoreError::validation(
            "Changing tmdb_base_url origin requires providing a new tmdb_api_key or clearing it explicitly",
            Some("tmdb_api_key"),
        ));
    }
    let has_tvdb_key = secrets
        .tvdb_api_key
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_tvdb_pin = secrets
        .tvdb_pin
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if !same_url_origin(
        eff(&prev.tvdb_base_url, DEFAULT_TVDB_BASE_URL),
        eff(&next.tvdb_base_url, DEFAULT_TVDB_BASE_URL),
    ) && ((!incoming.tvdb_key && has_tvdb_key) || (!incoming.tvdb_pin && has_tvdb_pin))
    {
        return Err(CoreError::validation(
            "Changing tvdb_base_url origin requires providing new TVDB credentials or clearing them explicitly",
            Some("tvdb_api_key"),
        ));
    }
    if !incoming.mdblist
        && secrets
            .mdblist_api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        && !same_url_origin(
            eff(&prev.mdblist_base_url, DEFAULT_MDBLIST_BASE_URL),
            eff(&next.mdblist_base_url, DEFAULT_MDBLIST_BASE_URL),
        )
    {
        return Err(CoreError::validation(
            "Changing mdblist_base_url origin requires providing a new mdblist_api_key or clearing it explicitly",
            Some("mdblist_api_key"),
        ));
    }
    if !incoming.trakt
        && secrets
            .trakt_client_secret
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        && !same_url_origin(
            eff(&prev.trakt_base_url, DEFAULT_TRAKT_BASE_URL),
            eff(&next.trakt_base_url, DEFAULT_TRAKT_BASE_URL),
        )
    {
        return Err(CoreError::validation(
            "Changing trakt_base_url origin requires providing a new trakt_client_secret or clearing it explicitly",
            Some("trakt_client_secret"),
        ));
    }
    Ok(())
}

impl SettingsService {
    pub(super) fn build_metadata_view(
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
            .relay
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

    pub(super) async fn get_metadata_with_secrets(
        &self,
    ) -> Result<(MetadataSettingsView, MetadataSecrets), CoreError> {
        let saved = self
            .config
            .get_json::<MetadataSettings>(CONFIG_KEY_METADATA)
            .await?
            .map(|(_, v)| v);
        let secrets = self.get_metadata_secrets().await?;
        let mut settings = saved.clone().unwrap_or_default();
        if saved.is_none()
            && settings.use_marquee_relay
            && self.relay.metadata_relay_url.is_some()
            && secrets
                .tvdb_api_key
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        {
            settings.default_episode_ordering = EpisodeOrdering::TvdbAired.as_str().to_string();
        }
        let view = self.build_metadata_view(settings, &secrets);
        Ok((view, secrets))
    }

    pub async fn get_metadata(&self) -> Result<MetadataSettingsView, CoreError> {
        Ok(self.get_metadata_with_secrets().await?.0)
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
        validate_and_normalize_metadata_settings(&mut input.settings)?;
        let tmdb_in = input
            .tmdb_api_key
            .as_ref()
            .map(|s| validate_optional_secret(s, "tmdb_api_key", 4096))
            .transpose()?;
        let tvdb_key_in = input
            .tvdb_api_key
            .as_ref()
            .map(|s| validate_optional_secret(s, "tvdb_api_key", 4096))
            .transpose()?;
        let tvdb_pin_in = input
            .tvdb_pin
            .as_ref()
            .map(|s| validate_optional_secret(s, "tvdb_pin", 4096))
            .transpose()?;
        let mdblist_in = input
            .mdblist_api_key
            .as_ref()
            .map(|s| validate_optional_secret(s, "mdblist_api_key", 4096))
            .transpose()?;
        let trakt_in = input
            .trakt_client_secret
            .as_ref()
            .map(|s| validate_optional_secret(s, "trakt_client_secret", 4096))
            .transpose()?;

        let config = self.config.clone();
        let next = input.settings.clone();
        let (secrets_changed, final_secrets) = self
            .config
            .db()
            .write_tx_retry(|tx| {
                let config = config.clone();
                let next = next.clone();
                let tmdb_in = tmdb_in.clone();
                let tvdb_key_in = tvdb_key_in.clone();
                let tvdb_pin_in = tvdb_pin_in.clone();
                let mdblist_in = mdblist_in.clone();
                let trakt_in = trakt_in.clone();
                Box::pin(async move {
                    let lock_a = format!("setting:{CONFIG_KEY_METADATA}");
                    let lock_b = format!("setting:{CONFIG_KEY_METADATA_SECRETS}");
                    acquire_tx_advisory_locks(tx, &[&lock_a, &lock_b]).await?;
                    let prev: MetadataSettings = config
                        .get_json_tx(tx, CONFIG_KEY_METADATA)
                        .await?
                        .unwrap_or_default();
                    let mut secrets: MetadataSecrets = config
                        .get_secret_json_tx(tx, CONFIG_KEY_METADATA_SECRETS)
                        .await?
                        .unwrap_or_default();
                    check_metadata_secret_origin_binding(
                        &prev,
                        &next,
                        &secrets,
                        IncomingMetadataSecrets {
                            tmdb: tmdb_in.is_some(),
                            tvdb_key: tvdb_key_in.is_some(),
                            tvdb_pin: tvdb_pin_in.is_some(),
                            mdblist: mdblist_in.is_some(),
                            trakt: trakt_in.is_some(),
                        },
                    )?;

                    let mut secrets_changed = false;
                    if let Some(val) = tmdb_in {
                        secrets.tmdb_api_key = val;
                        secrets_changed = true;
                    }
                    if let Some(val) = tvdb_key_in {
                        let clearing_key = val.is_none();
                        secrets.tvdb_api_key = val;
                        if clearing_key && tvdb_pin_in.is_none() {
                            secrets.tvdb_pin = None;
                        }
                        secrets_changed = true;
                    }
                    if let Some(val) = tvdb_pin_in {
                        secrets.tvdb_pin = val;
                        secrets_changed = true;
                    }
                    if let Some(val) = mdblist_in {
                        secrets.mdblist_api_key = val;
                        secrets_changed = true;
                    }
                    if let Some(val) = trakt_in {
                        secrets.trakt_client_secret = val;
                        secrets_changed = true;
                    }

                    config
                        .upsert_json_tx(tx, CONFIG_KEY_METADATA, &next, SCHEMA_VERSION)
                        .await?;
                    if secrets_changed {
                        config
                            .upsert_secret_json_tx(
                                tx,
                                CONFIG_KEY_METADATA_SECRETS,
                                &secrets,
                                SCHEMA_VERSION,
                            )
                            .await?;
                    }
                    Ok::<(bool, MetadataSecrets), CoreError>((secrets_changed, secrets))
                })
            })
            .await?;

        if secrets_changed {
            self.config
                .invalidate_keys(&[CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS])
                .await;
        } else {
            self.config.invalidate_key(CONFIG_KEY_METADATA).await;
        }

        Ok(self.build_metadata_view(input.settings, &final_secrets))
    }
}

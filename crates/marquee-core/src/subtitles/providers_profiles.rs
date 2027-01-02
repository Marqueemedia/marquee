//! `SubtitleService` CRUD for providers and profiles, plus `SubtitleHealthLookup`.
//!
//! Owns DB CRUD and validation for `subtitle_providers` and `subtitle_profiles`, enforcing
//! origin-bound secret anti-exfiltration (`same_url_origin_and_path` + TLS-downgrade guard) on edits/tests.
//! Does *not* own 3-level assignments/wanted queries (`assignments_queries.rs`) or search/sync (`engine.rs`).
//! Invariants: all `list_*` / `get_*` methods strictly use `ReadDb`; secrets are encrypted with
//! ChaCha20-Poly1305 bound to AAD `subtitle_provider:{id}`.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};
use secrecy::ExposeSecret;
use tokio::sync::Semaphore;
use url::Url;

use marquee_db::{DbPools, PgLockExt};
use marquee_db::entities::{subtitle_profile_items, subtitle_profiles, subtitle_providers};
use marquee_domain::enums::{HearingImpairedPolicy, HiTagStyle, SubtitleProviderType};
use marquee_domain::subtitles::canonicalize_subtitle_language;
use marquee_integrations::http::{
    HttpClientFactory, is_public_origin_url, redact_secrets_in_text, reject_cloud_metadata_url,
    same_url_origin_and_path,
};
use marquee_integrations::resilience::HttpResilience;
use marquee_integrations::subtitles::{
    SubtitleProviderConfig, build_subtitle_provider, subtitle_provider_capabilities,
};

use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::events::EventBus;
use crate::hooks::{SubtitleHealthLookup, SubtitleIssueHook, SubtitleProviderHealthIssue};
use crate::jobs::JobEngine;

use super::aad_subtitle_provider;
use super::types::{
    SaveSubtitleProfileInput, SaveSubtitleProviderInput, StoredProviderSecrets,
    SubtitleProfileItemView, SubtitleProfileView, SubtitleProviderCapabilitiesView,
    SubtitleProviderTestResult, SubtitleProviderView, TestSubtitleProviderInput,
};

const MAX_NAME_CHARS: usize = 120;
const MAX_PROFILE_ITEMS: usize = 32;
const DEFAULT_USER_AGENT: &str = concat!("Marquee v", env!("CARGO_PKG_VERSION"));

type ValidatedProfileItem = (String, bool, HearingImpairedPolicy, bool, i32);

/// Sidecar application service managing subtitle providers, profiles, assignments, inventory,
/// community search/download, manual upload, timing sync, and issue remediation.
#[derive(Clone)]
pub struct SubtitleService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) config_store: ConfigStore,
    pub(super) http_factory: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
    pub(super) events: EventBus,
    pub(super) jobs: Option<JobEngine>,
    pub(super) ffprobe_semaphore: Arc<Semaphore>,
    pub(super) issue_hook: Option<Arc<dyn SubtitleIssueHook>>,
}

impl SubtitleService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        config_store: ConfigStore,
        http_factory: HttpClientFactory,
        http_resilience: HttpResilience,
        events: EventBus,
        ffprobe_semaphore: Arc<Semaphore>,
    ) -> Self {
        Self {
            db,
            secret_key,
            config_store,
            http_factory,
            http_resilience,
            events,
            jobs: None,
            ffprobe_semaphore,
            issue_hook: None,
        }
    }

    pub fn with_jobs(mut self, jobs: JobEngine) -> Self {
        self.jobs = Some(jobs);
        self
    }

    pub fn with_issue_hook(mut self, hook: Arc<dyn SubtitleIssueHook>) -> Self {
        self.issue_hook = Some(hook);
        self
    }

    pub(super) fn allow_loopback(&self) -> bool {
        false
    }

    pub(super) fn decrypt_provider_secrets(
        &self,
        row: &subtitle_providers::Model,
    ) -> Result<StoredProviderSecrets, CoreError> {
        let Some(ref ct) = row.secret_enc else {
            return Ok(StoredProviderSecrets::default());
        };
        if ct.trim().is_empty() {
            return Ok(StoredProviderSecrets::default());
        }
        let plain = self
            .secret_key
            .decrypt_with_aad(ct, &aad_subtitle_provider(row.id))?;
        serde_json::from_str::<StoredProviderSecrets>(plain.expose_secret()).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed decoding subtitle provider secret payload: {e}"
            ))
        })
    }

    pub(super) fn provider_username(row: &subtitle_providers::Model) -> Option<String> {
        serde_json::from_str::<serde_json::Value>(&row.config_json)
            .ok()
            .and_then(|v| v.get("username").and_then(|u| u.as_str()).map(str::to_string))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn validate_base_url(
        &self,
        provider_type: SubtitleProviderType,
        raw: Option<&str>,
    ) -> Result<String, CoreError> {
        let caps = subtitle_provider_capabilities(provider_type);
        let candidate = raw
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(caps.default_base_url);
        if candidate.len() > 2048 || candidate.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Invalid subtitle provider base URL",
                Some("base_url"),
            ));
        }
        let parsed = Url::parse(candidate).map_err(|_| {
            CoreError::validation("Invalid subtitle provider base URL", Some("base_url"))
        })?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(CoreError::validation(
                "Provider base URL must not contain embedded credentials",
                Some("base_url"),
            ));
        }
        if !self.allow_loopback() {
            if parsed.scheme() != "https" {
                return Err(CoreError::validation(
                    "Subtitle provider base URL must use https://",
                    Some("base_url"),
                ));
            }
            reject_cloud_metadata_url(candidate).map_err(|e| {
                CoreError::validation(e.to_string(), Some("base_url"))
            })?;
            if !is_public_origin_url(&parsed) {
                return Err(CoreError::validation(
                    "Subtitle provider base URL must target a public internet host",
                    Some("base_url"),
                ));
            }
        } else if !matches!(parsed.scheme(), "http" | "https") {
            return Err(CoreError::validation(
                "Unsupported provider URL scheme",
                Some("base_url"),
            ));
        }
        Ok(candidate.trim_end_matches('/').to_string())
    }

    fn map_provider_view(&self, row: subtitle_providers::Model) -> SubtitleProviderView {
        let provider_type = SubtitleProviderType::from_str(&row.provider_type)
            .unwrap_or(SubtitleProviderType::OpenSubtitles);
        let caps = subtitle_provider_capabilities(provider_type);
        let secrets = self.decrypt_provider_secrets(&row).unwrap_or_default();
        let username = Self::provider_username(&row);
        SubtitleProviderView {
            id: row.id,
            name: row.name,
            provider_type,
            enabled: row.enabled,
            priority: row.priority,
            base_url: row.base_url,
            username,
            has_api_key: secrets
                .api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_password: secrets
                .password
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            allow_insecure_tls: row.allow_insecure_tls,
            consecutive_failures: row.consecutive_failures,
            backoff_until: row.backoff_until.map(|d| d.with_timezone(&Utc)),
            quota_remaining: row.quota_remaining,
            quota_reset_at: row.quota_reset_at.map(|d| d.with_timezone(&Utc)),
            last_error: row.last_error.as_deref().map(redact_secrets_in_text),
            capabilities: SubtitleProviderCapabilitiesView {
                default_base_url: caps.default_base_url.to_string(),
                requires_api_key: caps.requires_api_key,
                supports_user_login: caps.supports_user_login,
                supports_movies: caps.supports_movies,
                supports_tv: caps.supports_tv,
                supports_anime: caps.supports_anime,
                supports_moviehash: caps.supports_moviehash,
                supports_forced: caps.supports_forced,
                default_rps: caps.default_rps,
                restricted_languages: caps
                    .restricted_languages
                    .map(|arr| arr.iter().map(|s| (*s).to_string()).collect())
                    .unwrap_or_default(),
            },
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
        }
    }

    pub async fn list_providers(&self) -> Result<Vec<SubtitleProviderView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = subtitle_providers::Entity::find()
            .order_by_asc(subtitle_providers::Column::Priority)
            .order_by_asc(subtitle_providers::Column::Id)
            .all(conn)
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| self.map_provider_view(r))
            .collect())
    }

    pub async fn create_provider(
        &self,
        input: SaveSubtitleProviderInput,
    ) -> Result<SubtitleProviderView, CoreError> {
        let name = validate_name(&input.name, "name")?;
        if !(0..=10_000).contains(&input.priority) {
            return Err(CoreError::validation(
                "priority must be between 0 and 10000",
                Some("priority"),
            ));
        }
        let base_url = self.validate_base_url(input.provider_type, input.base_url.as_deref())?;
        let caps = subtitle_provider_capabilities(input.provider_type);
        let api_key_plain = clean_secret_opt(input.api_key);
        let password_plain = clean_secret_opt(input.password);
        if caps.requires_api_key && api_key_plain.is_none() {
            return Err(CoreError::validation(
                "API key is required for this subtitle provider",
                Some("api_key"),
            ));
        }
        let username = clean_opt_string(input.username);
        let config_json = serde_json::json!({ "username": username }).to_string();
        let secrets = StoredProviderSecrets {
            api_key: api_key_plain,
            password: password_plain,
        };
        let secrets_json = serde_json::to_string(&secrets).map_err(|e| CoreError::Internal(e.into()))?;
        let has_secrets = secrets.api_key.is_some() || secrets.password.is_some();
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();

        let saved = self
            .db
            .write_tx_retry(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let config_json = config_json.clone();
                let secrets_json = secrets_json.clone();
                let secret_key = secret_key.clone();
                let provider_type = input.provider_type.as_str().to_string();
                Box::pin(async move {
                    if subtitle_providers::Entity::find()
                        .filter(subtitle_providers::Column::Name.eq(&name))
                        .one(tx)
                        .await?
                        .is_some()
                    {
                        return Err(CoreError::Conflict(format!(
                            "Subtitle provider '{name}' already exists"
                        )));
                    }
                    let inserted = subtitle_providers::ActiveModel {
                        name: Set(name),
                        provider_type: Set(provider_type),
                        enabled: Set(input.enabled),
                        priority: Set(input.priority),
                        base_url: Set(base_url),
                        config_json: Set(config_json),
                        secret_enc: Set(None),
                        allow_insecure_tls: Set(input.allow_insecure_tls),
                        consecutive_failures: Set(0),
                        backoff_until: Set(None),
                        quota_remaining: Set(None),
                        quota_reset_at: Set(None),
                        last_error: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    if has_secrets {
                        let enc = secret_key
                            .encrypt_with_aad(&secrets_json, &aad_subtitle_provider(inserted.id))?;
                        let mut am: subtitle_providers::ActiveModel = inserted.into();
                        am.secret_enc = Set(Some(enc));
                        return Ok::<_, CoreError>(am.update(tx).await?);
                    }
                    Ok(inserted)
                })
            })
            .await?;

        Ok(self.map_provider_view(saved))
    }

    pub async fn update_provider(
        &self,
        id: i64,
        input: SaveSubtitleProviderInput,
    ) -> Result<SubtitleProviderView, CoreError> {
        let name = validate_name(&input.name, "name")?;
        if !(0..=10_000).contains(&input.priority) {
            return Err(CoreError::validation(
                "priority must be between 0 and 10000",
                Some("priority"),
            ));
        }
        let base_url = self.validate_base_url(input.provider_type, input.base_url.as_deref())?;
        let caps = subtitle_provider_capabilities(input.provider_type);
        let new_api_key = clean_secret_opt(input.api_key);
        let new_password = clean_secret_opt(input.password);
        let username = clean_opt_string(input.username);
        let config_json = serde_json::json!({ "username": username }).to_string();
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();

        let saved = self
            .db
            .write_tx_retry(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let config_json = config_json.clone();
                let new_api_key = new_api_key.clone();
                let new_password = new_password.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    let existing = subtitle_providers::Entity::find_by_id(id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Subtitle provider {id} not found"))
                        })?;
                    if existing.name != name
                        && subtitle_providers::Entity::find()
                            .filter(subtitle_providers::Column::Name.eq(&name))
                            .one(tx)
                            .await?
                            .is_some()
                    {
                        return Err(CoreError::Conflict(format!(
                            "Subtitle provider '{name}' already exists"
                        )));
                    }

                    let prev_secrets = match existing.secret_enc.as_deref() {
                        Some(ct) if !ct.trim().is_empty() => {
                            let plain = secret_key
                                .decrypt_with_aad(ct, &aad_subtitle_provider(existing.id))?;
                            serde_json::from_str::<StoredProviderSecrets>(plain.expose_secret())
                                .unwrap_or_default()
                        }
                        _ => StoredProviderSecrets::default(),
                    };

                    let origin_changed = !same_url_origin_and_path(&existing.base_url, &base_url);
                    let provider_type_changed =
                        existing.provider_type != input.provider_type.as_str();
                    let tls_downgraded = !existing.allow_insecure_tls && input.allow_insecure_tls;
                    let reusing_api_key =
                        !input.clear_api_key && new_api_key.is_none() && prev_secrets.api_key.is_some();
                    let reusing_password =
                        !input.clear_password && new_password.is_none() && prev_secrets.password.is_some();
                    if (origin_changed || tls_downgraded || provider_type_changed)
                        && (reusing_api_key || reusing_password)
                    {
                        return Err(CoreError::validation(
                            "Changing provider type, URL origin, or enabling allow_insecure_tls requires re-entering stored credentials",
                            Some("api_key"),
                        ));
                    }

                    let merged_api_key = if input.clear_api_key {
                        None
                    } else {
                        new_api_key.clone().or(prev_secrets.api_key)
                    };
                    let merged_password = if input.clear_password {
                        None
                    } else {
                        new_password.clone().or(prev_secrets.password)
                    };
                    if caps.requires_api_key && merged_api_key.is_none() {
                        return Err(CoreError::validation(
                            "API key is required for this subtitle provider",
                            Some("api_key"),
                        ));
                    }

                    let creds_or_url_changed = origin_changed
                        || provider_type_changed
                        || existing.base_url != base_url
                        || new_api_key.is_some()
                        || new_password.is_some()
                        || input.clear_api_key
                        || input.clear_password;
                    let next_secret_enc = if merged_api_key.is_some() || merged_password.is_some() {
                        let json = serde_json::to_string(&StoredProviderSecrets {
                            api_key: merged_api_key,
                            password: merged_password,
                        })
                        .map_err(|e| CoreError::Internal(e.into()))?;
                        Some(secret_key.encrypt_with_aad(&json, &aad_subtitle_provider(existing.id))?)
                    } else {
                        None
                    };

                    let mut am: subtitle_providers::ActiveModel = existing.into();
                    am.name = Set(name);
                    am.provider_type = Set(input.provider_type.as_str().to_string());
                    am.enabled = Set(input.enabled);
                    am.priority = Set(input.priority);
                    am.base_url = Set(base_url);
                    am.config_json = Set(config_json);
                    am.secret_enc = Set(next_secret_enc);
                    am.allow_insecure_tls = Set(input.allow_insecure_tls);
                    if creds_or_url_changed {
                        am.consecutive_failures = Set(0);
                        am.backoff_until = Set(None);
                        am.last_error = Set(None);
                    }
                    am.updated_at = Set(now);
                    Ok::<_, CoreError>(am.update(tx).await?)
                })
            })
            .await?;

        Ok(self.map_provider_view(saved))
    }

    pub async fn delete_provider(&self, id: i64) -> Result<(), CoreError> {
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let res = subtitle_providers::Entity::delete_by_id(id)
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Subtitle provider {id} not found"
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    pub async fn test_provider(
        &self,
        input: TestSubtitleProviderInput,
    ) -> Result<SubtitleProviderTestResult, CoreError> {
        let new_api_key = clean_secret_opt(input.api_key);
        let new_password = clean_secret_opt(input.password);
        let mut username = clean_opt_string(input.username);

        let (base_url, resolved_api_key, resolved_password) = if let Some(pid) = input.provider_id {
            let conn = self.db.read().conn();
            let existing = subtitle_providers::Entity::find_by_id(pid)
                .one(conn)
                .await?
                .ok_or_else(|| CoreError::NotFound(format!("Subtitle provider {pid} not found")))?;
            let provider_type_changed = existing.provider_type != input.provider_type.as_str();
            let raw_base = input
                .base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| (!provider_type_changed).then_some(existing.base_url.as_str()));
            let base_url = self.validate_base_url(input.provider_type, raw_base)?;
            let prev_secrets = self.decrypt_provider_secrets(&existing)?;
            let origin_changed = !same_url_origin_and_path(&existing.base_url, &base_url);
            let tls_downgraded = !existing.allow_insecure_tls && input.allow_insecure_tls;
            let reusing_api_key =
                !input.clear_api_key && new_api_key.is_none() && prev_secrets.api_key.is_some();
            let reusing_password =
                !input.clear_password && new_password.is_none() && prev_secrets.password.is_some();
            if (origin_changed || tls_downgraded || provider_type_changed)
                && (reusing_api_key || reusing_password)
            {
                return Err(CoreError::validation(
                    "Changing provider type, URL origin, or enabling allow_insecure_tls requires re-entering stored credentials",
                    Some("api_key"),
                ));
            }
            if username.is_none() {
                username = Self::provider_username(&existing);
            }
            (
                base_url,
                if input.clear_api_key {
                    None
                } else {
                    new_api_key.or(prev_secrets.api_key)
                },
                if input.clear_password {
                    None
                } else {
                    new_password.or(prev_secrets.password)
                },
            )
        } else {
            let base_url = self.validate_base_url(input.provider_type, input.base_url.as_deref())?;
            (base_url, new_api_key, new_password)
        };

        let cfg = SubtitleProviderConfig {
            provider_type: input.provider_type,
            base_url,
            api_key: resolved_api_key.map(Into::into),
            username,
            password: resolved_password.map(Into::into),
            allow_insecure_tls: input.allow_insecure_tls,
            explicit_proxy: None,
            user_agent: DEFAULT_USER_AGENT.to_string(),
        };
        let provider = build_subtitle_provider(
            cfg,
            self.http_factory.clone(),
            self.http_resilience.clone(),
        )
        .map_err(|e| CoreError::validation(redact_secrets_in_text(&e.to_string()), Some("provider")))?;

        let started = Instant::now();
        match provider.test_connection().await {
            Ok(msg) => Ok(SubtitleProviderTestResult {
                ok: true,
                message: redact_secrets_in_text(&msg),
                latency_ms: started.elapsed().as_millis() as u64,
            }),
            Err(err) => Ok(SubtitleProviderTestResult {
                ok: false,
                message: redact_secrets_in_text(&err.to_string()),
                latency_ms: started.elapsed().as_millis() as u64,
            }),
        }
    }

    pub(super) async fn load_profiles_conn(
        conn: &DatabaseConnection,
    ) -> Result<Vec<SubtitleProfileView>, CoreError> {
        let profiles = subtitle_profiles::Entity::find()
            .order_by_asc(subtitle_profiles::Column::Name)
            .order_by_asc(subtitle_profiles::Column::Id)
            .all(conn)
            .await?;
        if profiles.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = profiles.iter().map(|p| p.id).collect();
        let all_items = subtitle_profile_items::Entity::find()
            .filter(subtitle_profile_items::Column::ProfileId.is_in(ids))
            .order_by_asc(subtitle_profile_items::Column::Id)
            .all(conn)
            .await?;
        let mut by_profile: HashMap<i64, Vec<SubtitleProfileItemView>> = HashMap::new();
        for item in all_items {
            by_profile
                .entry(item.profile_id)
                .or_default()
                .push(SubtitleProfileItemView {
                    id: item.id,
                    language: item.language,
                    forced: item.forced,
                    hearing_impaired: HearingImpairedPolicy::from_str(&item.hearing_impaired)
                        .unwrap_or(HearingImpairedPolicy::Exclude),
                    only_when_audio_mismatch: item.only_when_audio_mismatch,
                    min_score: item.min_score,
                });
        }
        Ok(profiles
            .into_iter()
            .map(|p| {
                let items = by_profile.remove(&p.id).unwrap_or_default();
                SubtitleProfileView {
                    id: p.id,
                    name: p.name,
                    ignore_embedded_pgs: p.ignore_embedded_pgs,
                    skip_hardcoded_subs: p.skip_hardcoded_subs,
                    auto_sync_timing: p.auto_sync_timing,
                    strip_sdh_when_standard: p.strip_sdh_when_standard,
                    upgrade_until_score: p.upgrade_until_score,
                    upgrade_window_days: p.upgrade_window_days,
                    hi_tag_style: HiTagStyle::from_str(&p.hi_tag_style).unwrap_or(HiTagStyle::Sdh),
                    mark_default_flag: p.mark_default_flag,
                    utf8_bom: p.utf8_bom,
                    items,
                    created_at: p.created_at.with_timezone(&Utc),
                    updated_at: p.updated_at.with_timezone(&Utc),
                }
            })
            .collect())
    }

    pub async fn list_profiles(&self) -> Result<Vec<SubtitleProfileView>, CoreError> {
        Self::load_profiles_conn(self.db.read().conn()).await
    }

    fn validate_profile_input(
        input: &SaveSubtitleProfileInput,
    ) -> Result<(String, Vec<ValidatedProfileItem>), CoreError> {
        let name = validate_name(&input.name, "name")?;
        if !(0..=120).contains(&input.upgrade_until_score) {
            return Err(CoreError::validation(
                "upgrade_until_score must be between 0 and 120",
                Some("upgrade_until_score"),
            ));
        }
        if !(0..=3650).contains(&input.upgrade_window_days) {
            return Err(CoreError::validation(
                "upgrade_window_days must be between 0 and 3650",
                Some("upgrade_window_days"),
            ));
        }
        if input.items.is_empty() || input.items.len() > MAX_PROFILE_ITEMS {
            return Err(CoreError::validation(
                format!("Profile must contain between 1 and {MAX_PROFILE_ITEMS} language items"),
                Some("items"),
            ));
        }
        let mut seen = BTreeSet::new();
        let mut normalized = Vec::with_capacity(input.items.len());
        for item in &input.items {
            let lang = canonicalize_subtitle_language(&item.language).ok_or_else(|| {
                CoreError::validation(
                    format!("Unsupported subtitle language code '{}'", item.language),
                    Some("items.language"),
                )
            })?;
            if !(0..=120).contains(&item.min_score) {
                return Err(CoreError::validation(
                    "min_score must be between 0 and 120",
                    Some("items.min_score"),
                ));
            }
            if !seen.insert((lang.clone(), item.forced)) {
                return Err(CoreError::validation(
                    format!(
                        "Duplicate language slot '({lang}, forced={})' in profile",
                        item.forced
                    ),
                    Some("items"),
                ));
            }
            normalized.push((
                lang,
                item.forced,
                item.hearing_impaired,
                item.only_when_audio_mismatch,
                item.min_score,
            ));
        }
        Ok((name, normalized))
    }

    pub async fn create_profile(
        &self,
        input: SaveSubtitleProfileInput,
    ) -> Result<SubtitleProfileView, CoreError> {
        let (name, items) = Self::validate_profile_input(&input)?;
        let now = Utc::now().fixed_offset();
        let created_id = self
            .db
            .write_tx_retry(|tx| {
                let name = name.clone();
                let items = items.clone();
                Box::pin(async move {
                    if subtitle_profiles::Entity::find()
                        .filter(subtitle_profiles::Column::Name.eq(&name))
                        .one(tx)
                        .await?
                        .is_some()
                    {
                        return Err(CoreError::Conflict(format!(
                            "Subtitle profile '{name}' already exists"
                        )));
                    }
                    let profile = subtitle_profiles::ActiveModel {
                        name: Set(name),
                        ignore_embedded_pgs: Set(input.ignore_embedded_pgs),
                        skip_hardcoded_subs: Set(input.skip_hardcoded_subs),
                        auto_sync_timing: Set(input.auto_sync_timing),
                        strip_sdh_when_standard: Set(input.strip_sdh_when_standard),
                        upgrade_until_score: Set(input.upgrade_until_score),
                        upgrade_window_days: Set(input.upgrade_window_days),
                        hi_tag_style: Set(input.hi_tag_style.as_str().to_string()),
                        mark_default_flag: Set(input.mark_default_flag),
                        utf8_bom: Set(input.utf8_bom),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    for (lang, forced, hi, mismatch, min_score) in items {
                        subtitle_profile_items::ActiveModel {
                            profile_id: Set(profile.id),
                            language: Set(lang),
                            forced: Set(forced),
                            hearing_impaired: Set(hi.as_str().to_string()),
                            only_when_audio_mismatch: Set(mismatch),
                            min_score: Set(min_score),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }
                    Ok::<_, CoreError>(profile.id)
                })
            })
            .await?;

        self.list_profiles()
            .await?
            .into_iter()
            .find(|p| p.id == created_id)
            .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Created subtitle profile vanished")))
    }

    pub async fn update_profile(
        &self,
        id: i64,
        input: SaveSubtitleProfileInput,
    ) -> Result<SubtitleProfileView, CoreError> {
        let (name, items) = Self::validate_profile_input(&input)?;
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx_retry(|tx| {
                let name = name.clone();
                let items = items.clone();
                Box::pin(async move {
                    let existing = subtitle_profiles::Entity::find_by_id(id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Subtitle profile {id} not found"))
                        })?;
                    if existing.name != name
                        && subtitle_profiles::Entity::find()
                            .filter(subtitle_profiles::Column::Name.eq(&name))
                            .one(tx)
                            .await?
                            .is_some()
                    {
                        return Err(CoreError::Conflict(format!(
                            "Subtitle profile '{name}' already exists"
                        )));
                    }
                    let mut am: subtitle_profiles::ActiveModel = existing.into();
                    am.name = Set(name);
                    am.ignore_embedded_pgs = Set(input.ignore_embedded_pgs);
                    am.skip_hardcoded_subs = Set(input.skip_hardcoded_subs);
                    am.auto_sync_timing = Set(input.auto_sync_timing);
                    am.strip_sdh_when_standard = Set(input.strip_sdh_when_standard);
                    am.upgrade_until_score = Set(input.upgrade_until_score);
                    am.upgrade_window_days = Set(input.upgrade_window_days);
                    am.hi_tag_style = Set(input.hi_tag_style.as_str().to_string());
                    am.mark_default_flag = Set(input.mark_default_flag);
                    am.utf8_bom = Set(input.utf8_bom);
                    am.updated_at = Set(now);
                    am.update(tx).await?;

                    subtitle_profile_items::Entity::delete_many()
                        .filter(subtitle_profile_items::Column::ProfileId.eq(id))
                        .exec(tx)
                        .await?;
                    for (lang, forced, hi, mismatch, min_score) in items {
                        subtitle_profile_items::ActiveModel {
                            profile_id: Set(id),
                            language: Set(lang),
                            forced: Set(forced),
                            hearing_impaired: Set(hi.as_str().to_string()),
                            only_when_audio_mismatch: Set(mismatch),
                            min_score: Set(min_score),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.list_profiles()
            .await?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Updated subtitle profile vanished")))
    }

    pub async fn delete_profile(&self, id: i64) -> Result<(), CoreError> {
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let res = subtitle_profiles::Entity::delete_by_id(id)
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Subtitle profile {id} not found"
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

}


#[async_trait]
impl SubtitleHealthLookup for SubtitleService {
    async fn subtitle_health_issues(&self) -> Result<Vec<SubtitleProviderHealthIssue>, CoreError> {
        let conn = self.db.read().conn();
        let now = Utc::now();
        let providers = subtitle_providers::Entity::find()
            .filter(subtitle_providers::Column::Enabled.eq(true))
            .order_by_asc(subtitle_providers::Column::Priority)
            .all(conn)
            .await?;

        let mut issues = Vec::new();
        for p in providers {
            let quota_empty = p.quota_remaining == Some(0)
                && p.quota_reset_at
                    .map(|r| r.with_timezone(&Utc) > now)
                    .unwrap_or(true);
            if quota_empty {
                let reset_note = p
                    .quota_reset_at
                    .map(|r| format!(" (resets {})", r.with_timezone(&Utc).format("%Y-%m-%d %H:%M UTC")))
                    .unwrap_or_default();
                issues.push(SubtitleProviderHealthIssue {
                    provider_name: p.name.clone(),
                    is_error: false,
                    message: format!(
                        "Subtitle provider '{}' daily quota is exhausted{reset_note}.",
                        p.name
                    ),
                });
                continue;
            }
            if let Some(backoff) = p.backoff_until
                && backoff.with_timezone(&Utc) > now
            {
                let err_tail = p
                    .last_error
                    .as_deref()
                    .map(redact_secrets_in_text)
                    .map(|s| format!(": {s}"))
                    .unwrap_or_default();
                issues.push(SubtitleProviderHealthIssue {
                    provider_name: p.name.clone(),
                    is_error: false,
                    message: format!(
                        "Subtitle provider '{}' is in backoff until {}{err_tail}",
                        p.name,
                        backoff.with_timezone(&Utc).format("%H:%M UTC")
                    ),
                });
            } else if p.consecutive_failures >= 3
                && let Some(ref err) = p.last_error
            {
                issues.push(SubtitleProviderHealthIssue {
                    provider_name: p.name.clone(),
                    is_error: false,
                    message: format!(
                        "Subtitle provider '{}' reported {} consecutive failures: {}",
                        p.name,
                        p.consecutive_failures,
                        redact_secrets_in_text(err)
                    ),
                });
            }
        }
        Ok(issues)
    }
}

fn validate_name(raw: &str, field: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > MAX_NAME_CHARS || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must be between 1 and {MAX_NAME_CHARS} printable characters"),
            Some(field),
        ));
    }
    Ok(trimmed.to_string())
}

fn clean_opt_string(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn clean_secret_opt(raw: Option<secrecy::SecretString>) -> Option<String> {
    raw.map(|s| s.expose_secret().trim().to_string())
        .filter(|s| !s.is_empty())
}

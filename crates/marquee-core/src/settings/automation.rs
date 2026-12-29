//! Automation settings validation, secret origin-binding, and atomic schedule synchronization.
//!
//! Owns [`validate_and_normalize_automation`], [`check_automation_secret_origin_binding`],
//! [`sync_automation_schedules_tx`], and `SettingsService::{get_automation*, update_automation*}`.
//! Does *not* own job execution (`crate::jobs`) or Cross-Seed delivery (`crate::importer::cross_seed`).
//! Invariants: settings, encrypted secrets, and `job_schedules` intervals commit atomically inside
//! a single `write_tx` with PG advisory lock serialization.

use chrono::{Duration, Utc};
use marquee_db::{acquire_tx_advisory_locks, entities::job_schedules};
use marquee_integrations::http::same_url_origin;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};

use crate::error::CoreError;

use super::{
    AutomationSecrets, AutomationSettings, AutomationSettingsView, CONFIG_KEY_AUTOMATION,
    CONFIG_KEY_AUTOMATION_SECRETS, SCHEMA_VERSION, SettingsService, UpdateAutomationSettingsInput,
    validate_clean_url, validate_optional_secret,
};

/// Validates and normalizes `AutomationSettings` in place.
/// Shared by `SettingsService::update_automation*` and backup restore validation.
pub fn validate_and_normalize_automation(input: &mut AutomationSettings) -> Result<(), CoreError> {
    if input.rss_sync_interval_minutes < 5 || input.rss_sync_interval_minutes > 1440 {
        return Err(CoreError::validation(
            "rss_sync_interval_minutes must be between 5 and 1440",
            Some("rss_sync_interval_minutes"),
        ));
    }
    if input.missing_upgrade_sweep_interval_minutes < 15
        || input.missing_upgrade_sweep_interval_minutes > 10_080
    {
        return Err(CoreError::validation(
            "missing_upgrade_sweep_interval_minutes must be between 15 and 10080",
            Some("missing_upgrade_sweep_interval_minutes"),
        ));
    }
    if input.cdh_interval_seconds < 15 || input.cdh_interval_seconds > 3600 {
        return Err(CoreError::validation(
            "cdh_interval_seconds must be between 15 and 3600",
            Some("cdh_interval_seconds"),
        ));
    }
    if input.max_concurrent_downloads < 0 || input.max_concurrent_downloads > 100 {
        return Err(CoreError::validation(
            "max_concurrent_downloads must be between 0 (unlimited) and 100",
            Some("max_concurrent_downloads"),
        ));
    }
    if input.max_stalled_mins < 1 || input.max_stalled_mins > 43_200 {
        return Err(CoreError::validation(
            "max_stalled_mins must be between 1 and 43200",
            Some("max_stalled_mins"),
        ));
    }
    if input.max_metadata_mins < 1 || input.max_metadata_mins > 10_080 {
        return Err(CoreError::validation(
            "max_metadata_mins must be between 1 and 10080",
            Some("max_metadata_mins"),
        ));
    }
    if input.min_download_speed_kbps < 0 || input.min_download_speed_kbps > 1_000_000 {
        return Err(CoreError::validation(
            "min_download_speed_kbps must be between 0 and 1000000",
            Some("min_download_speed_kbps"),
        ));
    }
    if input.max_download_eta_hours < 0 || input.max_download_eta_hours > 720 {
        return Err(CoreError::validation(
            "max_download_eta_hours must be between 0 and 720",
            Some("max_download_eta_hours"),
        ));
    }
    if input.stalled_max_progress_pct < 0 || input.stalled_max_progress_pct > 100 {
        return Err(CoreError::validation(
            "stalled_max_progress_pct must be between 0 and 100",
            Some("stalled_max_progress_pct"),
        ));
    }
    if input.sweep_batch_size < 1 || input.sweep_batch_size > 500 {
        return Err(CoreError::validation(
            "sweep_batch_size must be between 1 and 500",
            Some("sweep_batch_size"),
        ));
    }
    if input.sweep_cooldown_hours < 0 || input.sweep_cooldown_hours > 720 {
        return Err(CoreError::validation(
            "sweep_cooldown_hours must be between 0 and 720",
            Some("sweep_cooldown_hours"),
        ));
    }
    if input.max_auto_grabs_per_hour < 0 || input.max_auto_grabs_per_hour > 1_000 {
        return Err(CoreError::validation(
            "max_auto_grabs_per_hour must be between 0 and 1000",
            Some("max_auto_grabs_per_hour"),
        ));
    }
    if !(0..=100_000).contains(&input.seadex_preferred_bonus) {
        return Err(CoreError::validation(
            "seadex_preferred_bonus must be between 0 and 100000",
            Some("seadex_preferred_bonus"),
        ));
    }
    if !(0..=100_000).contains(&input.seadex_best_bonus) {
        return Err(CoreError::validation(
            "seadex_best_bonus must be between 0 and 100000",
            Some("seadex_best_bonus"),
        ));
    }
    if let Some(ratio) = input.default_seed_ratio_limit
        && (!ratio.is_finite() || !(0.0..=1_000.0).contains(&ratio))
    {
        return Err(CoreError::validation(
            "default_seed_ratio_limit must be a finite number between 0 and 1000",
            Some("default_seed_ratio_limit"),
        ));
    }
    if let Some(mins) = input.default_seed_time_limit_mins
        && !(0..=525_600).contains(&mins)
    {
        return Err(CoreError::validation(
            "default_seed_time_limit_mins must be between 0 and 525600",
            Some("default_seed_time_limit_mins"),
        ));
    }
    if input.dead_tracker_grace_mins != 0 && !(5..=1440).contains(&input.dead_tracker_grace_mins) {
        return Err(CoreError::validation(
            "dead_tracker_grace_mins must be 0 (disabled) or between 5 and 1440",
            Some("dead_tracker_grace_mins"),
        ));
    }
    if !(6..=720).contains(&input.min_orphan_age_hours) {
        return Err(CoreError::validation(
            "min_orphan_age_hours must be between 6 and 720",
            Some("min_orphan_age_hours"),
        ));
    }
    if !(0..=100_000).contains(&input.orphan_health_threshold_gb) {
        return Err(CoreError::validation(
            "orphan_health_threshold_gb must be between 0 and 100000",
            Some("orphan_health_threshold_gb"),
        ));
    }
    if input.orphan_scan_roots.len() > 32 {
        return Err(CoreError::validation(
            "orphan_scan_roots must contain at most 32 directories",
            Some("orphan_scan_roots"),
        ));
    }
    let mut normalized_roots: Vec<String> = Vec::with_capacity(input.orphan_scan_roots.len());
    for raw in &input.orphan_scan_roots {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > 4096 || trimmed.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "orphan_scan_roots entries must be <= 4096 characters without control characters",
                Some("orphan_scan_roots"),
            ));
        }
        let p = std::path::Path::new(trimmed);
        if !p.is_absolute()
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(CoreError::validation(
                format!("orphan_scan_roots entry '{trimmed}' must be a clean absolute path without '..'"),
                Some("orphan_scan_roots"),
            ));
        }
        let clean = trimmed.trim_end_matches(['/', '\\']);
        let canonical_str = if clean.is_empty() {
            return Err(CoreError::validation(
                "orphan_scan_roots cannot contain the filesystem root directory",
                Some("orphan_scan_roots"),
            ));
        } else {
            clean.to_string()
        };
        let dup = normalized_roots.iter().any(|existing| {
            if cfg!(windows) {
                existing.eq_ignore_ascii_case(&canonical_str)
            } else {
                existing == &canonical_str
            }
        });
        if !dup {
            normalized_roots.push(canonical_str);
        }
    }
    input.orphan_scan_roots = normalized_roots;
    let normalized_proto = input.protocol_preference.trim().to_ascii_lowercase();
    input.protocol_preference = match normalized_proto.as_str() {
        "" | "none" => "none".to_string(),
        "prefer_usenet" | "usenet" => "prefer_usenet".to_string(),
        "prefer_torrent" | "torrent" => "prefer_torrent".to_string(),
        other => {
            return Err(CoreError::validation(
                format!(
                    "Invalid protocol_preference '{other}'; expected none, prefer_usenet, or prefer_torrent"
                ),
                Some("protocol_preference"),
            ));
        }
    };
    if let Some(ref url) = input.cross_seed_webhook_url {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            input.cross_seed_webhook_url = None;
        } else {
            input.cross_seed_webhook_url =
                Some(validate_clean_url(trimmed, "cross_seed_webhook_url")?);
        }
    }
    Ok(())
}

/// Checks whether updating `cross_seed_webhook_url` without replacing `cross_seed_api_key`
/// would send a stored key to a different origin. Returns `true` if the stored key should be cleared.
pub(crate) fn check_automation_secret_origin_binding(
    prev: &AutomationSettings,
    next: &AutomationSettings,
    secrets: &AutomationSecrets,
    incoming_key_present: bool,
) -> Result<bool, CoreError> {
    let has_stored_key = secrets
        .cross_seed_api_key
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if incoming_key_present || !has_stored_key {
        return Ok(false);
    }
    let prev_url = prev
        .cross_seed_webhook_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let next_url = next
        .cross_seed_webhook_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (prev_url, next_url) {
        (Some(p), Some(n)) if same_url_origin(p, n) => {
            if !prev.cross_seed_allow_insecure_tls && next.cross_seed_allow_insecure_tls {
                return Err(CoreError::validation(
                    "Enabling cross_seed_allow_insecure_tls requires providing a new cross_seed_api_key or clearing it explicitly",
                    Some("cross_seed_api_key"),
                ));
            }
            Ok(false)
        }
        (None, None) => Ok(false),
        (Some(_), None) => Ok(true),
        (None, Some(_)) | (Some(_), Some(_)) => Err(CoreError::validation(
            "Changing cross_seed_webhook_url origin requires providing a new cross_seed_api_key or clearing it explicitly",
            Some("cross_seed_api_key"),
        )),
    }
}

/// Updates the `job_schedules` intervals matching `settings` inside an existing write transaction.
pub(crate) async fn sync_automation_schedules_tx(
    tx: &sea_orm::DatabaseTransaction,
    settings: &AutomationSettings,
) -> Result<(), CoreError> {
    let updates: [(&str, i32); 3] = [
        (
            "rss_sync",
            settings.rss_sync_interval_minutes.saturating_mul(60).max(60),
        ),
        (
            "missing_upgrade_sweep",
            settings
                .missing_upgrade_sweep_interval_minutes
                .saturating_mul(60)
                .max(60),
        ),
        (
            "completed_download_handling",
            settings.cdh_interval_seconds.max(15),
        ),
    ];
    let now = Utc::now();
    for (task_key, interval_secs) in updates {
        if let Some(sched) = job_schedules::Entity::find_by_id(task_key).one(tx).await? {
            let max_next = (now + Duration::seconds(i64::from(interval_secs))).fixed_offset();
            let mut am: job_schedules::ActiveModel = sched.clone().into();
            am.interval_secs = Set(interval_secs);
            if sched.next_run_at > max_next {
                am.next_run_at = Set(max_next);
            }
            am.update(tx).await?;
        }
    }
    Ok(())
}

impl SettingsService {
    pub async fn get_automation(&self) -> Result<AutomationSettings, CoreError> {
        Ok(self
            .config
            .get_json::<AutomationSettings>(CONFIG_KEY_AUTOMATION)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn update_automation(
        &self,
        input: AutomationSettings,
    ) -> Result<AutomationSettings, CoreError> {
        let view = self
            .update_automation_with_secrets(UpdateAutomationSettingsInput {
                settings: input,
                cross_seed_api_key: None,
            })
            .await?;
        Ok(view.settings)
    }

    pub async fn get_automation_secrets(&self) -> Result<AutomationSecrets, CoreError> {
        Ok(self
            .config
            .get_json::<AutomationSecrets>(CONFIG_KEY_AUTOMATION_SECRETS)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn get_automation_view(&self) -> Result<AutomationSettingsView, CoreError> {
        let settings = self.get_automation().await?;
        let secrets = self.get_automation_secrets().await?;
        Ok(AutomationSettingsView {
            settings,
            has_cross_seed_api_key: secrets
                .cross_seed_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        })
    }

    pub async fn update_automation_with_secrets(
        &self,
        mut input: UpdateAutomationSettingsInput,
    ) -> Result<AutomationSettingsView, CoreError> {
        validate_and_normalize_automation(&mut input.settings)?;
        let incoming_key = input
            .cross_seed_api_key
            .as_ref()
            .map(|s| validate_optional_secret(s, "cross_seed_api_key", 4096))
            .transpose()?;
        let config = self.config.clone();
        let next = input.settings.clone();

        let (secret_changed, has_key) = self
            .config
            .db()
            .write_tx_retry(|tx| {
                let config = config.clone();
                let next = next.clone();
                let incoming_key = incoming_key.clone();
                Box::pin(async move {
                    let lock_a = format!("setting:{CONFIG_KEY_AUTOMATION}");
                    let lock_b = format!("setting:{CONFIG_KEY_AUTOMATION_SECRETS}");
                    acquire_tx_advisory_locks(tx, &[&lock_a, &lock_b]).await?;
                    let prev: AutomationSettings = config
                        .get_json_tx(tx, CONFIG_KEY_AUTOMATION)
                        .await?
                        .unwrap_or_default();
                    let mut secrets: AutomationSecrets = config
                        .get_secret_json_tx(tx, CONFIG_KEY_AUTOMATION_SECRETS)
                        .await?
                        .unwrap_or_default();
                    let mut secret_changed = check_automation_secret_origin_binding(
                        &prev,
                        &next,
                        &secrets,
                        incoming_key.is_some(),
                    )?;
                    if secret_changed {
                        secrets.cross_seed_api_key = None;
                    }
                    if let Some(val) = incoming_key {
                        secrets.cross_seed_api_key = val;
                        secret_changed = true;
                    }
                    config
                        .upsert_json_tx(tx, CONFIG_KEY_AUTOMATION, &next, SCHEMA_VERSION)
                        .await?;
                    if secret_changed {
                        config
                            .upsert_secret_json_tx(
                                tx,
                                CONFIG_KEY_AUTOMATION_SECRETS,
                                &secrets,
                                SCHEMA_VERSION,
                            )
                            .await?;
                    }
                    sync_automation_schedules_tx(tx, &next).await?;
                    let has_key = secrets
                        .cross_seed_api_key
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    Ok::<(bool, bool), CoreError>((secret_changed, has_key))
                })
            })
            .await?;

        if secret_changed {
            self.config
                .invalidate_keys(&[CONFIG_KEY_AUTOMATION, CONFIG_KEY_AUTOMATION_SECRETS])
                .await;
        } else {
            self.config.invalidate_key(CONFIG_KEY_AUTOMATION).await;
        }

        Ok(AutomationSettingsView {
            settings: input.settings,
            has_cross_seed_api_key: has_key,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::resilience::HttpResilience;

    #[test]
    fn validate_automation_rejects_nan_negatives_and_invalid_protocol() {
        let mut ok = AutomationSettings::default();
        assert!(validate_and_normalize_automation(&mut ok).is_ok());

        let mut bad_nan = AutomationSettings {
            default_seed_ratio_limit: Some(f64::NAN),
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_nan).is_err());

        let mut bad_stalled = AutomationSettings {
            max_stalled_mins: 0,
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_stalled).is_err());

        let mut bad_seadex = AutomationSettings {
            seadex_best_bonus: 100_001,
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_seadex).is_err());

        let mut bad_proto = AutomationSettings {
            protocol_preference: "ftp".to_string(),
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_proto).is_err());

        let mut bad_grace_low = AutomationSettings {
            dead_tracker_grace_mins: 3,
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_grace_low).is_err());

        let mut grace_disabled = AutomationSettings {
            dead_tracker_grace_mins: 0,
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut grace_disabled).is_ok());

        let mut alias_proto = AutomationSettings {
            protocol_preference: "USENET".to_string(),
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut alias_proto).is_ok());
        assert_eq!(alias_proto.protocol_preference, "prefer_usenet");

        let mut bad_webhook = AutomationSettings {
            cross_seed_webhook_url: Some("https://user:pass@cross-seed.local/api/webhook".into()),
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_webhook).is_err());
    }

    #[test]
    fn enabling_cross_seed_insecure_tls_requires_explicit_key_confirmation() {
        let prev = AutomationSettings {
            cross_seed_webhook_url: Some("https://cross-seed.local/api/webhook".into()),
            cross_seed_allow_insecure_tls: false,
            ..Default::default()
        };
        let next = AutomationSettings {
            cross_seed_webhook_url: Some("https://cross-seed.local/api/webhook".into()),
            cross_seed_allow_insecure_tls: true,
            ..Default::default()
        };
        let secrets = AutomationSecrets {
            cross_seed_api_key: Some("existing-secret".into()),
        };
        assert!(check_automation_secret_origin_binding(&prev, &next, &secrets, false).is_err());
        assert!(check_automation_secret_origin_binding(&prev, &next, &secrets, true).is_ok());
    }

    #[tokio::test]
    async fn update_automation_syncs_job_schedule_intervals() {
        use std::sync::Arc;
        use tempfile::TempDir;
        use crate::config_store::ConfigStore;
        use crate::crypto::SecretKey;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("settings_sched.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let svc = SettingsService::new(cfg, HttpClientFactory::new_default())
            .with_http_resilience(HttpResilience::new());

        let auto = AutomationSettings {
            rss_sync_interval_minutes: 20,
            missing_upgrade_sweep_interval_minutes: 90,
            cdh_interval_seconds: 45,
            ..Default::default()
        };
        svc.update_automation(auto).await.unwrap();

        let rss = job_schedules::Entity::find_by_id("rss_sync")
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        let sweep = job_schedules::Entity::find_by_id("missing_upgrade_sweep")
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        let cdh = job_schedules::Entity::find_by_id("completed_download_handling")
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rss.interval_secs, 1200);
        assert_eq!(sweep.interval_secs, 5400);
        assert_eq!(cdh.interval_secs, 45);
    }
}

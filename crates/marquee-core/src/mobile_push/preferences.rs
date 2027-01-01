//! Per-user mobile push notification preferences and DST-aware quiet hours evaluation.
//!
//! Owns `MobilePushService::{get_preferences, update_preferences}`, [`default_categories_map`],
//! and [`is_in_quiet_hours`] backed by bundled pure-Rust `jiff` IANA timezone database.
//! Does *not* own push device CRUD (`devices.rs`) or outbox delivery (`outbox.rs`).
//! Invariants: unknown category keys are rejected with `400`; quiet hours require both start and
//! end in `0..=1439` with `start != end`; `quiet_hours_tz` must resolve via `jiff::tz::TimeZone::get`.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use sea_orm::{EntityTrait, Set, sea_query::OnConflict};

use marquee_db::PgLockExt;
use marquee_db::entities::{user_push_preferences, users};
use marquee_domain::UserId;

use crate::auth::AuthPrincipal;
use crate::error::CoreError;

use super::{
    ALL_MOBILE_CATEGORIES, MobilePushService, PushPreferencesView, UpdatePushPreferencesInput,
};

pub(super) fn default_categories_map() -> BTreeMap<String, bool> {
    ALL_MOBILE_CATEGORIES
        .iter()
        .map(|k| ((*k).to_string(), true))
        .collect()
}

pub(super) fn merge_categories_json(raw: &str) -> BTreeMap<String, bool> {
    let mut map = default_categories_map();
    if let Ok(parsed) = serde_json::from_str::<BTreeMap<String, bool>>(raw) {
        for (k, v) in parsed {
            if map.contains_key(&k) {
                map.insert(k, v);
            }
        }
    }
    map
}

pub(super) fn prefs_model_to_view(row: user_push_preferences::Model) -> PushPreferencesView {
    PushPreferencesView {
        enabled: row.enabled,
        categories: merge_categories_json(&row.categories_json),
        quiet_hours_start_min: row.quiet_hours_start_min,
        quiet_hours_end_min: row.quiet_hours_end_min,
        quiet_hours_tz: row.quiet_hours_tz,
        updated_at: Some(row.updated_at.with_timezone(&Utc)),
    }
}

pub(super) fn default_prefs_view() -> PushPreferencesView {
    PushPreferencesView {
        enabled: true,
        categories: default_categories_map(),
        quiet_hours_start_min: None,
        quiet_hours_end_min: None,
        quiet_hours_tz: None,
        updated_at: None,
    }
}

/// Evaluates whether `now_utc` falls inside the user's configured `[start_min, end_min)` quiet
/// hours window in their IANA timezone (DST-aware via bundled `jiff-tzdb`).
pub fn is_in_quiet_hours(prefs: &PushPreferencesView, now_utc: DateTime<Utc>) -> bool {
    let (Some(start), Some(end)) = (prefs.quiet_hours_start_min, prefs.quiet_hours_end_min) else {
        return false;
    };
    if !(0..=1439).contains(&start) || !(0..=1439).contains(&end) || start == end {
        return false;
    }
    let tz_name = prefs
        .quiet_hours_tz
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("UTC");
    let tz = jiff::tz::TimeZone::get(tz_name).unwrap_or(jiff::tz::TimeZone::UTC);
    let Ok(ts) = jiff::Timestamp::from_second(now_utc.timestamp()) else {
        return false;
    };
    let dt = tz.to_datetime(ts);
    let minute_of_day = i32::from(dt.hour()) * 60 + i32::from(dt.minute());
    if start < end {
        minute_of_day >= start && minute_of_day < end
    } else {
        minute_of_day >= start || minute_of_day < end
    }
}

fn validate_timezone(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "quiet_hours_tz must be a valid IANA timezone name",
            Some("quiet_hours_tz"),
        ));
    }
    jiff::tz::TimeZone::get(trimmed).map_err(|_| {
        CoreError::validation(
            format!("Unknown IANA timezone '{trimmed}'"),
            Some("quiet_hours_tz"),
        )
    })?;
    Ok(trimmed.to_string())
}

impl MobilePushService {
    /// Returns the user's push notification preferences (`ReadDb`-only; defaults all categories on).
    pub async fn get_preferences(&self, user_id: UserId) -> Result<PushPreferencesView, CoreError> {
        let row = user_push_preferences::Entity::find_by_id(user_id.to_string())
            .one(self.inner.db.read().conn())
            .await?;
        Ok(row.map(prefs_model_to_view).unwrap_or_else(default_prefs_view))
    }

    /// Validates and persists the calling interactive user's push notification preferences.
    pub async fn update_preferences(
        &self,
        principal: &AuthPrincipal,
        input: UpdatePushPreferencesInput,
    ) -> Result<PushPreferencesView, CoreError> {
        principal.require_session()?;

        let mut categories = default_categories_map();
        for (key, enabled) in &input.categories {
            if !categories.contains_key(key) {
                return Err(CoreError::validation(
                    format!("Unknown mobile notification category '{key}'"),
                    Some("categories"),
                ));
            }
            categories.insert(key.clone(), *enabled);
        }

        let (start_min, end_min, tz) = match (input.quiet_hours_start_min, input.quiet_hours_end_min) {
            (None, None) => {
                let tz_opt = match input.quiet_hours_tz.as_deref().map(str::trim) {
                    Some(raw) if !raw.is_empty() => Some(validate_timezone(raw)?),
                    _ => None,
                };
                (None, None, tz_opt)
            }
            (Some(s), Some(e)) => {
                if !(0..=1439).contains(&s) || !(0..=1439).contains(&e) {
                    return Err(CoreError::validation(
                        "Quiet hours minutes must be between 0 and 1439",
                        Some("quiet_hours_start_min"),
                    ));
                }
                if s == e {
                    return Err(CoreError::validation(
                        "Quiet hours start and end must differ",
                        Some("quiet_hours_end_min"),
                    ));
                }
                let tz_str = match input.quiet_hours_tz.as_deref().map(str::trim) {
                    Some(raw) if !raw.is_empty() => validate_timezone(raw)?,
                    _ => "UTC".to_string(),
                };
                (Some(s), Some(e), Some(tz_str))
            }
            _ => {
                return Err(CoreError::validation(
                    "Both quiet_hours_start_min and quiet_hours_end_min must be set together",
                    Some("quiet_hours_start_min"),
                ));
            }
        };

        let categories_json = serde_json::to_string(&categories).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed serializing push preferences: {e}"))
        })?;
        let uid = principal.user_id.to_string();
        let now = Utc::now().fixed_offset();

        self.inner
            .db
            .write_tx_retry(|tx| {
                let uid = uid.clone();
                let categories_json = categories_json.clone();
                let tz = tz.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    let model = user_push_preferences::ActiveModel {
                        user_id: Set(uid),
                        enabled: Set(input.enabled),
                        categories_json: Set(categories_json),
                        quiet_hours_start_min: Set(start_min),
                        quiet_hours_end_min: Set(end_min),
                        quiet_hours_tz: Set(tz),
                        updated_at: Set(now),
                    };
                    user_push_preferences::Entity::insert(model)
                        .on_conflict(
                            OnConflict::column(user_push_preferences::Column::UserId)
                                .update_columns([
                                    user_push_preferences::Column::Enabled,
                                    user_push_preferences::Column::CategoriesJson,
                                    user_push_preferences::Column::QuietHoursStartMin,
                                    user_push_preferences::Column::QuietHoursEndMin,
                                    user_push_preferences::Column::QuietHoursTz,
                                    user_push_preferences::Column::UpdatedAt,
                                ])
                                .to_owned(),
                        )
                        .exec(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        self.get_preferences(principal.user_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn make_prefs(start: i32, end: i32, tz: &str) -> PushPreferencesView {
        PushPreferencesView {
            enabled: true,
            categories: default_categories_map(),
            quiet_hours_start_min: Some(start),
            quiet_hours_end_min: Some(end),
            quiet_hours_tz: Some(tz.to_string()),
            updated_at: None,
        }
    }

    #[test]
    fn quiet_hours_handles_same_day_overnight_and_dst() {
        // Same-day window: 09:00..17:00 UTC
        let same_day = make_prefs(9 * 60, 17 * 60, "UTC");
        assert!(!is_in_quiet_hours(&same_day, Utc.with_ymd_and_hms(2026, 6, 1, 8, 59, 0).unwrap()));
        assert!(is_in_quiet_hours(&same_day, Utc.with_ymd_and_hms(2026, 6, 1, 9, 0, 0).unwrap()));
        assert!(is_in_quiet_hours(&same_day, Utc.with_ymd_and_hms(2026, 6, 1, 16, 59, 0).unwrap()));
        assert!(!is_in_quiet_hours(&same_day, Utc.with_ymd_and_hms(2026, 6, 1, 17, 0, 0).unwrap()));

        // Overnight window: 22:00..07:00 America/New_York
        let overnight = make_prefs(22 * 60, 7 * 60, "America/New_York");
        // Winter (EST = UTC-5): 03:30 UTC == 22:30 EST -> quiet
        assert!(is_in_quiet_hours(&overnight, Utc.with_ymd_and_hms(2026, 1, 15, 3, 30, 0).unwrap()));
        // Winter (EST = UTC-5): 12:00 UTC == 07:00 EST -> awake
        assert!(!is_in_quiet_hours(&overnight, Utc.with_ymd_and_hms(2026, 1, 15, 12, 0, 0).unwrap()));
        // Summer (EDT = UTC-4): 02:30 UTC == 22:30 EDT -> quiet
        assert!(is_in_quiet_hours(&overnight, Utc.with_ymd_and_hms(2026, 7, 15, 2, 30, 0).unwrap()));
        // Summer (EDT = UTC-4): 01:30 UTC == 21:30 EDT -> awake
        assert!(!is_in_quiet_hours(&overnight, Utc.with_ymd_and_hms(2026, 7, 15, 1, 30, 0).unwrap()));
    }
}

//! Pure lifecycle & storage retention rule engine, smart presets, and safety limits.
//!
//! Owns [`RetentionTriggerMode`], [`RetentionActionKind`], [`RetentionCandidateState`],
//! [`WatchedByRequesterMode`], [`RetentionPresetId`], [`RetentionScope`], [`RetentionConditions`],
//! [`RetentionActionConfig`], [`RetentionRuleSpec`], [`RetentionPresetSpec`],
//! [`retention_presets`], [`RetentionSafetyLimits`], [`RetentionTargetSnapshot`],
//! [`RetentionMatchedCandidate`], [`RetentionEvalResult`], and [`evaluate_rule_candidates`].
//! Does *not* own DB persistence, disk probing, or Recycle Bin execution (`marquee-core::retention`).
//! Invariant: zero `sqlx`/`sea-orm`, zero `tokio`, zero `axum`, and zero HTTP clients.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{LibraryId, MediaItemId, QualityProfileId, TagId, UserId, VersionTargetId};

const SECONDS_PER_DAY: i64 = 86_400;

pub const MIN_RETENTION_GRACE_DAYS: i32 = 0;
pub const MAX_RETENTION_GRACE_DAYS: i32 = 90;
pub const DEFAULT_RETENTION_GRACE_DAYS: i32 = 14;
pub const DEFAULT_MAX_CANDIDATES_PER_RUN: usize = 50;
pub const DEFAULT_MAX_LIBRARY_PERCENT_PER_RUN: u32 = 10;
pub const DEFAULT_MAX_WATCH_SYNC_STALENESS_HOURS: i64 = 24;
pub const DEFAULT_IN_PROGRESS_GUARD_DAYS: i64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetentionTriggerMode {
    Scheduled,
    DiskWatermark,
}

impl RetentionTriggerMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::DiskWatermark => "disk_watermark",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "scheduled" => Some(Self::Scheduled),
            "disk_watermark" => Some(Self::DiskWatermark),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetentionActionKind {
    PruneTarget,
    DowngradeToSibling,
    RollingSeriesWindow,
}

impl RetentionActionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PruneTarget => "prune_target",
            Self::DowngradeToSibling => "downgrade_to_sibling",
            Self::RollingSeriesWindow => "rolling_series_window",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "prune_target" => Some(Self::PruneTarget),
            "downgrade_to_sibling" => Some(Self::DowngradeToSibling),
            "rolling_series_window" => Some(Self::RollingSeriesWindow),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetentionCandidateState {
    LeavingSoon,
    AwaitingDowngradeImport,
    Executing,
}

impl RetentionCandidateState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LeavingSoon => "leaving_soon",
            Self::AwaitingDowngradeImport => "awaiting_downgrade_import",
            Self::Executing => "executing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchedByRequesterMode {
    AllRequesters,
    AnyRequester,
    UnrequestedOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetentionPresetId {
    WatchedRequestCleanup,
    Tiered4kDowngrade,
    StaleUnwatchedBacklog,
    RollingSeriesWindow,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RetentionScope {
    #[serde(default)]
    pub library_ids: Vec<LibraryId>,
    #[serde(default)]
    pub media_types: Vec<String>,
    #[serde(default)]
    pub quality_profile_ids: Vec<QualityProfileId>,
    #[serde(default)]
    pub include_tag_ids: Vec<TagId>,
    #[serde(default)]
    pub exclude_tag_ids: Vec<TagId>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RetentionConditions {
    #[serde(default)]
    pub min_imported_days: Option<i64>,
    #[serde(default)]
    pub min_released_days: Option<i64>,
    #[serde(default)]
    pub unwatched_only: bool,
    #[serde(default)]
    pub min_days_since_last_watch: Option<i64>,
    #[serde(default)]
    pub watched_by_requester: Option<WatchedByRequesterMode>,
    #[serde(default)]
    pub series_abandoned_days: Option<i64>,
    #[serde(default)]
    pub was_requested: Option<bool>,
    #[serde(default = "default_true")]
    pub exclude_on_watchlist: bool,
    #[serde(default)]
    pub imdb_rating_below: Option<f64>,
    #[serde(default)]
    pub size_gb_above: Option<f64>,
    #[serde(default)]
    pub series_ended_only: bool,
}

const fn default_true() -> bool {
    true
}

impl RetentionConditions {
    /// Returns `true` if any predicate requires fresh watch-history sync data.
    pub fn uses_watch_predicates(&self) -> bool {
        self.unwatched_only
            || self.min_days_since_last_watch.is_some()
            || self.watched_by_requester.is_some()
            || self.series_abandoned_days.is_some()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RetentionActionConfig {
    /// Sibling profile to ensure exists before retiring a high-tier target (`DowngradeToSibling`).
    #[serde(default)]
    pub ensure_sibling_profile_id: Option<QualityProfileId>,
    /// Optional destination library for auto-acquired sibling (`DowngradeToSibling`).
    #[serde(default)]
    pub ensure_sibling_library_id: Option<LibraryId>,
    /// Number of newest episodes to keep (`RollingSeriesWindow`).
    #[serde(default)]
    pub keep_newest_episodes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RetentionRuleSpec {
    pub trigger_mode: RetentionTriggerMode,
    pub trigger_free_gb: Option<i64>,
    pub target_free_gb: Option<i64>,
    pub grace_days: i32,
    pub scope: RetentionScope,
    pub conditions: RetentionConditions,
    pub action_kind: RetentionActionKind,
    pub keep_unmonitored_target: bool,
    pub action_config: RetentionActionConfig,
    pub add_import_exclusion: bool,
    pub respect_active_seeding: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RetentionPresetSpec {
    pub id: RetentionPresetId,
    pub name: String,
    pub description: String,
    pub rule: RetentionRuleSpec,
}

/// Returns the 4 built-in one-click Smart Presets from `V3_RETENTION_TECH_SPEC.md` §4.1.
pub fn retention_presets() -> Vec<RetentionPresetSpec> {
    vec![
        RetentionPresetSpec {
            id: RetentionPresetId::WatchedRequestCleanup,
            name: "Watched Request Cleanup".to_string(),
            description: "Remove requested movies and ended shows watched by their requester 30+ days ago unless watchlisted.".to_string(),
            rule: RetentionRuleSpec {
                trigger_mode: RetentionTriggerMode::Scheduled,
                trigger_free_gb: None,
                target_free_gb: None,
                grace_days: DEFAULT_RETENTION_GRACE_DAYS,
                scope: RetentionScope::default(),
                conditions: RetentionConditions {
                    watched_by_requester: Some(WatchedByRequesterMode::AllRequesters),
                    min_days_since_last_watch: Some(30),
                    was_requested: Some(true),
                    exclude_on_watchlist: true,
                    ..Default::default()
                },
                action_kind: RetentionActionKind::PruneTarget,
                keep_unmonitored_target: false,
                action_config: RetentionActionConfig::default(),
                add_import_exclusion: true,
                respect_active_seeding: true,
            },
        },
        RetentionPresetSpec {
            id: RetentionPresetId::Tiered4kDowngrade,
            name: "4K → 1080p Tiered Storage Downgrade".to_string(),
            description: "Retire 4K targets 30 days after playback while keeping or acquiring a 1080p sibling copy.".to_string(),
            rule: RetentionRuleSpec {
                trigger_mode: RetentionTriggerMode::Scheduled,
                trigger_free_gb: None,
                target_free_gb: None,
                grace_days: DEFAULT_RETENTION_GRACE_DAYS,
                scope: RetentionScope::default(),
                conditions: RetentionConditions {
                    min_days_since_last_watch: Some(30),
                    exclude_on_watchlist: true,
                    ..Default::default()
                },
                action_kind: RetentionActionKind::DowngradeToSibling,
                keep_unmonitored_target: false,
                action_config: RetentionActionConfig::default(),
                add_import_exclusion: false,
                respect_active_seeding: true,
            },
        },
        RetentionPresetSpec {
            id: RetentionPresetId::StaleUnwatchedBacklog,
            name: "Stale Unwatched Backlog".to_string(),
            description: "Stage unwatched items imported 180+ days ago with zero plays across all users and no watchlist saves.".to_string(),
            rule: RetentionRuleSpec {
                trigger_mode: RetentionTriggerMode::Scheduled,
                trigger_free_gb: None,
                target_free_gb: None,
                grace_days: DEFAULT_RETENTION_GRACE_DAYS,
                scope: RetentionScope::default(),
                conditions: RetentionConditions {
                    min_imported_days: Some(180),
                    unwatched_only: true,
                    exclude_on_watchlist: true,
                    series_ended_only: true,
                    ..Default::default()
                },
                action_kind: RetentionActionKind::PruneTarget,
                keep_unmonitored_target: false,
                action_config: RetentionActionConfig::default(),
                add_import_exclusion: true,
                respect_active_seeding: true,
            },
        },
        RetentionPresetSpec {
            id: RetentionPresetId::RollingSeriesWindow,
            name: "Rolling Ongoing / Daily Series Window".to_string(),
            description: "Keep only the newest 15 episodes of ongoing talk, news, daily, or reality shows.".to_string(),
            rule: RetentionRuleSpec {
                trigger_mode: RetentionTriggerMode::Scheduled,
                trigger_free_gb: None,
                target_free_gb: None,
                grace_days: 7,
                scope: RetentionScope {
                    media_types: vec!["series".to_string()],
                    ..Default::default()
                },
                conditions: RetentionConditions {
                    min_days_since_last_watch: Some(14),
                    exclude_on_watchlist: true,
                    ..Default::default()
                },
                action_kind: RetentionActionKind::RollingSeriesWindow,
                keep_unmonitored_target: true,
                action_config: RetentionActionConfig {
                    keep_newest_episodes: Some(15),
                    ..Default::default()
                },
                add_import_exclusion: false,
                respect_active_seeding: true,
            },
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionSafetyLimits {
    pub max_candidates_per_run: usize,
    pub max_library_percent_per_run: u32,
    pub max_watch_sync_staleness_hours: i64,
    pub in_progress_guard_days: i64,
}

impl Default for RetentionSafetyLimits {
    fn default() -> Self {
        Self {
            max_candidates_per_run: DEFAULT_MAX_CANDIDATES_PER_RUN,
            max_library_percent_per_run: DEFAULT_MAX_LIBRARY_PERCENT_PER_RUN,
            max_watch_sync_staleness_hours: DEFAULT_MAX_WATCH_SYNC_STALENESS_HOURS,
            in_progress_guard_days: DEFAULT_IN_PROGRESS_GUARD_DAYS,
        }
    }
}

/// Pure snapshot of one candidate `version_target` fed into [`evaluate_rule_candidates`].
#[derive(Debug, Clone)]
pub struct RetentionTargetSnapshot {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub media_type: String,
    pub quality_profile_id: Option<QualityProfileId>,
    pub tag_ids: Vec<TagId>,
    pub title: String,
    pub size_bytes: u64,
    pub reclaimable_bytes: u64,
    pub is_hardlinked_seeding: bool,
    pub is_actively_streaming: bool,
    pub has_recent_in_progress: bool,
    pub total_plays: i32,
    pub last_watched_at_epoch: Option<i64>,
    pub watched_by_user_ids: Vec<UserId>,
    pub requester_user_ids: Vec<UserId>,
    pub on_any_watchlist: bool,
    pub imported_at_epoch: Option<i64>,
    pub released_at_epoch: Option<i64>,
    pub imdb_rating: Option<f64>,
    pub series_ended: bool,
    pub watched_some_incomplete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RetentionMatchedCandidate {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub title: String,
    pub reclaimable_bytes: u64,
    pub hardlinked_seeding: bool,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionEvalResult {
    pub candidates: Vec<RetentionMatchedCandidate>,
    pub skipped_active_stream: usize,
    pub skipped_in_progress: usize,
    pub skipped_seeding_protected: usize,
    pub skipped_hardlink_zero_reclaim: usize,
    pub total_reclaimable_bytes: u64,
    pub halted_reason: Option<String>,
}

fn scope_matches(scope: &RetentionScope, t: &RetentionTargetSnapshot) -> bool {
    if !scope.library_ids.is_empty() && !scope.library_ids.contains(&t.library_id) {
        return false;
    }
    if !scope.media_types.is_empty()
        && !scope
            .media_types
            .iter()
            .any(|mt| mt.eq_ignore_ascii_case(&t.media_type))
    {
        return false;
    }
    if !scope.quality_profile_ids.is_empty()
        && !t
            .quality_profile_id
            .is_some_and(|pid| scope.quality_profile_ids.contains(&pid))
    {
        return false;
    }
    if !scope.include_tag_ids.is_empty()
        && !scope.include_tag_ids.iter().any(|id| t.tag_ids.contains(id))
    {
        return false;
    }
    if scope.exclude_tag_ids.iter().any(|id| t.tag_ids.contains(id)) {
        return false;
    }
    true
}

fn conditions_match(
    cond: &RetentionConditions,
    t: &RetentionTargetSnapshot,
    now_epoch: i64,
) -> Option<Vec<String>> {
    let mut reasons = Vec::new();
    if cond.exclude_on_watchlist && t.on_any_watchlist {
        return None;
    }
    if cond.series_ended_only && t.media_type != "movie" && !t.series_ended {
        return None;
    }
    if let Some(was_req) = cond.was_requested {
        let is_req = !t.requester_user_ids.is_empty();
        if is_req != was_req {
            return None;
        }
        reasons.push(if was_req {
            "was_requested".to_string()
        } else {
            "unrequested".to_string()
        });
    }
    if let Some(min_days) = cond.min_imported_days {
        let imported = t.imported_at_epoch?;
        if now_epoch.saturating_sub(imported) < min_days.saturating_mul(SECONDS_PER_DAY) {
            return None;
        }
        reasons.push(format!("imported >= {min_days}d ago"));
    }
    if let Some(min_days) = cond.min_released_days {
        let released = t.released_at_epoch?;
        if now_epoch.saturating_sub(released) < min_days.saturating_mul(SECONDS_PER_DAY) {
            return None;
        }
        reasons.push(format!("released >= {min_days}d ago"));
    }
    if cond.unwatched_only {
        if t.total_plays > 0 || t.last_watched_at_epoch.is_some() {
            return None;
        }
        reasons.push("unwatched (0 plays)".to_string());
    }
    if let Some(min_days) = cond.min_days_since_last_watch {
        let last = t.last_watched_at_epoch?;
        if now_epoch.saturating_sub(last) < min_days.saturating_mul(SECONDS_PER_DAY) {
            return None;
        }
        reasons.push(format!("last watched >= {min_days}d ago"));
    }
    if let Some(mode) = cond.watched_by_requester {
        match mode {
            WatchedByRequesterMode::UnrequestedOnly => {
                if !t.requester_user_ids.is_empty() {
                    return None;
                }
                reasons.push("unrequested only".to_string());
            }
            WatchedByRequesterMode::AnyRequester => {
                if t.requester_user_ids.is_empty()
                    || !t
                        .requester_user_ids
                        .iter()
                        .any(|u| t.watched_by_user_ids.contains(u))
                {
                    return None;
                }
                reasons.push("watched by requester".to_string());
            }
            WatchedByRequesterMode::AllRequesters => {
                if t.requester_user_ids.is_empty()
                    || !t
                        .requester_user_ids
                        .iter()
                        .all(|u| t.watched_by_user_ids.contains(u))
                {
                    return None;
                }
                reasons.push("watched by all requesters".to_string());
            }
        }
    }
    if let Some(abandoned_days) = cond.series_abandoned_days {
        let last = t.last_watched_at_epoch?;
        if t.media_type == "movie"
            || !t.watched_some_incomplete
            || now_epoch.saturating_sub(last) < abandoned_days.saturating_mul(SECONDS_PER_DAY)
        {
            return None;
        }
        reasons.push(format!("series abandoned >= {abandoned_days}d"));
    }
    if let Some(max_rating) = cond.imdb_rating_below {
        let rating = t.imdb_rating?;
        if rating >= max_rating {
            return None;
        }
        reasons.push(format!("IMDb {rating:.1} < {max_rating:.1}"));
    }
    if let Some(min_gb) = cond.size_gb_above {
        let bytes_threshold = (min_gb.max(0.0) * 1_073_741_824.0) as u64;
        if t.size_bytes < bytes_threshold {
            return None;
        }
        reasons.push(format!("size >= {min_gb:.1} GB"));
    }
    Some(reasons)
}

/// Evaluates `rule` against `snapshots` enforcing active-stream, in-progress, seeding/hardlink,
/// disk-watermark ranking, and blast-radius circuit-breaker safety gates.
pub fn evaluate_rule_candidates(
    rule: &RetentionRuleSpec,
    snapshots: &[RetentionTargetSnapshot],
    total_library_targets: usize,
    current_free_bytes: Option<u64>,
    now_epoch: i64,
    limits: RetentionSafetyLimits,
) -> RetentionEvalResult {
    let mut result = RetentionEvalResult {
        candidates: Vec::new(),
        skipped_active_stream: 0,
        skipped_in_progress: 0,
        skipped_seeding_protected: 0,
        skipped_hardlink_zero_reclaim: 0,
        total_reclaimable_bytes: 0,
        halted_reason: None,
    };

    let mut watermark_needed_bytes: Option<u64> = None;
    if rule.trigger_mode == RetentionTriggerMode::DiskWatermark {
        let (Some(trig_gb), Some(target_gb), Some(free_b)) = (
            rule.trigger_free_gb,
            rule.target_free_gb,
            current_free_bytes,
        ) else {
            result.halted_reason = Some(
                "Disk-watermark rule requires live free-space reading (failing closed)".to_string(),
            );
            return result;
        };
        let trig_b = (trig_gb.max(0) as u64).saturating_mul(1_073_741_824);
        let target_b = (target_gb.max(0) as u64).saturating_mul(1_073_741_824);
        if free_b >= trig_b {
            return result;
        }
        watermark_needed_bytes = Some(target_b.saturating_sub(free_b));
    }

    let mut matched: Vec<(&RetentionTargetSnapshot, Vec<String>)> = Vec::new();
    for snap in snapshots {
        if !scope_matches(&rule.scope, snap) {
            continue;
        }
        if snap.is_actively_streaming {
            result.skipped_active_stream += 1;
            continue;
        }
        if snap.has_recent_in_progress {
            result.skipped_in_progress += 1;
            continue;
        }
        if rule.respect_active_seeding && snap.is_hardlinked_seeding {
            result.skipped_seeding_protected += 1;
            continue;
        }
        if rule.trigger_mode == RetentionTriggerMode::DiskWatermark && snap.reclaimable_bytes == 0 {
            result.skipped_hardlink_zero_reclaim += 1;
            continue;
        }
        if let Some(reasons) = conditions_match(&rule.conditions, snap, now_epoch) {
            matched.push((snap, reasons));
        }
    }

    // Oldest-watched first, then largest reclaimable_bytes DESC.
    matched.sort_by(|(a, _), (b, _)| {
        let a_ts = a.last_watched_at_epoch.unwrap_or(i64::MIN);
        let b_ts = b.last_watched_at_epoch.unwrap_or(i64::MIN);
        a_ts.cmp(&b_ts)
            .then_with(|| b.reclaimable_bytes.cmp(&a.reclaimable_bytes))
            .then_with(|| Ordering::Equal)
    });

    if let Some(needed) = watermark_needed_bytes {
        let mut acc = 0u64;
        matched.retain(|(snap, _)| {
            if acc >= needed {
                return false;
            }
            acc = acc.saturating_add(snap.reclaimable_bytes);
            true
        });
    }

    let candidate_count = matched.len();
    let max_by_percent = if total_library_targets >= 10 {
        ((total_library_targets as u64) * (limits.max_library_percent_per_run as u64) / 100)
            .max(1) as usize
    } else {
        usize::MAX
    };
    if candidate_count > limits.max_candidates_per_run {
        result.halted_reason = Some(format!(
            "Blast-radius circuit breaker tripped: {candidate_count} candidates exceed max_candidates_per_run ({})",
            limits.max_candidates_per_run
        ));
        return result;
    }
    if candidate_count > max_by_percent {
        result.halted_reason = Some(format!(
            "Blast-radius circuit breaker tripped: {candidate_count}/{total_library_targets} targets exceed {}% library cap",
            limits.max_library_percent_per_run
        ));
        return result;
    }

    for (snap, reasons) in matched {
        result.total_reclaimable_bytes = result
            .total_reclaimable_bytes
            .saturating_add(snap.reclaimable_bytes);
        result.candidates.push(RetentionMatchedCandidate {
            version_target_id: snap.version_target_id,
            media_item_id: snap.media_item_id,
            title: snap.title.clone(),
            reclaimable_bytes: snap.reclaimable_bytes,
            hardlinked_seeding: snap.is_hardlinked_seeding,
            reasons,
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_767_225_600; // 2026-01-01T00:00:00Z

    fn base_snap(id: i64, now_epoch: i64) -> RetentionTargetSnapshot {
        RetentionTargetSnapshot {
            version_target_id: VersionTargetId::new(id),
            media_item_id: MediaItemId::new(id),
            library_id: LibraryId::new(1),
            media_type: "movie".to_string(),
            quality_profile_id: Some(QualityProfileId::new(1)),
            tag_ids: vec![],
            title: format!("Movie {id}"),
            size_bytes: 10 * 1_073_741_824,
            reclaimable_bytes: 10 * 1_073_741_824,
            is_hardlinked_seeding: false,
            is_actively_streaming: false,
            has_recent_in_progress: false,
            total_plays: 1,
            last_watched_at_epoch: Some(now_epoch - 60 * SECONDS_PER_DAY),
            watched_by_user_ids: vec![],
            requester_user_ids: vec![],
            on_any_watchlist: false,
            imported_at_epoch: Some(now_epoch - 200 * SECONDS_PER_DAY),
            released_at_epoch: Some(now_epoch - 300 * SECONDS_PER_DAY),
            imdb_rating: Some(6.5),
            series_ended: true,
            watched_some_incomplete: false,
        }
    }

    #[test]
    fn presets_expose_all_four_locked_designs() {
        let presets = retention_presets();
        assert_eq!(presets.len(), 4);
        assert!(presets[0].rule.conditions.uses_watch_predicates());
    }

    #[test]
    fn safety_guards_skip_streaming_in_progress_seeding_and_zero_reclaim_hardlinks() {
        let mut s_stream = base_snap(1, NOW);
        s_stream.is_actively_streaming = true;
        let mut s_prog = base_snap(2, NOW);
        s_prog.has_recent_in_progress = true;
        let mut s_seed = base_snap(3, NOW);
        s_seed.is_hardlinked_seeding = true;
        let mut s_hl_zero = base_snap(4, NOW);
        s_hl_zero.reclaimable_bytes = 0;
        let s_ok = base_snap(5, NOW);

        let rule = RetentionRuleSpec {
            trigger_mode: RetentionTriggerMode::DiskWatermark,
            trigger_free_gb: Some(200),
            target_free_gb: Some(500),
            grace_days: 14,
            scope: RetentionScope::default(),
            conditions: RetentionConditions::default(),
            action_kind: RetentionActionKind::PruneTarget,
            keep_unmonitored_target: false,
            action_config: RetentionActionConfig::default(),
            add_import_exclusion: true,
            respect_active_seeding: true,
        };
        let res = evaluate_rule_candidates(
            &rule,
            &[s_stream, s_prog, s_seed, s_hl_zero, s_ok],
            100,
            Some(100 * 1_073_741_824),
            NOW,
            RetentionSafetyLimits::default(),
        );
        assert_eq!(res.skipped_active_stream, 1);
        assert_eq!(res.skipped_in_progress, 1);
        assert_eq!(res.skipped_seeding_protected, 1);
        assert_eq!(res.skipped_hardlink_zero_reclaim, 1);
        assert_eq!(res.candidates.len(), 1);
        assert_eq!(res.candidates[0].version_target_id, VersionTargetId::new(5));
    }

    #[test]
    fn blast_radius_circuit_breaker_halts_rule_when_percent_exceeded() {
        let snaps: Vec<_> = (1..=5).map(|i| base_snap(i, NOW)).collect();
        let rule = retention_presets()[1].rule.clone();
        let res = evaluate_rule_candidates(
            &rule,
            &snaps,
            20, // 10% cap = 2 targets
            None,
            NOW,
            RetentionSafetyLimits::default(),
        );
        assert!(res.halted_reason.is_some());
        assert!(res.candidates.is_empty());
    }

    #[test]
    fn disk_watermark_fails_closed_when_free_bytes_unavailable() {
        let rule = RetentionRuleSpec {
            trigger_mode: RetentionTriggerMode::DiskWatermark,
            trigger_free_gb: Some(200),
            target_free_gb: Some(500),
            grace_days: 14,
            scope: RetentionScope::default(),
            conditions: RetentionConditions::default(),
            action_kind: RetentionActionKind::PruneTarget,
            keep_unmonitored_target: false,
            action_config: RetentionActionConfig::default(),
            add_import_exclusion: true,
            respect_active_seeding: true,
        };
        let res = evaluate_rule_candidates(
            &rule,
            &[base_snap(1, NOW)],
            100,
            None,
            NOW,
            RetentionSafetyLimits::default(),
        );
        assert!(res.halted_reason.is_some());
        assert!(res.candidates.is_empty());
    }
}

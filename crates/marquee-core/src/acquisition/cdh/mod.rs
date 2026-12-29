//! Completed Download Handling (CDH), live queue management, and acquisition background job wiring.
//!
//! Owns CDH shared helpers (`external_ids_match`, `apply_mapped_path`, seeding-completion checks,
//! `resolve_relocate_target_for_tracked`), `QueueEntryView`, `CdhCycleSummary`, job constants, and
//! submodule wiring (`cycle`, `discovery`, `finalize`, `hygiene`, `import_exec`, `jobs`,
//! `manual_import`, `path_scan`, `payload_safety`, `polling`, `queue`, `transitions`). Does *not* own poll-cycle
//! control flow (`cycle`), manual import (`manual_import`), or queue mutations (`queue`).
//! Invariant: delegates client-specific external-ID matching to `marquee-integrations::downloads`.

mod cycle;
#[cfg(test)]
mod cycle_tests;
pub(in crate::acquisition) mod discovery;
pub(in crate::acquisition) mod finalize;
mod hygiene;
mod import_exec;
mod jobs;
mod manual_import;
mod path_scan;
mod payload_safety;
mod polling;
mod queue;
#[cfg(test)]
mod tests;
mod transitions;

use std::collections::HashMap;
use std::path::Path;

use marquee_db::entities::{indexers, tracked_download_episodes, tracked_downloads};
use marquee_domain::{DownloadClientType, DownloadProtocol, EpisodeId, VersionTargetId};
use marquee_integrations::downloads::{
    QueueItem, RemotePathMappingRule, apply_remote_path_mappings, client_external_ids_match,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::Serialize;
use walkdir::WalkDir;

use crate::error::CoreError;
use crate::media_fs::OUTBOX_TOPIC_CROSS_SEED_WEBHOOK;
use crate::outbox::OutboxEventInput;
use crate::settings::AutomationSettings;

use super::SQL_IN_CHUNK_SIZE;
use super::grab::TrackedDownloadView;

pub(super) use self::transitions::resolve_search_scope_for_episodes;
pub use self::jobs::{
    CdhJobHandler, MissingUpgradeSweepJobHandler, ProcessDelayedGrabsJobHandler,
    ProwlarrSyncJobHandler, RssSyncJobHandler, TargetSearchJobHandler,
};
pub use self::path_scan::DownloadedPathScanRequest;

pub const JOB_RSS_SYNC: &str = "rss_sync";
pub const JOB_MISSING_UPGRADE_SWEEP: &str = "missing_upgrade_sweep";
pub const JOB_TARGET_SEARCH: &str = "target_search";
pub const JOB_COMPLETED_DOWNLOAD_HANDLING: &str = "completed_download_handling";
pub const JOB_PROCESS_DELAYED_GRABS: &str = "process_delayed_grabs";
pub const JOB_PROWLARR_SYNC: &str = "prowlarr_sync";

#[derive(Debug, Clone, Serialize)]
pub struct QueueEntryView {
    pub item: QueueItem,
    pub tracked_download: Option<TrackedDownloadView>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct CdhFallbackSearchSpec {
    pub version_target_id: VersionTargetId,
    pub season: Option<i32>,
    pub episode: Option<i32>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CdhCycleSummary {
    pub clients_polled: usize,
    pub tracked_checked: usize,
    pub imported: usize,
    pub seeding_completed: usize,
    pub failed: usize,
    pub needs_manual: usize,
    pub removed: usize,
    pub errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_searches: Vec<CdhFallbackSearchSpec>,
}

pub(in crate::acquisition) fn external_ids_match(
    client_type: Option<DownloadClientType>,
    client_ext_id: &str,
    tracked_ext_id: &str,
) -> bool {
    // Unknown/unparsed client types fall back to strict API-client matching (exact + BT v2 hex).
    let effective_type = client_type.unwrap_or(DownloadClientType::Qbittorrent);
    client_external_ids_match(effective_type, client_ext_id, tracked_ext_id)
}

pub(in crate::acquisition) fn apply_mapped_path(
    base_url: &str,
    client_id: &str,
    item: &mut QueueItem,
    mappings: &[RemotePathMappingRule],
) {
    if item.mapped_output_path.is_none()
        && let Some(ref remote) = item.remote_output_path
    {
        item.mapped_output_path = Some(apply_remote_path_mappings(
            base_url, client_id, remote, mappings,
        ));
    }
}

pub(super) async fn load_tracked_episodes_map(
    conn: &sea_orm::DatabaseConnection,
    rows: &[tracked_downloads::Model],
) -> Result<HashMap<i64, Vec<EpisodeId>>, CoreError> {
    if rows.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let mut map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
    for chunk in ids.chunks(SQL_IN_CHUNK_SIZE) {
        let joins = tracked_download_episodes::Entity::find()
            .filter(tracked_download_episodes::Column::TrackedDownloadId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for j in joins {
            map.entry(j.tracked_download_id)
                .or_default()
                .push(EpisodeId::new(j.episode_id));
        }
    }
    for v in map.values_mut() {
        v.sort_by_key(|e| e.as_i64());
    }
    Ok(map)
}

/// Builds a Cross-Seed outbox webhook event for an imported torrent download when
/// `cross_seed_webhook_url` is configured and a non-empty `external_id` is available.
pub(super) fn build_cross_seed_outbox_event(
    tracked_id: i64,
    protocol: DownloadProtocol,
    external_id: Option<&str>,
    path: &Path,
    auto_cfg: &AutomationSettings,
) -> Option<OutboxEventInput> {
    if protocol != DownloadProtocol::Torrent {
        return None;
    }
    let ext_id = external_id.map(str::trim).filter(|s| !s.is_empty())?;
    let has_webhook = auto_cfg
        .cross_seed_webhook_url
        .as_deref()
        .map(str::trim)
        .is_some_and(|u| !u.is_empty());
    if !has_webhook {
        return None;
    }
    Some(OutboxEventInput {
        topic: OUTBOX_TOPIC_CROSS_SEED_WEBHOOK.to_string(),
        dedup_key: Some(format!("cross_seed:{tracked_id}:{ext_id}")),
        payload: serde_json::json!({
            "info_hash": ext_id,
            "path": path.to_string_lossy().to_string(),
        }),
    })
}

pub(super) fn is_ready_to_import(
    protocol: DownloadProtocol,
    status: &str,
    progress_pct: f64,
) -> bool {
    status == "completed"
        || (protocol == DownloadProtocol::Torrent && status == "seeding" && progress_pct >= 100.0)
}

pub(super) fn is_seeding_finished(
    item: &QueueItem,
    release_title: &str,
    episode_ids: &[EpisodeId],
    cfg: &AutomationSettings,
    indexer: Option<&indexers::Model>,
) -> bool {
    let status = item.status.to_ascii_lowercase();
    let is_paused_or_completed_100 =
        status == "completed" || (status == "paused" && item.progress_pct >= 100.0);
    let is_seeding_100 = status == "seeding" && item.progress_pct >= 100.0;
    if !is_paused_or_completed_100 && !is_seeding_100 {
        return false;
    }

    // Filesystem-only clients (e.g. TorrentBlackhole) never report seed telemetry.
    if marquee_integrations::downloads::client_capabilities(item.client_type).uses_local_filesystem
    {
        return is_paused_or_completed_100;
    }

    let ratio_limit = indexer
        .and_then(|i| i.seed_ratio_limit)
        .or(cfg.default_seed_ratio_limit)
        .filter(|r| r.is_finite() && *r >= 0.0);

    let effective_title = if !release_title.trim().is_empty() {
        release_title
    } else {
        item.title.as_str()
    };
    let parsed = marquee_domain::parser::parse_release_name(effective_title);
    let is_season_pack = episode_ids.len() > 1 && parsed.is_batch;
    let time_limit_mins = if is_season_pack {
        indexer
            .and_then(|i| i.season_pack_seed_time_mins)
            .or_else(|| indexer.and_then(|i| i.seed_time_limit_mins))
            .or(cfg.default_seed_time_limit_mins)
    } else {
        indexer
            .and_then(|i| i.seed_time_limit_mins)
            .or(cfg.default_seed_time_limit_mins)
    }
    .filter(|m| *m >= 0);

    let has_explicit_limits = ratio_limit.is_some() || time_limit_mins.is_some();
    if !has_explicit_limits {
        return is_paused_or_completed_100;
    }

    if let Some(limit) = ratio_limit
        && item.seed_ratio.is_some_and(|r| r >= limit)
    {
        return true;
    }

    if let Some(mins) = time_limit_mins {
        let limit_secs = i64::from(mins).saturating_mul(60);
        if item.seed_time_secs.is_some_and(|s| s >= limit_secs) {
            return true;
        }
    }

    false
}

pub(super) fn path_is_within(remote_path: &str, base_dir: &str) -> bool {
    let norm_remote = remote_path.trim().replace('\\', "/");
    let norm_base = base_dir
        .trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if norm_base.is_empty() {
        return false;
    }
    let is_windows_drive = norm_base.len() >= 2
        && norm_base.as_bytes()[0].is_ascii_alphabetic()
        && norm_base.as_bytes()[1] == b':';
    if is_windows_drive {
        let rem_l = norm_remote.to_ascii_lowercase();
        let base_l = norm_base.to_ascii_lowercase();
        rem_l == base_l
            || rem_l
                .strip_prefix(&base_l)
                .is_some_and(|rest| rest.starts_with('/'))
    } else {
        norm_remote == norm_base
            || norm_remote
                .strip_prefix(&norm_base)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// Resolves a client's configured `seed_relocate_path`, optionally expanding a `{category}`
/// placeholder with the torrent's sanitized category name (e.g. `/data/seeding/{category}`
/// -> `/data/seeding/movies`). Without `{category}`, the trimmed path is returned unchanged.
pub(super) fn resolve_relocate_target(template: &str, category: Option<&str>) -> String {
    let trimmed = template.trim();
    if !trimmed.contains("{category}") {
        return trimmed.to_string();
    }
    let clean_cat: String = category
        .map(str::trim)
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let clean_cat = clean_cat.trim_matches('.');
    if clean_cat.is_empty() {
        trimmed
            .replace("/{category}", "")
            .replace("\\{category}", "")
            .replace("{category}", "")
            .trim()
            .to_string()
    } else {
        trimmed.replace("{category}", clean_cat)
    }
}

/// Resolves `seed_relocate_path` for a tracked download, preferring `td_category` when it is
/// present in `live_labels` (Transmission merges all labels into one array) or when
/// `live_category` is absent.
pub(super) fn resolve_relocate_target_for_tracked(
    template: &str,
    td_category: Option<&str>,
    live_category: Option<&str>,
    live_labels: &[String],
) -> String {
    let preferred = td_category
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|td_cat| {
            live_category.map(str::trim).is_none_or(str::is_empty)
                || live_labels
                    .iter()
                    .any(|lbl| lbl.trim().eq_ignore_ascii_case(td_cat))
        })
        .or_else(|| live_category.map(str::trim).filter(|s| !s.is_empty()));
    resolve_relocate_target(template, preferred)
}

/// Strips any `{category}` placeholder from a `seed_relocate_path` template to obtain the
/// base parent directory for manual-import allowlists and storage-topology checks.
pub(crate) fn relocate_base_dir(template: &str) -> String {
    let trimmed = template.trim();
    if !trimmed.contains("{category}") {
        return trimmed.to_string();
    }
    trimmed
        .replace("/{category}", "")
        .replace("\\{category}", "")
        .replace("{category}", "")
        .trim()
        .to_string()
}

/// Computes the relocation timeout in minutes based on torrent size: 15-minute floor plus
/// 1 minute per GiB (~17 MB/s sustained floor on busy arrays), capped at 180 minutes.
pub(super) fn relocation_timeout_minutes(size_bytes: u64) -> i64 {
    const MIN_TIMEOUT_MINS: i64 = 15;
    const MAX_TIMEOUT_MINS: i64 = 180;
    const GIB: u64 = 1024 * 1024 * 1024;
    let gibs = i64::try_from(size_bytes / GIB).unwrap_or(MAX_TIMEOUT_MINS);
    MIN_TIMEOUT_MINS
        .saturating_add(gibs)
        .clamp(MIN_TIMEOUT_MINS, MAX_TIMEOUT_MINS)
}

/// Upper ceiling when a client actively reports `status == "moving"`, guarding against
/// an indefinitely wedged move while still allowing huge cross-pool transfers to finish.
pub(super) fn relocation_moving_ceiling_minutes(size_bytes: u64) -> i64 {
    relocation_timeout_minutes(size_bytes)
        .saturating_mul(3)
        .max(180)
}

fn is_unpack_marker_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("_unpack_")
        || lower.ends_with(".part")
        || lower.ends_with(".!qb")
        || lower.ends_with(".tmp")
        || lower.ends_with(".!ut")
}

pub(super) fn has_active_unpack_markers(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && is_unpack_marker_name(name)
    {
        return true;
    }
    let Ok(root_meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return false;
    }
    for entry in WalkDir::new(path)
        .follow_links(false)
        .max_depth(6)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !e.file_type().is_symlink())
        .filter_map(Result::ok)
    {
        if entry.depth() == 0 {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if is_unpack_marker_name(&name) {
            return true;
        }
    }
    false
}

pub(in crate::acquisition) fn normalize_match_title(input: &str) -> String {
    let trimmed = input.trim();
    let lower = trimmed.to_lowercase();
    let stripped = lower
        .strip_suffix(".nzb")
        .or_else(|| lower.strip_suffix(".torrent"))
        .unwrap_or(&lower);
    marquee_integrations::indexers::sanitize_indexer_search_query(stripped)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

pub(super) fn category_matches(
    expected: Option<&str>,
    actual: Option<&str>,
    labels: &[String],
) -> bool {
    fn norm(c: Option<&str>) -> Option<&str> {
        c.map(str::trim)
            .filter(|s| !s.is_empty() && *s != "*" && !s.eq_ignore_ascii_case("default"))
    }
    fn label_eq(expected_cat: &str, candidate: &str) -> bool {
        if expected_cat.eq_ignore_ascii_case(candidate) {
            return true;
        }
        match (
            marquee_integrations::downloads::deluge::sanitize_deluge_label(expected_cat),
            marquee_integrations::downloads::deluge::sanitize_deluge_label(candidate),
        ) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }
    let Some(expected_cat) = norm(expected) else {
        return true;
    };
    let actual_norm = norm(actual);
    let label_norms: Vec<&str> = labels
        .iter()
        .filter_map(|l| norm(Some(l.as_str())))
        .collect();
    if actual_norm.is_none() && label_norms.is_empty() {
        return true;
    }
    if let Some(actual_cat) = actual_norm
        && label_eq(expected_cat, actual_cat)
    {
        return true;
    }
    label_norms.iter().any(|l| label_eq(expected_cat, l))
}

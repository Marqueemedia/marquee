mod cycle;
mod discovery;
mod jobs;
mod manual_import;
mod queue;

use std::collections::HashMap;
use std::path::Path;

use marquee_db::entities::{indexers, tracked_download_episodes, tracked_downloads};
use marquee_domain::{DownloadProtocol, EpisodeId};
use marquee_integrations::downloads::{QueueItem, RemotePathMappingRule, apply_remote_path_mappings};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::Serialize;
use walkdir::WalkDir;

use crate::error::CoreError;
use crate::settings::AutomationSettings;

use super::grab::TrackedDownloadView;

pub use self::jobs::{
    CdhJobHandler, MissingUpgradeSweepJobHandler, ProcessDelayedGrabsJobHandler,
    ProwlarrSyncJobHandler, RssSyncJobHandler, TargetSearchJobHandler,
};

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
}

pub(super) fn apply_mapped_path(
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
    let joins = tracked_download_episodes::Entity::find()
        .filter(tracked_download_episodes::Column::TrackedDownloadId.is_in(ids))
        .all(conn)
        .await?;
    let mut map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
    for j in joins {
        map.entry(j.tracked_download_id)
            .or_default()
            .push(EpisodeId::new(j.episode_id));
    }
    for v in map.values_mut() {
        v.sort_by_key(|e| e.as_i64());
    }
    Ok(map)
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
    episode_ids: &[EpisodeId],
    cfg: &AutomationSettings,
    indexer: Option<&indexers::Model>,
) -> bool {
    let status = item.status.to_ascii_lowercase();
    if status == "completed" || (status == "paused" && item.progress_pct >= 100.0) {
        return true;
    }
    if status != "seeding" || item.progress_pct < 100.0 {
        return false;
    }

    let ratio_limit = indexer
        .and_then(|i| i.seed_ratio_limit)
        .or(cfg.default_seed_ratio_limit);
    if let Some(limit) = ratio_limit.filter(|r| r.is_finite() && *r >= 0.0)
        && item.seed_ratio.is_some_and(|r| r >= limit)
    {
        return true;
    }

    let is_season_pack = episode_ids.len() > 1;
    let time_limit_mins = if is_season_pack {
        indexer
            .and_then(|i| i.season_pack_seed_time_mins)
            .or_else(|| indexer.and_then(|i| i.seed_time_limit_mins))
            .or(cfg.default_seed_time_limit_mins)
    } else {
        indexer
            .and_then(|i| i.seed_time_limit_mins)
            .or(cfg.default_seed_time_limit_mins)
    };
    if let Some(mins) = time_limit_mins.filter(|m| *m >= 0) {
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
    norm_remote == norm_base
        || norm_remote
            .strip_prefix(&norm_base)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_unpack_marker_name(name: &str) -> bool {
    name.starts_with("_UNPACK_")
        || name.ends_with(".part")
        || name.ends_with(".!qB")
        || name.ends_with(".!qb")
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

pub(super) fn normalize_match_title(input: &str) -> String {
    let trimmed = input.trim();
    let lower = trimmed.to_ascii_lowercase();
    let stripped = lower
        .strip_suffix(".nzb")
        .or_else(|| lower.strip_suffix(".torrent"))
        .unwrap_or(&lower);
    stripped.chars().filter(|c| c.is_alphanumeric()).collect()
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
    let Some(expected_cat) = norm(expected) else {
        return true;
    };
    if !labels.is_empty() {
        return labels
            .iter()
            .filter_map(|l| norm(Some(l.as_str())))
            .any(|l| expected_cat.eq_ignore_ascii_case(l));
    }
    match norm(actual) {
        Some(actual_cat) => expected_cat.eq_ignore_ascii_case(actual_cat),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_matches_checks_all_transmission_labels() {
        let labels = vec![
            "4k".to_string(),
            "marquee-movies".to_string(),
            "private".to_string(),
        ];
        assert!(category_matches(
            Some("marquee-movies"),
            Some("4k"),
            &labels
        ));
        assert!(category_matches(
            Some("MARQUEE-MOVIES"),
            Some("4k"),
            &labels
        ));
        assert!(!category_matches(Some("marquee-tv"), Some("4k"), &labels));
        assert!(category_matches(
            Some("marquee-tv"),
            Some("marquee-tv"),
            &[]
        ));
        assert!(!category_matches(
            Some("marquee-tv"),
            Some("marquee-movies"),
            &[]
        ));
    }

    #[test]
    fn path_is_within_enforces_directory_boundary() {
        assert!(path_is_within(
            "/array/downloads/Movie",
            "/array/downloads"
        ));
        assert!(path_is_within("/array/downloads", "/array/downloads/"));
        assert!(!path_is_within(
            "/array/downloads2/Movie",
            "/array/downloads"
        ));
    }
}

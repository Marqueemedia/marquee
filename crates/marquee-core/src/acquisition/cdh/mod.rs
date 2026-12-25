//! Completed Download Handling (CDH), live queue management, and acquisition background job wiring.
//!
//! Owns CDH shared helpers (`external_ids_match`, `apply_mapped_path`, seeding-completion checks,
//! `resolve_relocate_target_for_tracked`), `QueueEntryView`, `CdhCycleSummary`, job constants, and
//! submodule wiring (`cycle`, `discovery`, `finalize`, `hygiene`, `import_exec`, `jobs`,
//! `manual_import`, `path_scan`, `polling`, `queue`, `transitions`). Does *not* own poll-cycle
//! control flow (`cycle`), manual import (`manual_import`), or queue mutations (`queue`).
//! Invariant: delegates client-specific external-ID matching to `marquee-integrations::downloads`.

mod cycle;
#[cfg(test)]
mod cycle_tests;
mod discovery;
mod finalize;
mod hygiene;
mod import_exec;
mod jobs;
mod manual_import;
mod path_scan;
mod polling;
mod queue;
mod transitions;

use std::collections::HashMap;
use std::path::Path;

use marquee_db::entities::{indexers, tracked_download_episodes, tracked_downloads};
use marquee_domain::{DownloadClientType, DownloadProtocol, EpisodeId};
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

use super::grab::TrackedDownloadView;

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

pub(super) fn external_ids_match(
    client_type: Option<DownloadClientType>,
    client_ext_id: &str,
    tracked_ext_id: &str,
) -> bool {
    // Unknown/unparsed client types fall back to strict API-client matching (exact + BT v2 hex).
    let effective_type = client_type.unwrap_or(DownloadClientType::Qbittorrent);
    client_external_ids_match(effective_type, client_ext_id, tracked_ext_id)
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
    let mut map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
    for chunk in ids.chunks(500) {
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

pub(super) fn normalize_match_title(input: &str) -> String {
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
    fn category_matches_checks_actual_category_even_when_labels_non_empty_and_normalizes_deluge() {
        // qBittorrent: category matches while labels (tags) hold unrelated values.
        let qbit_tags = vec!["4k-seed".to_string(), "private".to_string()];
        assert!(category_matches(
            Some("movies"),
            Some("movies"),
            &qbit_tags
        ));
        assert!(!category_matches(Some("tv"), Some("movies"), &qbit_tags));

        // Deluge sanitized label comparison (spaces/punctuation stripped, lowercased).
        assert!(category_matches(
            Some("Marquee Movies!"),
            Some("marqueemovies"),
            &[]
        ));
        assert!(category_matches(
            Some("Marquee Movies!"),
            Some("other"),
            &["marqueemovies".to_string()]
        ));
        assert!(!category_matches(
            Some("Marquee TV"),
            Some("marqueemovies"),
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

    fn sample_torrent_item(
        status: &str,
        progress_pct: f64,
        seed_ratio: Option<f64>,
        seed_time_secs: Option<i64>,
    ) -> QueueItem {
        QueueItem {
            client_id: "1".to_string(),
            client_name: "qBit".to_string(),
            client_type: marquee_domain::DownloadClientType::Qbittorrent,
            protocol: DownloadProtocol::Torrent,
            external_id: "abc123".to_string(),
            title: "Movie.2025.2160p".to_string(),
            category: Some("movies".to_string()),
            labels: Vec::new(),
            status: status.to_string(),
            status_detail: None,
            size_bytes: 1_000_000,
            remaining_bytes: 0,
            progress_pct,
            download_speed_bps: 0,
            eta_seconds: None,
            seed_ratio,
            seed_time_secs,
            is_metadata_stalled: false,
            is_stalled: false,
            seeder_count: Some(5),
            remote_output_path: Some("/downloads/Movie.2025.2160p".to_string()),
            mapped_output_path: None,
            error_message: None,
        }
    }

    #[test]
    fn paused_or_completed_100pct_torrent_must_satisfy_configured_seed_limits() {
        let cfg = AutomationSettings {
            default_seed_ratio_limit: Some(1.0),
            default_seed_time_limit_mins: Some(1440),
            ..Default::default()
        };

        // Paused or stopped/completed at 100% with ratio 0.2 < 1.0 and time 10m < 1440m -> NOT finished!
        let paused_under = sample_torrent_item("paused", 100.0, Some(0.2), Some(600));
        assert!(!is_seeding_finished(&paused_under, &[], &cfg, None));
        let completed_under = sample_torrent_item("completed", 100.0, Some(0.2), Some(600));
        assert!(!is_seeding_finished(&completed_under, &[], &cfg, None));

        // Meeting ratio threshold -> finished.
        let paused_ratio_met = sample_torrent_item("paused", 100.0, Some(1.0), Some(600));
        assert!(is_seeding_finished(&paused_ratio_met, &[], &cfg, None));

        // Meeting seed time threshold -> finished.
        let completed_time_met =
            sample_torrent_item("completed", 100.0, Some(0.2), Some(1440 * 60));
        assert!(is_seeding_finished(&completed_time_met, &[], &cfg, None));

        // No explicit limits configured -> paused/completed 100% is finished, seeding is not.
        let no_limits = AutomationSettings::default();
        assert!(is_seeding_finished(&paused_under, &[], &no_limits, None));
        assert!(is_seeding_finished(&completed_under, &[], &no_limits, None));
        let seeding_no_limits = sample_torrent_item("seeding", 100.0, Some(0.2), Some(600));
        assert!(!is_seeding_finished(
            &seeding_no_limits,
            &[],
            &no_limits,
            None
        ));
    }

    #[test]
    fn paused_season_pack_respects_indexer_season_pack_seed_time_limit() {
        let cfg = AutomationSettings::default();
        let now = chrono::Utc::now().fixed_offset();
        let indexer = indexers::Model {
            id: 1,
            name: "PrivateTracker".to_string(),
            protocol: "torznab".to_string(),
            base_url: "https://tracker.example".to_string(),
            api_key_enc: None,
            categories_json: "[]".to_string(),
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 25,
            rate_limit_per_min: 30,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: "/api".to_string(),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            total_queries: 0,
            total_failures: 0,
            consecutive_failures: 0,
            avg_response_ms: 0,
            last_error: None,
            backoff_until: None,
            last_checked_at: None,
            seed_ratio_limit: Some(2.0),
            seed_time_limit_mins: Some(1440),
            season_pack_seed_time_mins: Some(2880),
            freeleech_mode: "none".to_string(),
            skip_stalled_strikes: false,
            last_rss_guid: None,
            last_rss_pub_date: None,
            created_at: now,
            updated_at: now,
        };
        let season_eps = vec![EpisodeId::new(1), EpisodeId::new(2)];
        // 1500m satisfies single-ep limit (1440m) but NOT season pack limit (2880m).
        let under_pack = sample_torrent_item("completed", 100.0, Some(0.5), Some(1500 * 60));
        assert!(!is_seeding_finished(
            &under_pack,
            &season_eps,
            &cfg,
            Some(&indexer)
        ));
        // 2880m satisfies season pack limit.
        let met_pack = sample_torrent_item("completed", 100.0, Some(0.5), Some(2880 * 60));
        assert!(is_seeding_finished(
            &met_pack,
            &season_eps,
            &cfg,
            Some(&indexer)
        ));
    }

    #[tokio::test]
    async fn load_tracked_episodes_map_chunks_over_500_ids() {
        use chrono::Utc;
        use marquee_db::entities::{
            episodes, media_items, seasons, tracked_download_episodes, tracked_downloads,
        };
        use sea_orm::{ActiveModelTrait, Set};

        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("chunk_test.db").display()
        );
        let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
        let now = Utc::now().fixed_offset();

        let (rows, ep_id) = db
            .write_tx(|tx| {
                Box::pin(async move {
                    let media = media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("Chunk Show".to_string()),
                        sort_title: Set("chunk show".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let season = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ep = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(season.id),
                        season_number: Set(1),
                        episode_number: Set(1),
                        title: Set(Some("Pilot".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let mut tds = Vec::with_capacity(550);
                    for i in 0..550 {
                        let td = tracked_downloads::ActiveModel {
                            media_item_id: Set(Some(media.id)),
                            protocol: Set("torrent".to_string()),
                            release_title: Set(format!("Chunk.Show.S01E01.{i}")),
                            state: Set("queued".to_string()),
                            grabbed_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        if i == 0 || i == 549 {
                            tracked_download_episodes::ActiveModel {
                                tracked_download_id: Set(td.id),
                                episode_id: Set(ep.id),
                            }
                            .insert(tx)
                            .await?;
                        }
                        tds.push(td);
                    }
                    Ok::<_, CoreError>((tds, ep.id))
                })
            })
            .await
            .unwrap();

        let map = load_tracked_episodes_map(db.read().conn(), &rows)
            .await
            .unwrap();
        assert_eq!(map.get(&rows[0].id), Some(&vec![EpisodeId::new(ep_id)]));
        assert_eq!(map.get(&rows[549].id), Some(&vec![EpisodeId::new(ep_id)]));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn unpack_marker_detection_is_case_insensitive_and_covers_tmp_and_ut() {
        for marker in [
            "_UNPACK_Movie.2025",
            "_unpack_show",
            "movie.part",
            "MOVIE.PART",
            "video.mkv.!qB",
            "video.mkv.!qb",
            "extracting.tmp",
            "EXTRACTING.TMP",
            "utorrent.mkv.!ut",
            "utorrent.mkv.!UT",
        ] {
            assert!(
                is_unpack_marker_name(marker),
                "expected '{marker}' to be recognized as an active unpack marker"
            );
        }
        for clean in ["Movie.2025.mkv", "Show.S01E01.mp4", "part1.mkv", "tmp_folder"] {
            assert!(
                !is_unpack_marker_name(clean),
                "expected '{clean}' NOT to be recognized as an unpack marker"
            );
        }
    }

    #[test]
    fn normalize_match_title_aligns_ampersands_diacritics_and_extensions() {
        assert_eq!(
            normalize_match_title("Dungeons & Dragons: Honor Among Thieves.2023.nzb"),
            normalize_match_title("Dungeons.and.Dragons.Honor.Among.Thieves.2023")
        );
        assert_eq!(
            normalize_match_title("Amélie.2001.1080p.torrent"),
            normalize_match_title("Amelie.2001.1080p")
        );
    }

    #[test]
    fn resolve_relocate_target_supports_optional_category_placeholder_and_windows_paths() {
        assert_eq!(
            resolve_relocate_target("/data/torrents/seeding", Some("movies")),
            "/data/torrents/seeding"
        );
        assert_eq!(
            resolve_relocate_target("/data/torrents/seeding/{category}", Some("movies")),
            "/data/torrents/seeding/movies"
        );
        assert_eq!(
            resolve_relocate_target("/data/torrents/seeding/{category}", Some("../evil/cat")),
            "/data/torrents/seeding/evilcat"
        );
        assert_eq!(
            resolve_relocate_target("/data/torrents/seeding/{category}", None),
            "/data/torrents/seeding"
        );
        assert_eq!(
            relocate_base_dir("/data/torrents/seeding/{category}"),
            "/data/torrents/seeding"
        );
        assert!(path_is_within(
            r"D:\Seeding\Movies\Matrix.mkv",
            r"d:\seeding\movies"
        ));
    }

    #[test]
    fn relocation_timeout_scales_with_size_and_clamps_bounds() {
        let gib = 1024_u64 * 1024 * 1024;
        assert_eq!(relocation_timeout_minutes(0), 15);
        assert_eq!(relocation_timeout_minutes(500 * 1024 * 1024), 15);
        assert_eq!(relocation_timeout_minutes(60 * gib), 75);
        assert_eq!(relocation_timeout_minutes(250 * gib), 180);
        assert_eq!(relocation_moving_ceiling_minutes(0), 180);
        assert_eq!(relocation_moving_ceiling_minutes(100 * gib), 345);
    }

    #[test]
    fn torrent_blackhole_is_seeding_finished_even_with_explicit_seed_limits() {
        let cfg = AutomationSettings {
            default_seed_ratio_limit: Some(2.0),
            default_seed_time_limit_mins: Some(1440),
            ..Default::default()
        };
        let mut bh = sample_torrent_item("completed", 100.0, None, None);
        bh.client_type = DownloadClientType::TorrentBlackhole;
        assert!(is_seeding_finished(&bh, &[], &cfg, None));
    }

    #[test]
    fn resolve_relocate_target_for_tracked_prefers_matching_label_for_transmission() {
        let labels = vec!["4k".to_string(), "movies".to_string()];
        assert_eq!(
            resolve_relocate_target_for_tracked(
                "/data/seeding/{category}",
                Some("movies"),
                Some("4k"),
                &labels
            ),
            "/data/seeding/movies"
        );
        assert_eq!(resolve_relocate_target("/{category}", None), "");
    }
}

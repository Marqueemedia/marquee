//! Indexer search, RSS sync, and missing/upgrade sweep subsystem for `AcquisitionService`.
//!
//! Owns search DTOs (`EvaluatedReleaseView`, `TargetSearchResult`, `RssSyncSummary`, `SweepSummary`,
//! `SweepMode`, `SweepScope`, `AutoSearchOutcome`), tag/protocol helpers, and submodule wiring for
//! `target_search`, `query_and_rank`, `evaluate`, `matching`, `push`, `auto_sweep`, and `rss_sync`.
//! Does *not* own download submission (`acquisition::grab`).
//! Invariant: `EvaluatedReleaseView::download_url` is skipped during serialization; clients only see `download_url_redacted`.

mod auto_sweep;
mod evaluate;
mod matching;
mod push;
mod query_and_rank;
mod rss_sync;
mod target_search;

pub use self::auto_sweep::{SweepMode, SweepScope};
pub use self::push::{PushReleaseOutcome, PushReleaseRequest};

use chrono::{DateTime, Utc};
use marquee_domain::quality::MatchedFormat;
use marquee_domain::{DownloadProtocol, EpisodeId, IndexerId, TagId, VersionTargetId};
use serde::Serialize;

pub(crate) use self::matching::{
    CatalogMatchIndex, UpgradeTargetContext, is_candidate_upgrade_over_target,
    match_release_to_item_episodes,
};

/// Arr-style indexer tag routing: untagged indexers apply to all targets; tagged indexers
/// only apply to targets that share at least one tag.
pub(crate) fn indexer_matches_target_tags(indexer_tags: &[TagId], target_tags: &[TagId]) -> bool {
    if indexer_tags.is_empty() {
        return true;
    }
    indexer_tags.iter().any(|t| target_tags.contains(t))
}

/// Parses `AutomationSettings::protocol_preference` (`prefer_usenet`, `prefer_torrent`, `none`).
pub(crate) fn parse_protocol_preference(raw: &str) -> Option<DownloadProtocol> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "prefer_usenet" | "usenet" => Some(DownloadProtocol::Usenet),
        "prefer_torrent" | "torrent" => Some(DownloadProtocol::Torrent),
        _ => None,
    }
}

/// Maps an indexer protocol (`newznab`, `torznab`, `torrent_rss`) to its download client protocol.
pub(crate) fn indexer_download_protocol(indexer_protocol: &str) -> DownloadProtocol {
    if indexer_protocol.trim().eq_ignore_ascii_case("newznab") {
        DownloadProtocol::Usenet
    } else {
        DownloadProtocol::Torrent
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluatedReleaseView {
    pub indexer_id: IndexerId,
    pub indexer_name: String,
    pub guid: String,
    pub title: String,
    #[serde(skip_serializing)]
    pub download_url: String,
    pub download_url_redacted: String,
    pub info_url: Option<String>,
    pub protocol: DownloadProtocol,
    pub size_bytes: Option<u64>,
    pub seeders: Option<i32>,
    pub leechers: Option<i32>,
    pub peers: Option<i32>,
    pub grabs: Option<i32>,
    pub info_hash: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub age_hours: Option<f64>,
    pub is_freeleech: bool,
    pub flags: Vec<String>,
    pub quality: String,
    pub quality_rank: Option<usize>,
    pub matched_formats: Vec<MatchedFormat>,
    pub custom_format_score: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_size_delta_tenths: Option<u32>,
    pub accepted: bool,
    pub rejection_reasons: Vec<String>,
    pub is_blocklisted: bool,
    pub is_upgrade: bool,
    pub matched_episode_ids: Vec<EpisodeId>,
    pub is_season_pack: bool,
    /// Release proper/repack `(real, version)` rank used internally for `PropersRepacksPolicy` tiebreaking.
    #[serde(skip_serializing)]
    pub revision: (u8, u8),
}

#[derive(Debug, Clone, Serialize)]
pub struct IndexerSearchTelemetry {
    pub indexer_id: IndexerId,
    pub indexer_name: String,
    pub status: String,
    pub result_count: usize,
    pub latency_ms: i32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TargetSearchResult {
    pub version_target_id: VersionTargetId,
    pub query_used: String,
    pub has_quality_profile: bool,
    pub indexers_queried: usize,
    pub indexer_errors: Vec<String>,
    pub indexer_telemetry: Vec<IndexerSearchTelemetry>,
    pub releases: Vec<EvaluatedReleaseView>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RssSyncSummary {
    pub indexers_polled: usize,
    pub releases_fetched: usize,
    pub grabs_triggered: usize,
    pub delayed_grabs: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AutoSearchOutcome {
    pub search: TargetSearchResult,
    pub grabbed: usize,
    pub delayed: usize,
    pub grab_errors: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SweepSummary {
    pub targets_checked: usize,
    pub searches_run: usize,
    pub grabs_triggered: usize,
    pub delayed_grabs: usize,
    pub errors: Vec<String>,
}

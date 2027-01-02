//! Scan options, progress report DTOs, and internal discovery structs for `scanner`.
//!
//! Owns `ScanOptions`, `ScanSessionCache`, `UnmatchedFile`, `TargetScanReport`, `LibraryScanReport`,
//! and crate-private `DiscoveredVideoFile` / `DiscoveredCandidate`. Does *not* own scan traversal
//! (`scanner::discovery`) or DB persistence (`scanner::{library_scan,target_scan,persistence}`).
//! Invariants: report/option DTOs are serializable with no DB or filesystem side effects;
//! `ScanSessionCache` holds per-scan immutable snapshots (`Arc<CompiledRuleset>`, cached profiles).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{LibraryId, MediaItemId, RootFolderId, VersionTargetId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ScanOptions {
    pub force_reprobe: bool,
    pub prune_missing: bool,
    #[serde(default)]
    pub refresh_media_servers: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            force_reprobe: false,
            prune_missing: true,
            refresh_media_servers: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnmatchedFile {
    pub root_folder_id: RootFolderId,
    pub relative_path: String,
    pub size_bytes: i64,
    pub parsed_title: String,
    pub parsed_year: Option<i32>,
    pub parsed_season: Option<i32>,
    pub parsed_episodes: Vec<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetScanReport {
    pub target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub files_scanned: usize,
    pub files_added: usize,
    pub files_updated: usize,
    pub files_unchanged: usize,
    pub files_probed: usize,
    pub files_pruned: usize,
    #[serde(default)]
    pub files_reconciled: usize,
    pub unmapped_video_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryScanReport {
    pub library_id: LibraryId,
    pub targets_scanned: usize,
    pub items_discovered: usize,
    pub tmdb_matched: usize,
    pub files_scanned: usize,
    pub files_added: usize,
    pub files_updated: usize,
    pub files_unchanged: usize,
    pub files_probed: usize,
    pub files_pruned: usize,
    pub unmatched_files: Vec<UnmatchedFile>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct DiscoveredVideoFile {
    pub(super) abs_path: PathBuf,
    pub(super) relative_path: String,
    pub(super) file_name: String,
    pub(super) parent_dir_name: Option<String>,
    pub(super) size_bytes: i64,
}

#[derive(Debug, Clone)]
pub(super) struct DiscoveredCandidate {
    pub(super) root_folder_id: RootFolderId,
    pub(super) folder_rel: String,
    pub(super) is_standalone_file: bool,
    pub(super) is_multi_version_sibling: bool,
    pub(super) files: Vec<UnmatchedFile>,
}

/// Per-library-scan shared snapshot preventing repeated `ffprobe -version` spawns,
/// config/ruleset reloads, profile fetches, and root-folder `read_dir` probes across thousands of targets.
pub(super) struct ScanSessionCache {
    pub(super) cfg: MediaManagementConfig,
    pub(super) ffprobe_ok: bool,
    pub(super) ruleset: Arc<CompiledRuleset>,
    pub(super) bad_groups: Vec<String>,
    pub(super) profiles_by_id: HashMap<i64, QualityProfile>,
    pub(super) root_is_empty: HashMap<i64, bool>,
}

//! Path-scoped completed download scanning facade for external unpackers (Unpackerr / Arr v3).
//!
//! Owns `DownloadedPathScanRequest`, `resolve_path_scan_import_mode`, and
//! `AcquisitionService::process_downloaded_path_scan`. Delegates tracked matching/import to
//! `path_scan::tracked` and untracked catalog matching/import to `path_scan::untracked`.
//! Precondition: callers must enforce authorization on `scan_path`; this service verifies clean
//! absolute paths without `..`, system/data-dir safety, and `read_only_mode`.
//! Invariant: matches active/seeding/submitting tracked downloads before scope filtering so an
//! out-of-scope scan never falls through to untracked `ImportMode::Move`.

mod tracked;
mod untracked;

use std::path::{Component, PathBuf};

use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{DownloadProtocol, LibraryId, MediaType};
use tokio_util::sync::CancellationToken;

use super::discovery::{discover_output_files, validate_output_path_safety};
use super::{CdhCycleSummary, has_active_unpack_markers};
use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::importer::ImportMode;
use crate::media_fs::{load_hygiene_policy, load_media_management_config};

/// Parameters for a path-scoped completed download scan (e.g., Unpackerr `DownloadedMoviesScan` /
/// `DownloadedEpisodesScan`).
#[derive(Debug, Clone)]
pub struct DownloadedPathScanRequest {
    pub scan_path: PathBuf,
    pub download_client_id: Option<String>,
    pub import_mode: ImportMode,
    pub media_types: Vec<MediaType>,
    pub library_id: Option<LibraryId>,
}

/// Resolves the concrete `ImportMode` for a path-scoped scan:
/// - Explicit `Move`, `Copy`, and `HardlinkOrCopy` are honored verbatim.
/// - `Auto` preserves seeding safety for torrent tracked downloads: `Move` is only allowed when
///   `can_move_torrent` is `true`; otherwise uses `HardlinkOrCopy` or `Copy`.
pub(crate) fn resolve_path_scan_import_mode(
    requested: ImportMode,
    tracked_protocol: Option<DownloadProtocol>,
    can_move_torrent: bool,
    media_cfg: &MediaManagementConfig,
) -> ImportMode {
    match requested {
        ImportMode::Move => ImportMode::Move,
        ImportMode::Copy => ImportMode::Copy,
        ImportMode::HardlinkOrCopy => ImportMode::HardlinkOrCopy,
        ImportMode::Auto => match tracked_protocol {
            Some(DownloadProtocol::Torrent) if !can_move_torrent => {
                if media_cfg.use_hardlinks {
                    ImportMode::HardlinkOrCopy
                } else {
                    ImportMode::Copy
                }
            }
            _ => ImportMode::Move,
        },
    }
}

impl AcquisitionService {
    /// Scans a specific extracted/downloaded path (`scan_path`) and imports matching video files
    /// into scoped libraries.
    ///
    /// Precondition: callers must authorize `scan_path` access (this method checks `read_only_mode`,
    /// clean absolute path without `..`, protected system/data directories, and unpack markers).
    pub async fn process_downloaded_path_scan(
        &self,
        req: DownloadedPathScanRequest,
        cancel: CancellationToken,
    ) -> Result<CdhCycleSummary, CoreError> {
        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest(
                "Path-scoped CDH scan cancelled".into(),
            ));
        }

        let media_cfg = load_media_management_config(&self.config_store).await?;
        if media_cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; path-scoped download import is blocked".to_string(),
            ));
        }

        if !req.scan_path.is_absolute()
            || req
                .scan_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(CoreError::validation(
                "scan_path must be a clean absolute path without '..'",
                Some("scan_path"),
            ));
        }

        let safety_path = req.scan_path.clone();
        let safety_data_dir = self.data_dir.clone();
        let unpacking = tokio::task::spawn_blocking(move || {
            validate_output_path_safety(&safety_path, safety_data_dir.as_deref())?;
            Ok::<bool, CoreError>(has_active_unpack_markers(&safety_path))
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Path scan safety check panicked: {e}")))??;

        let mut summary = CdhCycleSummary::default();
        if unpacking {
            summary.errors.push(
                "Scan path still has active unpack or partial download markers; skipping import"
                    .to_string(),
            );
            return Ok(summary);
        }

        let mut disc = discover_output_files(req.scan_path.clone(), self.data_dir.clone()).await?;

        let hygiene = load_hygiene_policy(&self.config_store).await?;
        let compiled_hygiene = CompiledHygienePolicy::compile(&hygiene);
        let all_str: Vec<String> = disc
            .all_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let all_refs: Vec<&str> = all_str.iter().map(String::as_str).collect();
        match compiled_hygiene.inspect(&all_refs) {
            HygieneVerdict::Clean => {}
            HygieneVerdict::PackedArchiveOnly => {
                return Ok(summary);
            }
            HygieneVerdict::Blocked {
                reason,
                offending_file,
            } => {
                summary.failed += 1;
                summary.errors.push(format!(
                    "Blocked by download hygiene policy: {reason} ({offending_file})"
                ));
                return Ok(summary);
            }
        }

        disc.video_files.retain(|(_, _, sz)| *sz > 0);
        if disc.video_files.is_empty() {
            return Ok(summary);
        }

        // Match any active/in-flight/seeding tracked download BEFORE enforcing library scope so
        // an out-of-scope path scan never falls through to untracked `ImportMode::Move`.
        if let Some(ref ext_id) = req.download_client_id
            && let Some(matched) = self.find_tracked_download_by_external_id(ext_id).await?
        {
            if matches!(
                matched.0.state.as_str(),
                "submitting" | "importing" | "imported_seeding" | "imported"
            ) {
                tracing::info!(
                    tracked_download_id = matched.0.id,
                    state = %matched.0.state,
                    external_id = %ext_id,
                    "Ignoring path-scoped scan for download already submitting, importing, or imported"
                );
                return Ok(summary);
            }
            summary.tracked_checked += 1;
            return self
                .import_tracked_from_path_scan(
                    matched.0,
                    matched.1,
                    &req,
                    &disc,
                    &media_cfg,
                    &cancel,
                    summary,
                )
                .await;
        }

        let effective_mode = resolve_path_scan_import_mode(req.import_mode, None, true, &media_cfg);
        self.import_untracked_from_path_scan(&req, &disc, effective_mode, &cancel, summary)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_fs::is_probable_sample_filename;

    #[test]
    fn resolve_path_scan_import_mode_protects_seeding_torrents_and_honors_explicit_overrides() {
        let mut cfg = MediaManagementConfig::preset_trash();
        cfg.use_hardlinks = true;

        assert_eq!(
            resolve_path_scan_import_mode(
                ImportMode::Move,
                Some(DownloadProtocol::Torrent),
                false,
                &cfg
            ),
            ImportMode::Move
        );
        assert_eq!(
            resolve_path_scan_import_mode(
                ImportMode::Copy,
                Some(DownloadProtocol::Usenet),
                true,
                &cfg
            ),
            ImportMode::Copy
        );
        assert_eq!(
            resolve_path_scan_import_mode(
                ImportMode::Auto,
                Some(DownloadProtocol::Torrent),
                false,
                &cfg
            ),
            ImportMode::HardlinkOrCopy
        );
        cfg.use_hardlinks = false;
        assert_eq!(
            resolve_path_scan_import_mode(
                ImportMode::Auto,
                Some(DownloadProtocol::Torrent),
                false,
                &cfg
            ),
            ImportMode::Copy
        );
        assert_eq!(
            resolve_path_scan_import_mode(
                ImportMode::Auto,
                Some(DownloadProtocol::Torrent),
                true,
                &cfg
            ),
            ImportMode::Move
        );
        assert_eq!(
            resolve_path_scan_import_mode(
                ImportMode::Auto,
                Some(DownloadProtocol::Usenet),
                false,
                &cfg
            ),
            ImportMode::Move
        );
        assert_eq!(
            resolve_path_scan_import_mode(ImportMode::Auto, None, true, &cfg),
            ImportMode::Move
        );
    }

    #[test]
    fn probable_sample_filename_detection_matches_common_scene_samples() {
        assert!(is_probable_sample_filename("Movie.2025.1080p.SAMPLE.mkv"));
        assert!(is_probable_sample_filename("movie-sample.mkv"));
        assert!(is_probable_sample_filename("sample.mkv"));
        assert!(!is_probable_sample_filename("Movie.2025.1080p.WEB-DL.mkv"));
        assert!(!is_probable_sample_filename("The.Sample.Movie.2025.mkv"));
    }
}

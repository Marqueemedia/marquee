//! Kodi/Jellyfin/Emby media-folder sidecar artwork exporter (`poster.jpg`, `fanart.jpg`,
//! `banner.jpg`, `clearlogo.png`, `seasonXX-poster.jpg`).
//!
//! Owns atomic, root-confined, permission-aware copies directly from `<data_dir>/media_cover/`
//! into existing media target folders (never triggering upstream HTTP fetches and never creating
//! empty folders). Does *not* own upstream fetching (`marquee-integrations::artwork`) or `.nfo`
//! XML generation (`importer::nfo`).
//! Invariants: honors `metadata_artwork_enabled` and `read_only_mode`, refuses symlinks and
//! library-root bare writes, and never fails parent imports or artwork caching on I/O errors.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use marquee_db::entities::{media_artwork, media_items, root_folders, seasons, version_targets};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    ArtworkKind, ArtworkVariant, sidecar_artwork_filename, sidecar_season_poster_filename,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{
    apply_file_permissions, apply_group_ownership, ensure_within_root, is_read_only_env_locked,
    load_media_management_config, open_regular_file_nofollow, resolve_target_base_dir,
    resolve_target_dir, sync_parent_dir,
};

use super::{ArtworkService, storage};

const SQL_IN_CHUNK_SIZE: usize = 500;
const EXPORT_TARGET_CHUNK_SIZE: usize = 50;
const ALL_MEDIA_KINDS: [ArtworkKind; 4] = [
    ArtworkKind::Poster,
    ArtworkKind::Fanart,
    ArtworkKind::Banner,
    ArtworkKind::Clearlogo,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SidecarWriteOutcome {
    Written,
    SkippedExisting,
    Unchanged,
    SourceMissing,
}

/// Summary counters returned by bulk media-folder sidecar artwork export.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SidecarExportSummary {
    pub written: u64,
    pub skipped: u64,
    pub failed: u64,
}

#[derive(Clone)]
struct OwnedSidecarPerms {
    perms: Option<(String, String)>,
    chown_group: Option<String>,
    overwrite: bool,
}

impl OwnedSidecarPerms {
    fn from_config(cfg: &MediaManagementConfig) -> Self {
        Self {
            perms: cfg
                .set_permissions
                .then(|| (cfg.chmod_folder.clone(), cfg.chmod_file.clone())),
            chown_group: cfg
                .chown_group
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            overwrite: cfg.metadata_artwork_overwrite,
        }
    }

    fn perms_ref(&self) -> Option<(&str, &str)> {
        self.perms.as_ref().map(|(d, f)| (d.as_str(), f.as_str()))
    }
}

#[derive(Clone)]
struct TargetSidecarPlan {
    root_path: PathBuf,
    folder_path: String,
    exports: Vec<SidecarItem>,
}

#[derive(Clone)]
struct SidecarItem {
    cache_rel: PathBuf,
    slot: SidecarSlot,
}

#[derive(Clone, Copy)]
enum SidecarSlot {
    Media(ArtworkKind),
    Season(i32),
}

/// Atomically copies one locally cached `media_cover/` variant into an existing media folder
/// destination, enforcing root confinement, symlink rejection, idempotency, and Unix permissions.
fn write_sidecar_artwork_atomic(
    media_cover_dir: &Path,
    cache_rel: &Path,
    root_path: &Path,
    dest_path: &Path,
    overwrite: bool,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) -> Result<SidecarWriteOutcome, CoreError> {
    let Some(bytes) = storage::read_variant_bytes(media_cover_dir, cache_rel)? else {
        return Ok(SidecarWriteOutcome::SourceMissing);
    };

    let safe_dest = ensure_within_root(root_path, dest_path)?;
    let Some(parent) = safe_dest.parent() else {
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Artwork sidecar destination '{}' has no parent directory",
            safe_dest.display()
        )));
    };
    let parent_meta = match std::fs::symlink_metadata(parent) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SidecarWriteOutcome::SkippedExisting);
        }
        Err(e) => {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting artwork sidecar parent '{}': {e}",
                parent.display()
            )));
        }
    };
    if !parent_meta.file_type().is_dir() || parent_meta.file_type().is_symlink() {
        return Err(CoreError::validation(
            format!(
                "Refusing to write artwork sidecar into non-directory or symlink '{}'",
                parent.display()
            ),
            Some("artwork_path"),
        ));
    }

    if let Ok(existing_meta) = std::fs::symlink_metadata(&safe_dest) {
        if existing_meta.file_type().is_symlink() {
            return Err(CoreError::validation(
                format!(
                    "Refusing to overwrite symlink artwork sidecar '{}'",
                    safe_dest.display()
                ),
                Some("artwork_path"),
            ));
        }
        if !existing_meta.file_type().is_file() {
            return Err(CoreError::validation(
                format!(
                    "Refusing to overwrite non-regular artwork sidecar '{}'",
                    safe_dest.display()
                ),
                Some("artwork_path"),
            ));
        }
        if !overwrite {
            return Ok(SidecarWriteOutcome::SkippedExisting);
        }
        if existing_meta.len() == bytes.len() as u64
            && let Ok(mut existing_file) = open_regular_file_nofollow(&safe_dest)
        {
            let mut existing_bytes = Vec::with_capacity(bytes.len());
            if existing_file.read_to_end(&mut existing_bytes).is_ok() && existing_bytes == bytes {
                return Ok(SidecarWriteOutcome::Unchanged);
            }
        }
    }

    let tmp = parent.join(format!(".marquee-art-{}", Uuid::new_v4().simple()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        apply_file_permissions(&tmp, perms);
        apply_group_ownership(&tmp, chown_group);
        std::fs::rename(&tmp, &safe_dest)?;
        let _ = sync_parent_dir(&safe_dest);
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(CoreError::Internal(anyhow::anyhow!(
            "Failed writing artwork sidecar '{}': {err}",
            safe_dest.display()
        )));
    }
    Ok(SidecarWriteOutcome::Written)
}

/// Resolves `(target_dir, optional_standalone_stem)` for an existing media target folder.
/// Returns `None` when `folder_path` is empty, does not exist on disk yet, points at a symlink,
/// or resolves to the top-level library `root_path` itself (for non-standalone targets).
fn resolve_sidecar_target(
    root_path: &Path,
    folder_path: &str,
    dest_abs_hint: Option<&Path>,
) -> Option<(PathBuf, Option<String>)> {
    let trimmed = folder_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (base_dir, is_standalone) = resolve_target_base_dir(root_path, trimmed).ok()?;
    let base_meta = std::fs::symlink_metadata(&base_dir).ok()?;
    if !base_meta.file_type().is_dir() || base_meta.file_type().is_symlink() {
        return None;
    }

    if is_standalone {
        let raw_stem = dest_abs_hint
            .and_then(|p| p.file_stem())
            .map(std::ffi::OsStr::to_os_string)
            .or_else(|| {
                resolve_target_dir(root_path, trimmed)
                    .ok()
                    .and_then(|p| p.file_stem().map(std::ffi::OsStr::to_os_string))
            })?;
        let stem = raw_stem.to_str()?.trim();
        if stem.is_empty() {
            return None;
        }
        Some((base_dir, Some(stem.to_string())))
    } else {
        let root_canon = std::fs::canonicalize(root_path).ok()?;
        let base_canon = std::fs::canonicalize(&base_dir).ok()?;
        if base_canon == root_canon {
            return None;
        }
        Some((base_dir, None))
    }
}

fn export_items_into_target(
    media_cover_dir: &Path,
    root_path: &Path,
    folder_path: &str,
    dest_abs_hint: Option<&Path>,
    exports: &[SidecarItem],
    opts: &OwnedSidecarPerms,
) -> SidecarExportSummary {
    let mut summary = SidecarExportSummary::default();
    let Some((base_dir, standalone_stem)) =
        resolve_sidecar_target(root_path, folder_path, dest_abs_hint)
    else {
        return summary;
    };

    for item in exports {
        let filename = match item.slot {
            SidecarSlot::Media(kind) => {
                sidecar_artwork_filename(kind, standalone_stem.as_deref())
            }
            SidecarSlot::Season(season_number) => {
                if standalone_stem.is_some() {
                    continue;
                }
                let Some(name) = sidecar_season_poster_filename(season_number) else {
                    continue;
                };
                name
            }
        };
        let dest = base_dir.join(&filename);
        match write_sidecar_artwork_atomic(
            media_cover_dir,
            &item.cache_rel,
            root_path,
            &dest,
            opts.overwrite,
            opts.perms_ref(),
            opts.chown_group.as_deref(),
        ) {
            Ok(SidecarWriteOutcome::Written) => summary.written += 1,
            Ok(SidecarWriteOutcome::SkippedExisting | SidecarWriteOutcome::Unchanged) => {
                summary.skipped += 1;
            }
            Ok(SidecarWriteOutcome::SourceMissing) => {}
            Err(err) => {
                summary.failed += 1;
                tracing::warn!(
                    artwork_path = %dest.display(),
                    error = %err,
                    "Failed writing sidecar artwork file"
                );
            }
        }
    }
    summary
}

impl ArtworkService {
    /// Best-effort export of locally cached sidecar artwork into a target folder right after a
    /// media import. Reads strictly from `ReadDb` and `media_cover/`; never fails the import.
    pub async fn export_import_sidecars(
        &self,
        cfg: &MediaManagementConfig,
        media_item_id: i64,
        media_type: &str,
        root_path: &Path,
        folder_path: &str,
        dest_abs: Option<&Path>,
    ) {
        if !cfg.metadata_artwork_enabled || cfg.read_only_mode || is_read_only_env_locked() {
            return;
        }
        let is_movie = media_type == "movie";
        if is_movie && !cfg.metadata_artwork_movies {
            return;
        }
        if !is_movie && !cfg.metadata_artwork_series && !cfg.metadata_artwork_seasons {
            return;
        }

        let mut exports = Vec::new();
        if (is_movie && cfg.metadata_artwork_movies) || (!is_movie && cfg.metadata_artwork_series) {
            for kind in ALL_MEDIA_KINDS {
                exports.push(SidecarItem {
                    cache_rel: storage::media_variant_rel(
                        media_item_id,
                        kind,
                        ArtworkVariant::Full,
                    ),
                    slot: SidecarSlot::Media(kind),
                });
            }
        }
        if !is_movie && cfg.metadata_artwork_seasons {
            let conn = self.inner.db.read().conn();
            match seasons::Entity::find()
                .filter(seasons::Column::MediaItemId.eq(media_item_id))
                .all(conn)
                .await
            {
                Ok(season_rows) => {
                    for season in season_rows {
                        if season.season_number >= 0 {
                            exports.push(SidecarItem {
                                cache_rel: storage::season_variant_rel(
                                    media_item_id,
                                    season.season_number,
                                    ArtworkVariant::Full,
                                ),
                                slot: SidecarSlot::Season(season.season_number),
                            });
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        media_item_id,
                        error = %err,
                        "Failed loading seasons for sidecar artwork export"
                    );
                }
            }
        }
        if exports.is_empty() {
            return;
        }

        let media_cover_dir = self.inner.media_cover_dir.clone();
        let root_buf = root_path.to_path_buf();
        let folder_owned = folder_path.to_string();
        let dest_hint = dest_abs.map(Path::to_path_buf);
        let opts = OwnedSidecarPerms::from_config(cfg);

        let _ = tokio::task::spawn_blocking(move || {
            let _ = export_items_into_target(
                &media_cover_dir,
                &root_buf,
                &folder_owned,
                dest_hint.as_deref(),
                &exports,
                &opts,
            );
        })
        .await;
    }

    /// Best-effort export of a single newly cached `media_artwork` row into every existing target
    /// folder belonging to its owner. Never fails `process_artwork_row`.
    pub(super) async fn export_sidecars_for_cached_row(
        &self,
        row: &media_artwork::Model,
        kind: ArtworkKind,
    ) {
        if row.collection_id.is_some() {
            return;
        }
        let Ok(cfg) = load_media_management_config(&self.inner.config_store).await else {
            return;
        };
        if !cfg.metadata_artwork_enabled || cfg.read_only_mode || is_read_only_env_locked() {
            return;
        }

        let conn = self.inner.db.read().conn();
        let (media_item_id, season_number) = if let Some(mid) = row.media_item_id {
            (mid, None)
        } else if let Some(sid) = row.season_id {
            if !cfg.metadata_artwork_seasons {
                return;
            }
            let Ok(Some(season)) = seasons::Entity::find_by_id(sid).one(conn).await else {
                return;
            };
            if season.season_number < 0 {
                return;
            }
            (season.media_item_id, Some(season.season_number))
        } else {
            return;
        };

        let Ok(Some(item)) = media_items::Entity::find_by_id(media_item_id)
            .one(conn)
            .await
        else {
            return;
        };
        let is_movie = item.media_type == "movie";
        if season_number.is_some() {
            if is_movie || !cfg.metadata_artwork_seasons {
                return;
            }
        } else if (is_movie && !cfg.metadata_artwork_movies)
            || (!is_movie && !cfg.metadata_artwork_series)
        {
            return;
        }

        let Ok(targets) = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(media_item_id))
            .all(conn)
            .await
        else {
            return;
        };
        let mut root_ids: Vec<i64> = targets
            .iter()
            .filter(|t| !t.folder_path.trim().is_empty())
            .map(|t| t.root_folder_id)
            .collect();
        if root_ids.is_empty() {
            return;
        }
        root_ids.sort_unstable();
        root_ids.dedup();
        let Ok(root_rows) = root_folders::Entity::find()
            .filter(root_folders::Column::Id.is_in(root_ids))
            .all(conn)
            .await
        else {
            return;
        };
        let root_map: HashMap<i64, PathBuf> = root_rows
            .into_iter()
            .map(|r| (r.id, PathBuf::from(r.path)))
            .collect();

        let plans: Vec<(PathBuf, String)> = targets
            .into_iter()
            .filter_map(|t| {
                let folder = t.folder_path.trim();
                if folder.is_empty() {
                    return None;
                }
                let root = root_map.get(&t.root_folder_id)?.clone();
                Some((root, folder.to_string()))
            })
            .collect();
        if plans.is_empty() {
            return;
        }

        let media_cover_dir = self.inner.media_cover_dir.clone();
        let opts = OwnedSidecarPerms::from_config(&cfg);
        let _ = tokio::task::spawn_blocking(move || {
            for (root_path, folder_path) in plans {
                let item = match season_number {
                    Some(sn) => SidecarItem {
                        cache_rel: storage::season_variant_rel(
                            media_item_id,
                            sn,
                            ArtworkVariant::Full,
                        ),
                        slot: SidecarSlot::Season(sn),
                    },
                    None => SidecarItem {
                        cache_rel: storage::media_variant_rel(
                            media_item_id,
                            kind,
                            ArtworkVariant::Full,
                        ),
                        slot: SidecarSlot::Media(kind),
                    },
                };
                let _ = export_items_into_target(
                    &media_cover_dir,
                    &root_path,
                    &folder_path,
                    None,
                    &[item],
                    &opts,
                );
            }
        })
        .await;
    }

    /// Exports all locally cached `media_artwork` entries into existing media target folders
    /// (invoked by `JOB_ARTWORK_SYNC` for bulk backfill). Uses `ReadDb` only and honors `cancel`.
    pub async fn export_all_cached_sidecars(
        &self,
        cancel: &CancellationToken,
    ) -> Result<SidecarExportSummary, CoreError> {
        let cfg = load_media_management_config(&self.inner.config_store).await?;
        if !cfg.metadata_artwork_enabled
            || cfg.read_only_mode
            || is_read_only_env_locked()
            || (!cfg.metadata_artwork_movies
                && !cfg.metadata_artwork_series
                && !cfg.metadata_artwork_seasons)
        {
            return Ok(SidecarExportSummary::default());
        }
        if cancel.is_cancelled() {
            return Ok(SidecarExportSummary::default());
        }

        let conn = self.inner.db.read().conn();
        let root_map: HashMap<i64, PathBuf> = root_folders::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.id, PathBuf::from(r.path)))
            .collect();

        let targets: Vec<version_targets::Model> = version_targets::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .filter(|t| !t.folder_path.trim().is_empty() && root_map.contains_key(&t.root_folder_id))
            .collect();
        if targets.is_empty() {
            return Ok(SidecarExportSummary::default());
        }

        let mut media_ids: Vec<i64> = targets.iter().map(|t| t.media_item_id).collect();
        media_ids.sort_unstable();
        media_ids.dedup();

        let mut media_types: HashMap<i64, String> = HashMap::with_capacity(media_ids.len());
        let mut cached_kinds_by_media: HashMap<i64, Vec<ArtworkKind>> = HashMap::new();
        let mut non_movie_ids: Vec<i64> = Vec::new();

        for chunk in media_ids.chunks(SQL_IN_CHUNK_SIZE) {
            if cancel.is_cancelled() {
                return Ok(SidecarExportSummary::default());
            }
            let items = media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for item in items {
                if item.media_type != "movie" {
                    non_movie_ids.push(item.id);
                }
                media_types.insert(item.id, item.media_type);
            }

            let art_rows = media_artwork::Entity::find()
                .filter(media_artwork::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_artwork::Column::State.eq("cached"))
                .all(conn)
                .await?;
            for row in art_rows {
                if let (Some(mid), Ok(kind)) = (row.media_item_id, row.kind.parse::<ArtworkKind>())
                {
                    cached_kinds_by_media.entry(mid).or_default().push(kind);
                }
            }
        }

        let mut cached_seasons_by_media: HashMap<i64, Vec<i32>> = HashMap::new();
        if cfg.metadata_artwork_seasons && !non_movie_ids.is_empty() {
            let mut season_owner_by_id: HashMap<i64, (i64, i32)> = HashMap::new();
            for chunk in non_movie_ids.chunks(SQL_IN_CHUNK_SIZE) {
                if cancel.is_cancelled() {
                    return Ok(SidecarExportSummary::default());
                }
                let rows = seasons::Entity::find()
                    .filter(seasons::Column::MediaItemId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?;
                for s in rows {
                    if s.season_number >= 0 {
                        season_owner_by_id.insert(s.id, (s.media_item_id, s.season_number));
                    }
                }
            }
            let season_ids: Vec<i64> = season_owner_by_id.keys().copied().collect();
            let mut seen_season_pairs: HashSet<(i64, i32)> = HashSet::new();
            for chunk in season_ids.chunks(SQL_IN_CHUNK_SIZE) {
                if cancel.is_cancelled() {
                    return Ok(SidecarExportSummary::default());
                }
                let art_rows = media_artwork::Entity::find()
                    .filter(media_artwork::Column::SeasonId.is_in(chunk.to_vec()))
                    .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
                    .filter(media_artwork::Column::State.eq("cached"))
                    .all(conn)
                    .await?;
                for row in art_rows {
                    if let Some(sid) = row.season_id
                        && let Some(&(mid, sn)) = season_owner_by_id.get(&sid)
                        && seen_season_pairs.insert((mid, sn))
                    {
                        cached_seasons_by_media.entry(mid).or_default().push(sn);
                    }
                }
            }
        }

        let mut plans: Vec<TargetSidecarPlan> = Vec::new();
        for target in targets {
            let Some(root_path) = root_map.get(&target.root_folder_id) else {
                continue;
            };
            let Some(media_type) = media_types.get(&target.media_item_id) else {
                continue;
            };
            let is_movie = media_type == "movie";
            let mut exports = Vec::new();
            if ((is_movie && cfg.metadata_artwork_movies)
                || (!is_movie && cfg.metadata_artwork_series))
                && let Some(kinds) = cached_kinds_by_media.get(&target.media_item_id)
            {
                for &kind in kinds {
                    exports.push(SidecarItem {
                        cache_rel: storage::media_variant_rel(
                            target.media_item_id,
                            kind,
                            ArtworkVariant::Full,
                        ),
                        slot: SidecarSlot::Media(kind),
                    });
                }
            }
            if !is_movie
                && cfg.metadata_artwork_seasons
                && let Some(season_nums) = cached_seasons_by_media.get(&target.media_item_id)
            {
                for &sn in season_nums {
                    exports.push(SidecarItem {
                        cache_rel: storage::season_variant_rel(
                            target.media_item_id,
                            sn,
                            ArtworkVariant::Full,
                        ),
                        slot: SidecarSlot::Season(sn),
                    });
                }
            }
            if !exports.is_empty() {
                plans.push(TargetSidecarPlan {
                    root_path: root_path.clone(),
                    folder_path: target.folder_path,
                    exports,
                });
            }
        }

        let mut total = SidecarExportSummary::default();
        let opts = OwnedSidecarPerms::from_config(&cfg);
        for chunk in plans.chunks(EXPORT_TARGET_CHUNK_SIZE) {
            if cancel.is_cancelled() {
                break;
            }
            let chunk_plans = chunk.to_vec();
            let media_cover_dir = self.inner.media_cover_dir.clone();
            let opts_chunk = opts.clone();
            let chunk_summary = tokio::task::spawn_blocking(move || {
                let mut acc = SidecarExportSummary::default();
                for plan in chunk_plans {
                    let s = export_items_into_target(
                        &media_cover_dir,
                        &plan.root_path,
                        &plan.folder_path,
                        None,
                        &plan.exports,
                        &opts_chunk,
                    );
                    acc.written += s.written;
                    acc.skipped += s.skipped;
                    acc.failed += s.failed;
                }
                acc
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Sidecar export panicked: {e}")))?;

            total.written += chunk_summary.written;
            total.skipped += chunk_summary.skipped;
            total.failed += chunk_summary.failed;
        }
        Ok(total)
    }
}

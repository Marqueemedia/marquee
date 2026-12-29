//! Async `ReadDb` orchestration for Kodi/Jellyfin/Emby media-folder sidecar artwork export.
//!
//! Owns `SidecarExportSummary`, `export_import_sidecars`, `export_sidecars_for_cached_row`, and
//! `export_all_cached_sidecars`. Does *not* own low-level atomic file writes (`sidecar::writer`).
//! Invariants: honors `metadata_artwork_enabled`, `read_only_mode`, and `MARQUEE_READ_ONLY`;
//! queries `media_artwork` (`state = 'cached'`) even on post-import exports so stale rematched
//! files on disk are never copied; passes `CancellationToken` into bulk `spawn_blocking` loops.

mod writer;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use marquee_db::entities::{media_artwork, media_items, root_folders, seasons, version_targets};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{ArtworkKind, ArtworkVariant};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::media_fs::{is_read_only_env_locked, load_media_management_config};

#[cfg(not(test))]
use self::writer::{OwnedSidecarPerms, SidecarItem, SidecarSlot, export_items_into_target};
#[cfg(test)]
pub(super) use self::writer::{
    OwnedSidecarPerms, SidecarItem, SidecarSlot, export_items_into_target,
    write_sidecar_artwork_atomic,
};
use super::{ArtworkService, storage};

const SQL_IN_CHUNK_SIZE: usize = 500;
const EXPORT_TARGET_CHUNK_SIZE: usize = 50;

/// Summary counters returned by bulk media-folder sidecar artwork export.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SidecarExportSummary {
    pub written: u64,
    pub skipped: u64,
    pub failed: u64,
}

#[derive(Clone)]
struct TargetSidecarPlan {
    root_path: PathBuf,
    folder_path: String,
    exports: Vec<SidecarItem>,
}

impl ArtworkService {
    /// Best-effort export of locally cached sidecar artwork into a target folder right after a
    /// media import. Queries `media_artwork` (`state = 'cached'`) on `ReadDb` so stale/rematched
    /// cache files left on disk are never exported; never fails the parent import.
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

        let conn = self.inner.db.read().conn();
        let mut exports = Vec::new();
        if (is_movie && cfg.metadata_artwork_movies) || (!is_movie && cfg.metadata_artwork_series) {
            match media_artwork::Entity::find()
                .select_only()
                .column(media_artwork::Column::Kind)
                .filter(media_artwork::Column::MediaItemId.eq(media_item_id))
                .filter(media_artwork::Column::State.eq("cached"))
                .into_tuple::<String>()
                .all(conn)
                .await
            {
                Ok(kinds) => {
                    for kind_str in kinds {
                        if let Ok(kind) = kind_str.parse::<ArtworkKind>() {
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
                }
                Err(err) => {
                    tracing::warn!(
                        media_item_id,
                        error = %err,
                        "Failed loading cached media_artwork rows for import sidecar export"
                    );
                }
            }
        }
        if !is_movie && cfg.metadata_artwork_seasons {
            match seasons::Entity::find()
                .select_only()
                .column(seasons::Column::Id)
                .column(seasons::Column::SeasonNumber)
                .filter(seasons::Column::MediaItemId.eq(media_item_id))
                .into_tuple::<(i64, i32)>()
                .all(conn)
                .await
            {
                Ok(season_rows) => {
                    let season_num_by_id: HashMap<i64, i32> = season_rows
                        .into_iter()
                        .filter(|&(_, sn)| sn >= 0)
                        .collect();
                    let season_ids: Vec<i64> = season_num_by_id.keys().copied().collect();
                    for chunk in season_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        if let Ok(cached_sids) = media_artwork::Entity::find()
                            .select_only()
                            .column(media_artwork::Column::SeasonId)
                            .filter(media_artwork::Column::SeasonId.is_in(chunk.to_vec()))
                            .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
                            .filter(media_artwork::Column::State.eq("cached"))
                            .into_tuple::<Option<i64>>()
                            .all(conn)
                            .await
                        {
                            for sid in cached_sids.into_iter().flatten() {
                                if let Some(&sn) = season_num_by_id.get(&sid) {
                                    exports.push(SidecarItem {
                                        cache_rel: storage::season_variant_rel(
                                            media_item_id,
                                            sn,
                                            ArtworkVariant::Full,
                                        ),
                                        slot: SidecarSlot::Season(sn),
                                    });
                                }
                            }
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
        let cfg_owned = cfg.clone();

        let _ = tokio::task::spawn_blocking(move || {
            let opts = OwnedSidecarPerms::from_config(&cfg_owned);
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
        let cfg_owned = cfg.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let opts = OwnedSidecarPerms::from_config(&cfg_owned);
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

        let targets: Vec<(i64, i64, String)> = version_targets::Entity::find()
            .select_only()
            .column(version_targets::Column::MediaItemId)
            .column(version_targets::Column::RootFolderId)
            .column(version_targets::Column::FolderPath)
            .into_tuple::<(i64, i64, String)>()
            .all(conn)
            .await?
            .into_iter()
            .filter(|(_, rf_id, fp)| !fp.trim().is_empty() && root_map.contains_key(rf_id))
            .collect();
        if targets.is_empty() {
            return Ok(SidecarExportSummary::default());
        }

        let mut media_ids: Vec<i64> = targets.iter().map(|t| t.0).collect();
        media_ids.sort_unstable();
        media_ids.dedup();

        let mut media_types: HashMap<i64, String> = HashMap::with_capacity(media_ids.len());
        let mut cached_kinds_by_media: HashMap<i64, Vec<ArtworkKind>> = HashMap::new();
        let mut non_movie_ids: Vec<i64> = Vec::new();

        for chunk in media_ids.chunks(SQL_IN_CHUNK_SIZE) {
            if cancel.is_cancelled() {
                return Ok(SidecarExportSummary::default());
            }
            let items: Vec<(i64, String)> = media_items::Entity::find()
                .select_only()
                .column(media_items::Column::Id)
                .column(media_items::Column::MediaType)
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await?;
            for (id, mt) in items {
                if mt != "movie" {
                    non_movie_ids.push(id);
                }
                media_types.insert(id, mt);
            }

            let art_rows: Vec<(Option<i64>, String)> = media_artwork::Entity::find()
                .select_only()
                .column(media_artwork::Column::MediaItemId)
                .column(media_artwork::Column::Kind)
                .filter(media_artwork::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_artwork::Column::State.eq("cached"))
                .into_tuple()
                .all(conn)
                .await?;
            for (mid_opt, kind_str) in art_rows {
                if let (Some(mid), Ok(kind)) = (mid_opt, kind_str.parse::<ArtworkKind>()) {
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
                let rows: Vec<(i64, i64, i32)> = seasons::Entity::find()
                    .select_only()
                    .column(seasons::Column::Id)
                    .column(seasons::Column::MediaItemId)
                    .column(seasons::Column::SeasonNumber)
                    .filter(seasons::Column::MediaItemId.is_in(chunk.to_vec()))
                    .into_tuple()
                    .all(conn)
                    .await?;
                for (id, mid, sn) in rows {
                    if sn >= 0 {
                        season_owner_by_id.insert(id, (mid, sn));
                    }
                }
            }
            let season_ids: Vec<i64> = season_owner_by_id.keys().copied().collect();
            let mut seen_season_pairs: HashSet<(i64, i32)> = HashSet::new();
            for chunk in season_ids.chunks(SQL_IN_CHUNK_SIZE) {
                if cancel.is_cancelled() {
                    return Ok(SidecarExportSummary::default());
                }
                let art_rows: Vec<Option<i64>> = media_artwork::Entity::find()
                    .select_only()
                    .column(media_artwork::Column::SeasonId)
                    .filter(media_artwork::Column::SeasonId.is_in(chunk.to_vec()))
                    .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
                    .filter(media_artwork::Column::State.eq("cached"))
                    .into_tuple()
                    .all(conn)
                    .await?;
                for sid in art_rows.into_iter().flatten() {
                    if let Some(&(mid, sn)) = season_owner_by_id.get(&sid)
                        && seen_season_pairs.insert((mid, sn))
                    {
                        cached_seasons_by_media.entry(mid).or_default().push(sn);
                    }
                }
            }
        }

        let mut plans: Vec<TargetSidecarPlan> = Vec::new();
        for (media_item_id, root_folder_id, folder_path) in targets {
            let Some(root_path) = root_map.get(&root_folder_id) else {
                continue;
            };
            let Some(media_type) = media_types.get(&media_item_id) else {
                continue;
            };
            let is_movie = media_type == "movie";
            let mut exports = Vec::new();
            if ((is_movie && cfg.metadata_artwork_movies)
                || (!is_movie && cfg.metadata_artwork_series))
                && let Some(kinds) = cached_kinds_by_media.get(&media_item_id)
            {
                for &kind in kinds {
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
            if !is_movie
                && cfg.metadata_artwork_seasons
                && let Some(season_nums) = cached_seasons_by_media.get(&media_item_id)
            {
                for &sn in season_nums {
                    exports.push(SidecarItem {
                        cache_rel: storage::season_variant_rel(
                            media_item_id,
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
                    folder_path,
                    exports,
                });
            }
        }

        let mut total = SidecarExportSummary::default();
        let cfg_owned = cfg.clone();
        let opts = tokio::task::spawn_blocking(move || OwnedSidecarPerms::from_config(&cfg_owned))
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Sidecar perms panicked: {e}")))?;
        for chunk in plans.chunks(EXPORT_TARGET_CHUNK_SIZE) {
            if cancel.is_cancelled() {
                break;
            }
            let chunk_plans = chunk.to_vec();
            let media_cover_dir = self.inner.media_cover_dir.clone();
            let opts_chunk = opts.clone();
            let cancel_chunk = cancel.clone();
            let chunk_summary = tokio::task::spawn_blocking(move || {
                let mut acc = SidecarExportSummary::default();
                for plan in chunk_plans {
                    if cancel_chunk.is_cancelled() {
                        break;
                    }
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

//! Batched database upsert and pruning transactions for `scanner::target_scan`.
//!
//! Owns `PendingScanFile`, `collect_pruned_files`, `upsert_target_media_files_in_tx`, and
//! `prune_target_media_files_in_tx`. Does *not* own filesystem walks (`scanner::discovery`),
//! `ffprobe` invocation (`scanner::target_scan`), or rollup recomputation (`marquee-db::rollups`).
//! Invariants: batches all `IN (...)` and `insert_many` statements by `SCAN_DB_BATCH_CHUNK` and
//! only unmonitors episodes/targets when `unmonitor_deleted` is enabled and no covering file remains.

use std::collections::{BTreeSet, HashMap, HashSet};

use marquee_db::entities::{
    media_file_episodes, media_files, version_target_episodes, version_targets,
};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use crate::error::CoreError;
use crate::media_fs::ExtractedFileMetadata;

use super::SCAN_DB_BATCH_CHUNK;
use super::discovery::clean_opt_len_str;
use super::target_scan::TargetScanContext;
use super::types::TargetScanReport;

#[derive(Clone)]
pub(super) struct PendingScanFile {
    pub(super) relative_path: String,
    pub(super) size_bytes: i64,
    pub(super) part_number: Option<i32>,
    pub(super) meta: ExtractedFileMetadata,
    pub(super) source_name: String,
    pub(super) media_info_json: Option<String>,
    pub(super) episode_ids: Vec<i64>,
    pub(super) target_edition: Option<String>,
}

pub(super) fn collect_pruned_files(
    ctx: &TargetScanContext,
    can_prune: bool,
    seen_paths: &HashSet<String>,
    report: &mut TargetScanReport,
) -> (Vec<i64>, BTreeSet<i64>) {
    let mut pruned_ids = Vec::new();
    let mut pruned_ep_ids = BTreeSet::new();
    if !can_prune {
        return (pruned_ids, pruned_ep_ids);
    }
    for existing in &ctx.existing_files {
        if !seen_paths.contains(&existing.relative_path) {
            if let Some(ep_ids) = ctx.file_ep_map.get(&existing.id) {
                pruned_ep_ids.extend(ep_ids.iter().map(|e| e.as_i64()));
            }
            pruned_ids.push(existing.id);
            report.files_pruned += 1;
        }
    }
    (pruned_ids, pruned_ep_ids)
}

pub(super) async fn upsert_target_media_files_in_tx(
    tx: &sea_orm::DatabaseTransaction,
    target_row_id: i64,
    pending_upserts: Vec<PendingScanFile>,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<Vec<i64>, CoreError> {
    let pending_upserts: Vec<PendingScanFile> = pending_upserts
        .into_iter()
        .filter(|p| {
            if p.relative_path.chars().count() > 512 {
                tracing::warn!(
                    target_id = target_row_id,
                    len = p.relative_path.chars().count(),
                    "skipping media_files upsert exceeding VARCHAR(512) relative_path limit"
                );
                false
            } else {
                true
            }
        })
        .collect();
    if pending_upserts.is_empty() {
        return Ok(Vec::new());
    }
    let ep_by_rel: HashMap<String, Vec<i64>> = pending_upserts
        .iter()
        .map(|p| (p.relative_path.clone(), p.episode_ids.clone()))
        .collect();
    let models: Vec<media_files::ActiveModel> = pending_upserts
        .into_iter()
        .map(|p| media_files::ActiveModel {
            version_target_id: Set(target_row_id),
            relative_path: Set(p.relative_path),
            size_bytes: Set(p.size_bytes),
            part_number: Set(p.part_number),
            resolution: Set(clean_opt_len_str(p.meta.resolution, 32)),
            video_codec: Set(clean_opt_len_str(p.meta.video_codec, 32)),
            hdr_format: Set(clean_opt_len_str(p.meta.hdr_format, 32)),
            audio_codec: Set(clean_opt_len_str(p.meta.audio_codec, 32)),
            audio_channels: Set(clean_opt_len_str(p.meta.audio_channels, 16)),
            audio_languages: Set(clean_opt_len_str(p.meta.audio_languages_csv, 255)),
            subtitle_languages: Set(clean_opt_len_str(p.meta.subtitle_languages_csv, 255)),
            release_group: Set(clean_opt_len_str(p.meta.release_group, 64)),
            quality_source: Set(clean_opt_len_str(p.meta.quality_source, 32)),
            quality_tier: Set(clean_opt_len_str(p.meta.quality_tier, 64)),
            custom_format_score: Set(p.meta.custom_format_score),
            edition: Set(clean_opt_len_str(p.meta.edition.or(p.target_edition), 128)),
            original_filename: Set(clean_opt_len_str(Some(p.source_name), 512)),
            revision: Set(clean_opt_len_str(p.meta.revision, 32)),
            media_info_json: Set(p.media_info_json),
            discovered_at: Set(now),
            ..Default::default()
        })
        .collect();

    for chunk in models.chunks(SCAN_DB_BATCH_CHUNK) {
        match media_files::Entity::insert_many(chunk.to_vec())
            .on_conflict(
                OnConflict::columns([
                    media_files::Column::VersionTargetId,
                    media_files::Column::RelativePath,
                ])
                .update_columns([
                    media_files::Column::SizeBytes,
                    media_files::Column::PartNumber,
                    media_files::Column::Resolution,
                    media_files::Column::VideoCodec,
                    media_files::Column::HdrFormat,
                    media_files::Column::AudioCodec,
                    media_files::Column::AudioChannels,
                    media_files::Column::AudioLanguages,
                    media_files::Column::SubtitleLanguages,
                    media_files::Column::ReleaseGroup,
                    media_files::Column::QualitySource,
                    media_files::Column::QualityTier,
                    media_files::Column::CustomFormatScore,
                    media_files::Column::Edition,
                    media_files::Column::OriginalFilename,
                    media_files::Column::Revision,
                    media_files::Column::MediaInfoJson,
                ])
                .to_owned(),
            )
            .exec(tx)
            .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) => return Err(e.into()),
        }
    }

    let all_target_files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(target_row_id))
        .all(tx)
        .await?;
    let mut touched_ids: Vec<i64> = all_target_files
        .iter()
        .filter(|f| ep_by_rel.contains_key(&f.relative_path))
        .map(|f| f.id)
        .collect();
    touched_ids.sort_unstable();
    touched_ids.dedup();
    for chunk in touched_ids.chunks(SCAN_DB_BATCH_CHUNK) {
        media_file_episodes::Entity::delete_many()
            .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    let mut join_models: Vec<media_file_episodes::ActiveModel> = Vec::new();
    for f in &all_target_files {
        if let Some(ep_ids) = ep_by_rel.get(&f.relative_path) {
            for &eid in ep_ids {
                join_models.push(media_file_episodes::ActiveModel {
                    media_file_id: Set(f.id),
                    episode_id: Set(eid),
                });
            }
        }
    }
    for chunk in join_models.chunks(SCAN_DB_BATCH_CHUNK) {
        media_file_episodes::Entity::insert_many(chunk.to_vec())
            .exec(tx)
            .await?;
    }
    Ok(touched_ids)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn prune_target_media_files_in_tx(
    tx: &sea_orm::DatabaseTransaction,
    target_row: &version_targets::Model,
    media_item_type: &str,
    pruned_ids: Vec<i64>,
    pruned_ep_ids: BTreeSet<i64>,
    unmonitor_deleted: bool,
    now: chrono::DateTime<chrono::FixedOffset>,
    file_hooks: &[std::sync::Arc<dyn crate::hooks::FileLifecycleHook>],
) -> Result<Vec<crate::events::DomainEvent>, CoreError> {
    let mut hook_events = Vec::new();
    for &pid in &pruned_ids {
        for hook in file_hooks {
            hook_events.extend(
                hook.before_file_deleted_tx(tx, marquee_domain::MediaFileId::new(pid))
                    .await?,
            );
        }
    }
    for chunk in pruned_ids.chunks(SCAN_DB_BATCH_CHUNK) {
        media_files::Entity::delete_many()
            .filter(media_files::Column::Id.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    if !unmonitor_deleted {
        return Ok(hook_events);
    }

    let remaining_files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(target_row.id))
        .all(tx)
        .await?;
    if media_item_type == "movie" {
        if remaining_files.is_empty() && target_row.monitored {
            let mut active: version_targets::ActiveModel = target_row.clone().into();
            active.monitored = Set(false);
            active.updated_at = Set(now);
            active.update(tx).await?;
        }
        return Ok(hook_events);
    }

    if pruned_ep_ids.is_empty() {
        return Ok(hook_events);
    }

    let remaining_ids: Vec<i64> = remaining_files.iter().map(|f| f.id).collect();
    let still_covered: HashSet<i64> = if remaining_ids.is_empty() {
        HashSet::new()
    } else {
        let mut covered = HashSet::new();
        for chunk in remaining_ids.chunks(SCAN_DB_BATCH_CHUNK) {
            let rows = media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                .all(tx)
                .await?;
            covered.extend(rows.into_iter().map(|j| j.episode_id));
        }
        covered
    };
    let to_unmonitor: Vec<i64> = pruned_ep_ids
        .into_iter()
        .filter(|eid| !still_covered.contains(eid))
        .collect();
    for chunk in to_unmonitor.chunks(SCAN_DB_BATCH_CHUNK) {
        version_target_episodes::Entity::update_many()
            .col_expr(
                version_target_episodes::Column::Monitored,
                Expr::value(false),
            )
            .filter(version_target_episodes::Column::VersionTargetId.eq(target_row.id))
            .filter(version_target_episodes::Column::EpisodeId.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    Ok(hook_events)
}

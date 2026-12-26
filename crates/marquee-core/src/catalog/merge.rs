//! Transactional media item merge (`merge_media_items_in_tx`) used during TMDB rematch/dedup.
//!
//! Owns moving `version_targets`, disambiguating target labels, re-pointing acquisition/history/alias
//! rows, recomputing rollups, and invoking `TargetLifecycleHook` when merging duplicate items.
//! Does *not* own external metadata fetching (`catalog::refresh`) or standalone target CRUD (`targets/`).
//! Invariants: executes atomically inside caller's write TX and rejects cross-media-type merges.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_db::entities::{
    activity_history, collection_parts, download_blocklist, episodes, media_aliases,
    media_file_episodes, media_files, media_items, pending_delayed_grabs, tracked_downloads,
    version_target_episodes, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups_with_options,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{MediaItemId, MediaType, MonitorPreset, QualityProfileId, VersionTargetId};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use super::evaluate_monitor_preset;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::hooks::TargetLifecycleHook;
use crate::quality::load_compiled_ruleset_from_db;

const MAX_TARGET_LABEL_CHARS: usize = 64;

fn format_merged_resolution_label(resolution: Option<&str>) -> Option<&'static str> {
    let res = resolution?.trim().to_ascii_lowercase();
    match res.as_str() {
        "2160p" | "4k" | "uhd" => Some("4K"),
        "1080p" => Some("1080p"),
        "720p" => Some("720p"),
        "576p" | "480p" | "sd" => Some("SD"),
        _ => None,
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    raw.trim().chars().take(max_chars).collect()
}

fn pick_merged_target_label(
    target: &version_targets::Model,
    used_labels: &mut HashSet<String>,
) -> String {
    let current = truncate_chars(&target.label, MAX_TARGET_LABEL_CHARS);
    if !current.is_empty() && used_labels.insert(current.to_ascii_lowercase()) {
        return current;
    }

    let clean_edition = target
        .edition
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let res_label = format_merged_resolution_label(target.best_resolution.as_deref());

    let mut candidates: Vec<String> = Vec::new();
    if let Some(ed) = clean_edition {
        candidates.push(truncate_chars(ed, MAX_TARGET_LABEL_CHARS));
        if let Some(rl) = res_label {
            candidates.push(truncate_chars(&format!("{ed} {rl}"), MAX_TARGET_LABEL_CHARS));
        }
    }
    if let Some(rl) = res_label {
        candidates.push(rl.to_string());
    }

    for candidate in candidates {
        if !candidate.is_empty() && used_labels.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }

    let base_raw = clean_edition
        .or(res_label)
        .or_else(|| (!current.is_empty()).then_some(current.as_str()))
        .unwrap_or("Default");
    let base = truncate_chars(base_raw, 56);
    for idx in 2..=999 {
        let candidate = format!("{base} #{idx}");
        if used_labels.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }

    let fallback = truncate_chars(&format!("Version #{}", target.id), MAX_TARGET_LABEL_CHARS);
    used_labels.insert(fallback.to_ascii_lowercase());
    fallback
}

/// Atomically merges `source_id` into `dest_id`:
/// - Moves every `version_targets` row (and its attached `media_files` / tags) from `source_id`
///   onto `dest_id`, disambiguating labels when `(library_id, dest_id, label)` would collide.
/// - For Series/Anime targets, clears stale episode links from `source_id` and seeds
///   `version_target_episodes` for `dest_id`'s episodes.
/// - Re-points `tracked_downloads`, `activity_history`, `download_blocklist`,
///   `pending_delayed_grabs`, and manual `media_aliases` to `dest_id`.
/// - Deletes `source_id` and recomputes rollups / file scores for moved targets.
pub(super) async fn merge_media_items_in_tx(
    tx: &DatabaseTransaction,
    source_id: MediaItemId,
    dest_id: MediaItemId,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    target_hooks: &[Arc<dyn TargetLifecycleHook>],
) -> Result<(Vec<VersionTargetId>, Vec<DomainEvent>), CoreError> {
    if source_id == dest_id {
        return Ok((Vec::new(), Vec::new()));
    }
    let now = now_utc.fixed_offset();

    // Sort lock keys ascending to prevent deadlocks on concurrent opposing merges.
    let (lo, hi) = if source_id.as_i64() <= dest_id.as_i64() {
        (source_id.as_i64(), dest_id.as_i64())
    } else {
        (dest_id.as_i64(), source_id.as_i64())
    };
    let k_lo = format!("catalog:media:{lo}");
    let k_hi = format!("catalog:media:{hi}");
    marquee_db::acquire_tx_advisory_locks(tx, &[&k_lo, &k_hi]).await?;

    let source_item = media_items::Entity::find_by_id(source_id.as_i64())
        .one(tx)
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("Media item {source_id} not found")))?;
    let dest_item = media_items::Entity::find_by_id(dest_id.as_i64())
        .one(tx)
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("Media item {dest_id} not found")))?;

    let source_is_movie = source_item.media_type == MediaType::Movie.as_str();
    let dest_is_movie = dest_item.media_type == MediaType::Movie.as_str();
    if source_is_movie != dest_is_movie {
        return Err(CoreError::Conflict(format!(
            "Cannot merge '{}' media item into '{}' media item",
            source_item.media_type, dest_item.media_type
        )));
    }

    let source_targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(source_id.as_i64()))
        .order_by_asc(version_targets::Column::Id)
        .all(tx)
        .await?;
    if !source_targets.is_empty() && source_item.media_type != dest_item.media_type {
        return Err(CoreError::Conflict(format!(
            "Cannot merge '{}' media item with targets into '{}' media item",
            source_item.media_type, dest_item.media_type
        )));
    }
    let dest_targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(dest_id.as_i64()))
        .all(tx)
        .await?;

    let mut used_labels_by_lib: HashMap<i64, HashSet<String>> = HashMap::new();
    for dt in &dest_targets {
        used_labels_by_lib
            .entry(dt.library_id)
            .or_default()
            .insert(dt.label.to_ascii_lowercase());
    }

    let dest_episodes = if dest_is_movie {
        Vec::new()
    } else {
        episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(dest_id.as_i64()))
            .all(tx)
            .await?
    };
    let latest_season = dest_episodes
        .iter()
        .map(|e| e.season_number)
        .filter(|&s| s > 0)
        .max();

    let mut moved_targets: Vec<(VersionTargetId, Option<i64>)> =
        Vec::with_capacity(source_targets.len());

    for src_target in source_targets {
        let target_id = src_target.id;
        let quality_profile_id = src_target.quality_profile_id;
        let target_monitored = src_target.monitored;
        let monitor_preset =
            MonitorPreset::from_str(&src_target.monitor_preset).unwrap_or(MonitorPreset::All);
        let new_label = pick_merged_target_label(
            &src_target,
            used_labels_by_lib.entry(src_target.library_id).or_default(),
        );

        let mut am: version_targets::ActiveModel = src_target.into();
        am.media_item_id = Set(dest_id.as_i64());
        am.label = Set(new_label);
        am.updated_at = Set(now);
        am.update(tx).await?;

        if !dest_is_movie {
            version_target_episodes::Entity::delete_many()
                .filter(version_target_episodes::Column::VersionTargetId.eq(target_id))
                .exec(tx)
                .await?;

            let file_ids: Vec<i64> = media_files::Entity::find()
                .select_only()
                .column(media_files::Column::Id)
                .filter(media_files::Column::VersionTargetId.eq(target_id))
                .into_tuple()
                .all(tx)
                .await?;
            for chunk in file_ids.chunks(400) {
                media_file_episodes::Entity::delete_many()
                    .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                    .exec(tx)
                    .await?;
            }

            if !dest_episodes.is_empty() {
                let vte_models: Vec<version_target_episodes::ActiveModel> = dest_episodes
                    .iter()
                    .map(|ep| {
                        let ep_mon = target_monitored
                            && evaluate_monitor_preset(
                                monitor_preset,
                                ep.season_number,
                                ep.episode_number,
                                ep.air_date.as_deref(),
                                ep.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
                                false,
                                latest_season,
                                now_utc,
                            );
                        version_target_episodes::ActiveModel {
                            version_target_id: Set(target_id),
                            episode_id: Set(ep.id),
                            monitored: Set(ep_mon),
                            has_file: Set(false),
                            cutoff_met: Set(false),
                        }
                    })
                    .collect();
                // 5 columns per row => 150 rows keeps SQLite bind params <= 750.
                for chunk in vte_models.chunks(150) {
                    version_target_episodes::Entity::insert_many(chunk.to_vec())
                        .exec(tx)
                        .await?;
                }
            }
        }

        moved_targets.push((VersionTargetId::new(target_id), quality_profile_id));
    }

    // Re-point auxiliary references before deleting the duplicate source item.
    tracked_downloads::Entity::update_many()
        .col_expr(
            tracked_downloads::Column::MediaItemId,
            Expr::value(Some(dest_id.as_i64())),
        )
        .filter(tracked_downloads::Column::MediaItemId.eq(source_id.as_i64()))
        .exec(tx)
        .await?;

    activity_history::Entity::update_many()
        .col_expr(
            activity_history::Column::MediaItemId,
            Expr::value(Some(dest_id.as_i64())),
        )
        .filter(activity_history::Column::MediaItemId.eq(source_id.as_i64()))
        .exec(tx)
        .await?;

    download_blocklist::Entity::update_many()
        .col_expr(
            download_blocklist::Column::MediaItemId,
            Expr::value(Some(dest_id.as_i64())),
        )
        .filter(download_blocklist::Column::MediaItemId.eq(source_id.as_i64()))
        .exec(tx)
        .await?;

    pending_delayed_grabs::Entity::update_many()
        .col_expr(
            pending_delayed_grabs::Column::MediaItemId,
            Expr::value(dest_id.as_i64()),
        )
        .filter(pending_delayed_grabs::Column::MediaItemId.eq(source_id.as_i64()))
        .exec(tx)
        .await?;

    collection_parts::Entity::update_many()
        .col_expr(
            collection_parts::Column::MediaItemId,
            Expr::value(Option::<i64>::None),
        )
        .filter(collection_parts::Column::MediaItemId.eq(source_id.as_i64()))
        .exec(tx)
        .await?;

    // Preserve any user-authored manual aliases from the source item.
    let manual_aliases = media_aliases::Entity::find()
        .filter(media_aliases::Column::MediaItemId.eq(source_id.as_i64()))
        .filter(media_aliases::Column::Source.eq("manual"))
        .all(tx)
        .await?;
    if !manual_aliases.is_empty() {
        let copies: Vec<media_aliases::ActiveModel> = manual_aliases
            .into_iter()
            .map(|a| media_aliases::ActiveModel {
                media_item_id: Set(dest_id.as_i64()),
                alias: Set(a.alias),
                normalized_alias: Set(a.normalized_alias),
                language: Set(a.language),
                source: Set(a.source),
                ..Default::default()
            })
            .collect();
        // 5 columns per row => 180 rows keeps SQLite bind params <= 900.
        for chunk in copies.chunks(180) {
            match media_aliases::Entity::insert_many(chunk.to_vec())
                .on_conflict(
                    OnConflict::columns([
                        media_aliases::Column::MediaItemId,
                        media_aliases::Column::NormalizedAlias,
                        media_aliases::Column::Source,
                    ])
                    .do_nothing()
                    .to_owned(),
                )
                .exec(tx)
                .await
            {
                Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    let mut hook_events: Vec<DomainEvent> = Vec::new();
    for hook in target_hooks {
        hook_events.extend(hook.on_media_merged_tx(tx, source_id, dest_id).await?);
    }

    // Remove the now-empty source media item (cascades remaining child metadata rows).
    media_items::Entity::delete_by_id(source_id.as_i64())
        .exec(tx)
        .await?;

    // Touch destination item's updated_at timestamp.
    let mut dest_am: media_items::ActiveModel = dest_item.into();
    dest_am.updated_at = Set(now);
    dest_am.update(tx).await?;

    // Recompute rollups & rescore files for moved targets under the destination item's metadata.
    if !moved_targets.is_empty() {
        let ruleset = if let Some(rs) = preloaded_ruleset {
            Some(rs)
        } else if moved_targets.iter().any(|(_, pid)| pid.is_some()) {
            Some(Arc::new(load_compiled_ruleset_from_db(tx).await?))
        } else {
            None
        };
        let mut profiles_cache: HashMap<i64, Option<QualityProfile>> = HashMap::new();
        for &(tid, pid_opt) in &moved_targets {
            let profile_opt = if let Some(pid) = pid_opt {
                if let Some(cached) = profiles_cache.get(&pid) {
                    cached.as_ref()
                } else {
                    let loaded =
                        load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid)).await?;
                    profiles_cache.insert(pid, loaded);
                    profiles_cache.get(&pid).and_then(|o| o.as_ref())
                }
            } else {
                None
            };
            recompute_target_rollups_with_options(
                tx,
                tid,
                profile_opt,
                ruleset.as_deref(),
                true,
            )
            .await?;
        }
    }

    Ok((moved_targets.into_iter().map(|(tid, _)| tid).collect(), hook_events))
}

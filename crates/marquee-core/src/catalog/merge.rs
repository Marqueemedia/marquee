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
    active_download_claims, activity_history, activity_history_episodes, collection_parts,
    download_blocklist, download_blocklist_episodes, episodes, media_aliases,
    media_file_episodes, media_files, media_items, pending_delayed_grab_episodes,
    pending_delayed_grabs, tracked_download_episodes, tracked_downloads, version_target_episodes,
    version_targets,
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

    // Sort lock keys ascending to prevent deadlocks on concurrent opposing merges and
    // concurrent metadata refreshes / artwork backfills.
    let (lo, hi) = if source_id.as_i64() <= dest_id.as_i64() {
        (source_id.as_i64(), dest_id.as_i64())
    } else {
        (dest_id.as_i64(), source_id.as_i64())
    };
    let k_lo = format!("catalog:media:{lo}");
    let k_hi = format!("catalog:media:{hi}");
    let a_lo = crate::artwork::media_artwork_lock_key(lo);
    let a_hi = crate::artwork::media_artwork_lock_key(hi);
    marquee_db::acquire_tx_advisory_locks(
        tx,
        &[k_lo.as_str(), k_hi.as_str(), a_lo.as_str(), a_hi.as_str()],
    )
    .await?;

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

    // Canonical PG lock order: lock all affected `version_targets` across both items in
    // ascending ID order FOR UPDATE before moving targets or invoking sidecar hooks.
    use marquee_db::PgLockExt;
    let all_locked_targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.is_in([source_id.as_i64(), dest_id.as_i64()]))
        .order_by_asc(version_targets::Column::Id)
        .lock_exclusive_pg(tx)
        .all(tx)
        .await?;
    let (source_targets, dest_targets): (Vec<_>, Vec<_>) = all_locked_targets
        .into_iter()
        .partition(|t| t.media_item_id == source_id.as_i64());
    if !source_targets.is_empty() && source_item.media_type != dest_item.media_type {
        return Err(CoreError::Conflict(format!(
            "Cannot merge '{}' media item with targets into '{}' media item",
            source_item.media_type, dest_item.media_type
        )));
    }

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

    // Remap acquisition episode links and claims before deleting source_id cascades its episodes.
    if !dest_is_movie {
        let source_episodes = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(source_id.as_i64()))
            .all(tx)
            .await?;
        let source_ep_ids: Vec<i64> = source_episodes.iter().map(|e| e.id).collect();
        if !source_ep_ids.is_empty() {
            let dest_ep_by_se: HashMap<(i32, i32), i64> = dest_episodes
                .iter()
                .map(|e| ((e.season_number, e.episode_number), e.id))
                .collect();
            let ep_remap: HashMap<i64, i64> = source_episodes
                .iter()
                .filter_map(|se| {
                    dest_ep_by_se
                        .get(&(se.season_number, se.episode_number))
                        .map(|&de_id| (se.id, de_id))
                })
                .collect();

            // 1. Remap activity_history.episode_id (unmapped -> NULL).
            for chunk in source_ep_ids.chunks(400) {
                let hist_rows = activity_history::Entity::find()
                    .filter(activity_history::Column::EpisodeId.is_in(chunk.to_vec()))
                    .all(tx)
                    .await?;
                for h in hist_rows {
                    let mapped = h.episode_id.and_then(|eid| ep_remap.get(&eid).copied());
                    let mut am: activity_history::ActiveModel = h.into();
                    am.episode_id = Set(mapped);
                    am.update(tx).await?;
                }
            }

            // 2. Remap activity_history_episodes, download_blocklist_episodes,
            //    tracked_download_episodes, and pending_delayed_grab_episodes.
            for chunk in source_ep_ids.chunks(400) {
                let c = chunk.to_vec();
                let ahe = activity_history_episodes::Entity::find()
                    .filter(activity_history_episodes::Column::EpisodeId.is_in(c.clone()))
                    .all(tx)
                    .await?;
                if !ahe.is_empty() {
                    let new_rows: Vec<activity_history_episodes::ActiveModel> = ahe
                        .iter()
                        .filter_map(|r| {
                            ep_remap.get(&r.episode_id).map(|&de| {
                                activity_history_episodes::ActiveModel {
                                    activity_history_id: Set(r.activity_history_id),
                                    episode_id: Set(de),
                                }
                            })
                        })
                        .collect();
                    for ins_chunk in new_rows.chunks(400) {
                        match activity_history_episodes::Entity::insert_many(ins_chunk.to_vec())
                            .on_conflict(
                                OnConflict::columns([
                                    activity_history_episodes::Column::ActivityHistoryId,
                                    activity_history_episodes::Column::EpisodeId,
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
                    activity_history_episodes::Entity::delete_many()
                        .filter(activity_history_episodes::Column::EpisodeId.is_in(c.clone()))
                        .exec(tx)
                        .await?;
                }

                let dbe = download_blocklist_episodes::Entity::find()
                    .filter(download_blocklist_episodes::Column::EpisodeId.is_in(c.clone()))
                    .all(tx)
                    .await?;
                if !dbe.is_empty() {
                    let new_rows: Vec<download_blocklist_episodes::ActiveModel> = dbe
                        .iter()
                        .filter_map(|r| {
                            ep_remap.get(&r.episode_id).map(|&de| {
                                download_blocklist_episodes::ActiveModel {
                                    blocklist_id: Set(r.blocklist_id),
                                    episode_id: Set(de),
                                }
                            })
                        })
                        .collect();
                    for ins_chunk in new_rows.chunks(400) {
                        match download_blocklist_episodes::Entity::insert_many(ins_chunk.to_vec())
                            .on_conflict(
                                OnConflict::columns([
                                    download_blocklist_episodes::Column::BlocklistId,
                                    download_blocklist_episodes::Column::EpisodeId,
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
                    download_blocklist_episodes::Entity::delete_many()
                        .filter(download_blocklist_episodes::Column::EpisodeId.is_in(c.clone()))
                        .exec(tx)
                        .await?;
                }

                let tde = tracked_download_episodes::Entity::find()
                    .filter(tracked_download_episodes::Column::EpisodeId.is_in(c.clone()))
                    .all(tx)
                    .await?;
                if !tde.is_empty() {
                    let new_rows: Vec<tracked_download_episodes::ActiveModel> = tde
                        .iter()
                        .filter_map(|r| {
                            ep_remap.get(&r.episode_id).map(|&de| {
                                tracked_download_episodes::ActiveModel {
                                    tracked_download_id: Set(r.tracked_download_id),
                                    episode_id: Set(de),
                                }
                            })
                        })
                        .collect();
                    for ins_chunk in new_rows.chunks(400) {
                        match tracked_download_episodes::Entity::insert_many(ins_chunk.to_vec())
                            .on_conflict(
                                OnConflict::columns([
                                    tracked_download_episodes::Column::TrackedDownloadId,
                                    tracked_download_episodes::Column::EpisodeId,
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
                    tracked_download_episodes::Entity::delete_many()
                        .filter(tracked_download_episodes::Column::EpisodeId.is_in(c.clone()))
                        .exec(tx)
                        .await?;
                }

                let pge = pending_delayed_grab_episodes::Entity::find()
                    .filter(pending_delayed_grab_episodes::Column::EpisodeId.is_in(c.clone()))
                    .all(tx)
                    .await?;
                if !pge.is_empty() {
                    let new_rows: Vec<pending_delayed_grab_episodes::ActiveModel> = pge
                        .iter()
                        .filter_map(|r| {
                            ep_remap.get(&r.episode_id).map(|&de| {
                                pending_delayed_grab_episodes::ActiveModel {
                                    pending_grab_id: Set(r.pending_grab_id),
                                    episode_id: Set(de),
                                }
                            })
                        })
                        .collect();
                    for ins_chunk in new_rows.chunks(400) {
                        match pending_delayed_grab_episodes::Entity::insert_many(ins_chunk.to_vec())
                            .on_conflict(
                                OnConflict::columns([
                                    pending_delayed_grab_episodes::Column::PendingGrabId,
                                    pending_delayed_grab_episodes::Column::EpisodeId,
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
                    pending_delayed_grab_episodes::Entity::delete_many()
                        .filter(pending_delayed_grab_episodes::Column::EpisodeId.is_in(c))
                        .exec(tx)
                        .await?;
                }
            }

            // 3. Cancel any pending delayed grab on dest_id that lost all episode links
            //    so empty-episode wildcard holds never block the merged series.
            let moved_pending = pending_delayed_grabs::Entity::find()
                .filter(pending_delayed_grabs::Column::MediaItemId.eq(dest_id.as_i64()))
                .filter(pending_delayed_grabs::Column::State.eq("pending"))
                .all(tx)
                .await?;
            if !moved_pending.is_empty() {
                let pending_ids: Vec<i64> = moved_pending.iter().map(|p| p.id).collect();
                let mut has_eps: HashSet<i64> = HashSet::new();
                for chunk in pending_ids.chunks(400) {
                    let pids: Vec<i64> = pending_delayed_grab_episodes::Entity::find()
                        .select_only()
                        .column(pending_delayed_grab_episodes::Column::PendingGrabId)
                        .filter(
                            pending_delayed_grab_episodes::Column::PendingGrabId
                                .is_in(chunk.to_vec()),
                        )
                        .into_tuple()
                        .all(tx)
                        .await?;
                    has_eps.extend(pids);
                }
                let orphaned_ids: Vec<i64> = pending_ids
                    .into_iter()
                    .filter(|id| !has_eps.contains(id))
                    .collect();
                for chunk in orphaned_ids.chunks(400) {
                    pending_delayed_grabs::Entity::update_many()
                        .col_expr(
                            pending_delayed_grabs::Column::State,
                            Expr::value("cancelled"),
                        )
                        .col_expr(
                            pending_delayed_grabs::Column::Reason,
                            Expr::value("Cancelled during catalog merge: source episodes unmapped"),
                        )
                        .col_expr(pending_delayed_grabs::Column::UpdatedAt, Expr::value(now))
                        .filter(pending_delayed_grabs::Column::Id.is_in(chunk.to_vec()))
                        .exec(tx)
                        .await?;
                }
            }

            // 4. Remap active_download_claims keys ("target:{tid}:ep:{old_eid}") for moved targets.
            let moved_tids: Vec<i64> = moved_targets.iter().map(|(tid, _)| tid.as_i64()).collect();
            if !moved_tids.is_empty() {
                let mut td_ids: Vec<i64> = Vec::new();
                for chunk in moved_tids.chunks(400) {
                    let rows: Vec<i64> = tracked_downloads::Entity::find()
                        .select_only()
                        .column(tracked_downloads::Column::Id)
                        .filter(tracked_downloads::Column::VersionTargetId.is_in(chunk.to_vec()))
                        .into_tuple()
                        .all(tx)
                        .await?;
                    td_ids.extend(rows);
                }
                let source_ep_set: HashSet<i64> = source_ep_ids.into_iter().collect();
                for chunk in td_ids.chunks(400) {
                    let claims = active_download_claims::Entity::find()
                        .filter(
                            active_download_claims::Column::TrackedDownloadId
                                .is_in(chunk.to_vec()),
                        )
                        .all(tx)
                        .await?;
                    for claim in claims {
                        if let Some((prefix, eid_str)) = claim.claim_key.rsplit_once(":ep:")
                            && let Ok(old_eid) = eid_str.parse::<i64>()
                            && source_ep_set.contains(&old_eid)
                        {
                            let mapped = ep_remap.get(&old_eid).copied();
                            let old_key = claim.claim_key.clone();
                            let td_id = claim.tracked_download_id;
                            let created_at = claim.created_at;
                            active_download_claims::Entity::delete_by_id(old_key)
                                .exec(tx)
                                .await?;
                            if let Some(new_eid) = mapped {
                                let new_key = format!("{prefix}:ep:{new_eid}");
                                match active_download_claims::Entity::insert(
                                    active_download_claims::ActiveModel {
                                        claim_key: Set(new_key),
                                        tracked_download_id: Set(td_id),
                                        created_at: Set(created_at),
                                    },
                                )
                                .on_conflict(
                                    OnConflict::column(active_download_claims::Column::ClaimKey)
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
                    }
                }
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_db::entities::{
        libraries, pending_delayed_grab_episodes, root_folders, seasons,
    };

    #[tokio::test]
    async fn merge_series_remaps_episode_links_claims_and_cancels_unmapped_holds() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("merge_series.db").display()
        );
        let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();

        let (
            src_id,
            dst_id,
            dst_ep1_id,
            hist_mapped_id,
            hist_unmapped_id,
            bl_id,
            td_id,
            pg_mapped_id,
            pg_unmapped_id,
            target_id,
        ) = db
            .write_tx(|tx| {
                Box::pin(async move {
                    let lib = libraries::ActiveModel {
                        name: Set("TV".to_string()),
                        media_type: Set("series".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set("/tv".to_string()),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let src = media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("Src Show".to_string()),
                        sort_title: Set("src show".to_string()),
                        status: Set("continuing".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let dst = media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("Dst Show".to_string()),
                        sort_title: Set("dst show".to_string()),
                        status: Set("continuing".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let src_s1 = seasons::ActiveModel {
                        media_item_id: Set(src.id),
                        season_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let dst_s1 = seasons::ActiveModel {
                        media_item_id: Set(dst.id),
                        season_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let src_ep1 = episodes::ActiveModel {
                        media_item_id: Set(src.id),
                        season_id: Set(src_s1.id),
                        season_number: Set(1),
                        episode_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let src_ep2 = episodes::ActiveModel {
                        media_item_id: Set(src.id),
                        season_id: Set(src_s1.id),
                        season_number: Set(1),
                        episode_number: Set(2),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let dst_ep1 = episodes::ActiveModel {
                        media_item_id: Set(dst.id),
                        season_id: Set(dst_s1.id),
                        season_number: Set(1),
                        episode_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let vt = version_targets::ActiveModel {
                        media_item_id: Set(src.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("Show".to_string()),
                        monitored: Set(true),
                        monitor_preset: Set("all".to_string()),
                        monitor_new_items: Set("all".to_string()),
                        minimum_availability: Set("released".to_string()),
                        use_season_folders: Set(true),
                        source_kind: Set("manual".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(src.id)),
                        version_target_id: Set(Some(vt.id)),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Show.S01E01".to_string()),
                        state: Set("downloading".to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    tracked_download_episodes::ActiveModel {
                        tracked_download_id: Set(td.id),
                        episode_id: Set(src_ep1.id),
                    }
                    .insert(tx)
                    .await?;
                    active_download_claims::ActiveModel {
                        claim_key: Set(format!("target:{}:ep:{}", vt.id, src_ep1.id)),
                        tracked_download_id: Set(td.id),
                        created_at: Set(now),
                    }
                    .insert(tx)
                    .await?;
                    active_download_claims::ActiveModel {
                        claim_key: Set(format!("target:{}:ep:{}", vt.id, src_ep2.id)),
                        tracked_download_id: Set(td.id),
                        created_at: Set(now),
                    }
                    .insert(tx)
                    .await?;
                    let hist_mapped = activity_history::ActiveModel {
                        event_type: Set("grabbed".to_string()),
                        media_item_id: Set(Some(src.id)),
                        version_target_id: Set(Some(vt.id)),
                        episode_id: Set(Some(src_ep1.id)),
                        source_title: Set("Show.S01E01".to_string()),
                        details_json: Set("{}".to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    activity_history_episodes::ActiveModel {
                        activity_history_id: Set(hist_mapped.id),
                        episode_id: Set(src_ep1.id),
                    }
                    .insert(tx)
                    .await?;
                    let hist_unmapped = activity_history::ActiveModel {
                        event_type: Set("grabbed".to_string()),
                        media_item_id: Set(Some(src.id)),
                        version_target_id: Set(Some(vt.id)),
                        episode_id: Set(Some(src_ep2.id)),
                        source_title: Set("Show.S01E02".to_string()),
                        details_json: Set("{}".to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let bl = download_blocklist::ActiveModel {
                        media_item_id: Set(Some(src.id)),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Bad.S01E01".to_string()),
                        reason: Set("bad".to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    download_blocklist_episodes::ActiveModel {
                        blocklist_id: Set(bl.id),
                        episode_id: Set(src_ep1.id),
                    }
                    .insert(tx)
                    .await?;
                    let pg_mapped = pending_delayed_grabs::ActiveModel {
                        media_item_id: Set(src.id),
                        version_target_id: Set(vt.id),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Hold.S01E01".to_string()),
                        download_url_enc: Set("enc".to_string()),
                        reason: Set("delay".to_string()),
                        published_at: Set(now),
                        grab_after_at: Set(now),
                        state: Set("pending".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    pending_delayed_grab_episodes::ActiveModel {
                        pending_grab_id: Set(pg_mapped.id),
                        episode_id: Set(src_ep1.id),
                    }
                    .insert(tx)
                    .await?;
                    let pg_unmapped = pending_delayed_grabs::ActiveModel {
                        media_item_id: Set(src.id),
                        version_target_id: Set(vt.id),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Hold.S01E02".to_string()),
                        download_url_enc: Set("enc".to_string()),
                        reason: Set("delay".to_string()),
                        published_at: Set(now),
                        grab_after_at: Set(now),
                        state: Set("pending".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    pending_delayed_grab_episodes::ActiveModel {
                        pending_grab_id: Set(pg_unmapped.id),
                        episode_id: Set(src_ep2.id),
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>((
                        src.id,
                        dst.id,
                        dst_ep1.id,
                        hist_mapped.id,
                        hist_unmapped.id,
                        bl.id,
                        td.id,
                        pg_mapped.id,
                        pg_unmapped.id,
                        vt.id,
                    ))
                })
            })
            .await
            .unwrap();

        db.write_tx(|tx| {
            Box::pin(async move {
                merge_media_items_in_tx(
                    tx,
                    MediaItemId::new(src_id),
                    MediaItemId::new(dst_id),
                    None,
                    now_utc,
                    &[],
                )
                .await
            })
        })
        .await
        .unwrap();

        let conn = db.read().conn();
        assert_eq!(
            activity_history::Entity::find_by_id(hist_mapped_id)
                .one(conn)
                .await
                .unwrap()
                .unwrap()
                .episode_id,
            Some(dst_ep1_id)
        );
        assert_eq!(
            activity_history::Entity::find_by_id(hist_unmapped_id)
                .one(conn)
                .await
                .unwrap()
                .unwrap()
                .episode_id,
            None
        );
        assert_eq!(
            activity_history_episodes::Entity::find()
                .filter(activity_history_episodes::Column::ActivityHistoryId.eq(hist_mapped_id))
                .all(conn)
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.episode_id)
                .collect::<Vec<_>>(),
            vec![dst_ep1_id]
        );
        assert_eq!(
            download_blocklist_episodes::Entity::find()
                .filter(download_blocklist_episodes::Column::BlocklistId.eq(bl_id))
                .all(conn)
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.episode_id)
                .collect::<Vec<_>>(),
            vec![dst_ep1_id]
        );
        assert_eq!(
            tracked_download_episodes::Entity::find()
                .filter(tracked_download_episodes::Column::TrackedDownloadId.eq(td_id))
                .all(conn)
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.episode_id)
                .collect::<Vec<_>>(),
            vec![dst_ep1_id]
        );
        assert_eq!(
            active_download_claims::Entity::find()
                .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
                .all(conn)
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.claim_key)
                .collect::<Vec<_>>(),
            vec![format!("target:{target_id}:ep:{dst_ep1_id}")]
        );
        let pg_m = pending_delayed_grabs::Entity::find_by_id(pg_mapped_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pg_m.state, "pending");
        assert_eq!(
            pending_delayed_grab_episodes::Entity::find()
                .filter(pending_delayed_grab_episodes::Column::PendingGrabId.eq(pg_mapped_id))
                .all(conn)
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.episode_id)
                .collect::<Vec<_>>(),
            vec![dst_ep1_id]
        );
        let pg_u = pending_delayed_grabs::Entity::find_by_id(pg_unmapped_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pg_u.state, "cancelled");
    }
}

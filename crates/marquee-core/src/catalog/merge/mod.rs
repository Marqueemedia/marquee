//! Transactional media item merge (`merge_media_items_in_tx`) used during rematch/dedup.
//!
//! Owns advisory/row locking, active-download guards, `version_targets` relocation and label
//! disambiguation, auxiliary re-pointing, lifecycle hook dispatch, `source_id` deletion, and
//! rollup recomputation. Delegates episode/claim remapping to [`episodes`].
//! Does *not* own external metadata fetching (`catalog::refresh`) or target CRUD (`targets/`).
//! Invariants: canonical PG lock order (`catalog:media` + artwork + season artwork advisory locks
//! -> `version_targets` -> `tracked_downloads` -> `pending_delayed_grabs` -> `active_download_claims`);
//! rejects cross-media-type merges and active `importing`/`relocating` downloads.

mod episodes;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    activity_history, collection_parts, download_blocklist, episodes as episodes_entity,
    media_aliases, media_external_ids, media_items, pending_delayed_grabs, seasons,
    tracked_downloads, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups_with_options,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    ExternalIdProvider, MediaItemId, MediaType, MonitorPreset, QualityProfileId, VersionTargetId,
};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};

use self::episodes::{remap_source_episode_references_tx, reseed_target_episodes_for_dest_tx};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::hooks::TargetLifecycleHook;
use crate::quality::load_compiled_ruleset_from_db;

const MAX_TARGET_LABEL_CHARS: usize = 64;
const ACTIVE_DOWNLOAD_STATES: [&str; 2] = ["importing", "relocating"];
const MERGE_BATCH_CHUNK_SIZE: usize = 400;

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

/// Deduplicate `DomainEvent::RequestUpdated` events, keeping the *last* status per `request_id`.
fn dedup_request_events(events: Vec<DomainEvent>) -> Vec<DomainEvent> {
    let mut last_idx_by_req: HashMap<marquee_domain::MediaRequestId, usize> = HashMap::new();
    for (idx, ev) in events.iter().enumerate() {
        if let DomainEvent::RequestUpdated { request_id, .. } = ev {
            last_idx_by_req.insert(*request_id, idx);
        }
    }
    events
        .into_iter()
        .enumerate()
        .filter(|(idx, ev)| match ev {
            DomainEvent::RequestUpdated { request_id, .. } => {
                last_idx_by_req.get(request_id) == Some(idx)
            }
            _ => true,
        })
        .map(|(_, ev)| ev)
        .collect()
}

/// Atomically merges `source_id` into `dest_id` unconditionally.
#[cfg(test)]
pub(super) async fn merge_media_items_in_tx(
    tx: &DatabaseTransaction,
    source_id: MediaItemId,
    dest_id: MediaItemId,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    target_hooks: &[Arc<dyn TargetLifecycleHook>],
) -> Result<(Vec<VersionTargetId>, Vec<DomainEvent>), CoreError> {
    Ok(merge_media_items_inner_tx(
        tx,
        source_id,
        dest_id,
        None,
        preloaded_ruleset,
        now_utc,
        target_hooks,
        true,
    )
    .await?
    .unwrap_or_default())
}

/// Atomically merges `source_id` into `dest_id` only if `dest_id` still owns `expected_owner`
/// and still has at least one `version_targets` row after acquiring `catalog:media:{lo,hi}` locks.
/// Returns `Ok(None)` if the expected owner is stale so callers can fall through to normal rematch.
#[allow(clippy::too_many_arguments)]
pub(super) async fn merge_media_items_if_still_owner_in_tx(
    tx: &DatabaseTransaction,
    source_id: MediaItemId,
    dest_id: MediaItemId,
    expected_owner: (ExternalIdProvider, String),
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    target_hooks: &[Arc<dyn TargetLifecycleHook>],
) -> Result<Option<(Vec<VersionTargetId>, Vec<DomainEvent>)>, CoreError> {
    merge_media_items_inner_tx(
        tx,
        source_id,
        dest_id,
        Some(expected_owner),
        preloaded_ruleset,
        now_utc,
        target_hooks,
        true,
    )
    .await
}

/// Same conditional merge as [`merge_media_items_if_still_owner_in_tx`], for callers that already
/// acquired `catalog:media:{source,dest}`, `media_artwork:{source,dest}`, and source season
/// artwork advisory locks in a single upfront sorted batch inside the current `write_tx`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn merge_media_items_prelocked_if_still_owner_in_tx(
    tx: &DatabaseTransaction,
    source_id: MediaItemId,
    dest_id: MediaItemId,
    expected_owner: (ExternalIdProvider, String),
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    target_hooks: &[Arc<dyn TargetLifecycleHook>],
) -> Result<Option<(Vec<VersionTargetId>, Vec<DomainEvent>)>, CoreError> {
    merge_media_items_inner_tx(
        tx,
        source_id,
        dest_id,
        Some(expected_owner),
        preloaded_ruleset,
        now_utc,
        target_hooks,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn merge_media_items_inner_tx(
    tx: &DatabaseTransaction,
    source_id: MediaItemId,
    dest_id: MediaItemId,
    expected_dest_owner: Option<(ExternalIdProvider, String)>,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    target_hooks: &[Arc<dyn TargetLifecycleHook>],
    acquire_locks: bool,
) -> Result<Option<(Vec<VersionTargetId>, Vec<DomainEvent>)>, CoreError> {
    if source_id == dest_id {
        return Ok(Some((Vec::new(), Vec::new())));
    }
    let now = now_utc.fixed_offset();

    if acquire_locks {
        // Sort lock keys ascending to prevent deadlocks on concurrent opposing merges and
        // concurrent metadata refreshes / artwork backfills (including source season artwork slots).
        let (lo, hi) = if source_id.as_i64() <= dest_id.as_i64() {
            (source_id.as_i64(), dest_id.as_i64())
        } else {
            (dest_id.as_i64(), source_id.as_i64())
        };
        let source_season_ids: Vec<i64> = seasons::Entity::find()
            .select_only()
            .column(seasons::Column::Id)
            .filter(seasons::Column::MediaItemId.eq(source_id.as_i64()))
            .into_tuple::<i64>()
            .all(tx)
            .await?;
        let mut lock_keys = Vec::with_capacity(4 + source_season_ids.len());
        lock_keys.push(format!("catalog:media:{lo}"));
        lock_keys.push(format!("catalog:media:{hi}"));
        lock_keys.push(crate::artwork::media_artwork_lock_key(lo));
        lock_keys.push(crate::artwork::media_artwork_lock_key(hi));
        for sid in source_season_ids {
            lock_keys.push(crate::artwork::season_artwork_lock_key(sid));
        }
        let lock_refs: Vec<&str> = lock_keys.iter().map(String::as_str).collect();
        marquee_db::acquire_tx_advisory_locks(tx, &lock_refs).await?;
    }

    let source_item = media_items::Entity::find_by_id(source_id.as_i64())
        .one(tx)
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("Media item {source_id} not found")))?;
    let Some(dest_item) = media_items::Entity::find_by_id(dest_id.as_i64())
        .one(tx)
        .await?
    else {
        if expected_dest_owner.is_some() {
            return Ok(None);
        }
        return Err(CoreError::NotFound(format!("Media item {dest_id} not found")));
    };

    let has_expected_owner = expected_dest_owner.is_some();
    if let Some((provider, ext_val)) = expected_dest_owner {
        let still_owned = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(ext_val))
            .one(tx)
            .await?
            .is_some_and(|row| row.media_item_id == dest_id.as_i64());
        if !still_owned {
            return Ok(None);
        }
    }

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
    let all_locked_targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.is_in([source_id.as_i64(), dest_id.as_i64()]))
        .order_by_asc(version_targets::Column::Id)
        .lock_exclusive_pg(tx)
        .all(tx)
        .await?;
    let (source_targets, dest_targets): (Vec<_>, Vec<_>) = all_locked_targets
        .into_iter()
        .partition(|t| t.media_item_id == source_id.as_i64());
    if has_expected_owner && dest_targets.is_empty() {
        return Ok(None);
    }
    if !source_targets.is_empty() && source_item.media_type != dest_item.media_type {
        return Err(CoreError::Conflict(format!(
            "Cannot merge '{}' media item with targets into '{}' media item",
            source_item.media_type, dest_item.media_type
        )));
    }

    let source_target_ids: Vec<i64> = source_targets.iter().map(|t| t.id).collect();
    // Lock and check `tracked_downloads` in canonical ascending ID order before mutating
    // targets or claims so in-flight imports/relocations fail fast with Conflict instead of
    // crashing after disk transfer or deadlocking against CDH heartbeats.
    let mut tracked_cond = sea_orm::Condition::any()
        .add(tracked_downloads::Column::MediaItemId.eq(source_id.as_i64()));
    if !source_target_ids.is_empty() {
        tracked_cond = tracked_cond
            .add(tracked_downloads::Column::VersionTargetId.is_in(source_target_ids.clone()));
    }
    let locked_tracked = tracked_downloads::Entity::find()
        .filter(tracked_cond)
        .order_by_asc(tracked_downloads::Column::Id)
        .lock_exclusive_pg(tx)
        .all(tx)
        .await?;
    if locked_tracked
        .iter()
        .any(|td| ACTIVE_DOWNLOAD_STATES.contains(&td.state.as_str()))
    {
        return Err(CoreError::Conflict(
            "Cannot merge media item while an import or relocation is in progress".to_string(),
        ));
    }

    // Seed used labels with dest_targets AND reserve non-colliding source_targets labels so a
    // colliding source target cannot steal a sibling source target's existing label.
    let mut used_labels_by_lib: HashMap<i64, HashSet<String>> = HashMap::new();
    for dt in &dest_targets {
        used_labels_by_lib
            .entry(dt.library_id)
            .or_default()
            .insert(dt.label.trim().to_ascii_lowercase());
    }
    let dest_labels_by_lib = used_labels_by_lib.clone();
    let mut reserved_source_labels: HashSet<i64> = HashSet::new();
    for st in &source_targets {
        let norm = truncate_chars(&st.label, MAX_TARGET_LABEL_CHARS).to_ascii_lowercase();
        let collides_dest = dest_labels_by_lib
            .get(&st.library_id)
            .is_some_and(|s| s.contains(&norm));
        if !norm.is_empty()
            && !collides_dest
            && used_labels_by_lib
                .entry(st.library_id)
                .or_default()
                .insert(norm)
        {
            reserved_source_labels.insert(st.id);
        }
    }

    let dest_episodes = if dest_is_movie {
        Vec::new()
    } else {
        episodes_entity::Entity::find()
            .filter(episodes_entity::Column::MediaItemId.eq(dest_id.as_i64()))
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
        let new_label = if reserved_source_labels.contains(&target_id) {
            truncate_chars(&src_target.label, MAX_TARGET_LABEL_CHARS)
        } else {
            pick_merged_target_label(
                &src_target,
                used_labels_by_lib.entry(src_target.library_id).or_default(),
            )
        };

        let mut am: version_targets::ActiveModel = src_target.into();
        am.media_item_id = Set(dest_id.as_i64());
        am.label = Set(new_label);
        am.updated_at = Set(now);
        am.update(tx).await?;

        if !dest_is_movie {
            reseed_target_episodes_for_dest_tx(
                tx,
                target_id,
                target_monitored,
                monitor_preset,
                &dest_episodes,
                latest_season,
                now_utc,
            )
            .await?;
        }

        moved_targets.push((VersionTargetId::new(target_id), quality_profile_id));
    }

    // Re-point auxiliary references in ascending PK lock order before deleting source_id.
    let source_tracked_ids: Vec<i64> = locked_tracked
        .iter()
        .filter(|td| td.media_item_id == Some(source_id.as_i64()))
        .map(|td| td.id)
        .collect();
    for chunk in source_tracked_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
        tracked_downloads::Entity::update_many()
            .col_expr(
                tracked_downloads::Column::MediaItemId,
                Expr::value(Some(dest_id.as_i64())),
            )
            .filter(tracked_downloads::Column::Id.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }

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

    let locked_pending_ids: Vec<i64> = pending_delayed_grabs::Entity::find()
        .select_only()
        .column(pending_delayed_grabs::Column::Id)
        .filter(pending_delayed_grabs::Column::MediaItemId.eq(source_id.as_i64()))
        .order_by_asc(pending_delayed_grabs::Column::Id)
        .lock_exclusive_pg(tx)
        .into_tuple::<i64>()
        .all(tx)
        .await?;
    for chunk in locked_pending_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
        pending_delayed_grabs::Entity::update_many()
            .col_expr(
                pending_delayed_grabs::Column::MediaItemId,
                Expr::value(dest_id.as_i64()),
            )
            .filter(pending_delayed_grabs::Column::Id.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }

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
        let moved_tids: Vec<i64> = moved_targets.iter().map(|(tid, _)| tid.as_i64()).collect();
        remap_source_episode_references_tx(
            tx,
            source_id,
            dest_id,
            &dest_episodes,
            &moved_tids,
            now,
        )
        .await?;
    }

    // Defensive guard against any target inserted onto source_id outside catalog:media locks.
    let remaining_source_targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(source_id.as_i64()))
        .count(tx)
        .await?;
    if remaining_source_targets > 0 {
        return Err(CoreError::Conflict(
            "Cannot delete merged source media item because new targets were added concurrently"
                .to_string(),
        ));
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
        // Reconcile sidecar requests against the freshly recomputed target rollups.
        for &(tid, _) in &moved_targets {
            for hook in target_hooks {
                hook_events.extend(hook.on_target_changed_tx(tx, tid).await?);
            }
        }
    }

    Ok(Some((
        moved_targets.into_iter().map(|(tid, _)| tid).collect(),
        dedup_request_events(hook_events),
    )))
}

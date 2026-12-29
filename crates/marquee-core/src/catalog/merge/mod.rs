//! Transactional media item merge (`merge_media_items_in_tx`) used during rematch/dedup.
//!
//! Owns `CatalogMergeLock`, advisory/row locking, active-download guards, `version_targets`
//! relocation and label disambiguation, episode/join-table/delayed-grab/claim remapping,
//! auxiliary re-pointing, lifecycle hook dispatch, `source_id` deletion, and rollup recomputation.
//! Does *not* own external metadata fetching (`catalog::refresh`) or target CRUD (`targets/`).
//! Invariants: canonical PG lock order (`catalog:media` + artwork + season artwork advisory locks
//! -> `version_targets` -> `tracked_downloads` -> `pending_delayed_grabs` -> `active_download_claims`);
//! chunks all SQLite `IN`/`insert_many` batches; rejects cross-media-type merges and active downloads.

#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::marker::PhantomData;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, activity_history, activity_history_episodes, collection_parts,
    download_blocklist, download_blocklist_episodes, episodes, media_aliases, media_external_ids,
    media_file_episodes, media_files, media_items, pending_delayed_grab_episodes,
    pending_delayed_grabs, seasons, tracked_download_episodes, tracked_downloads,
    version_target_episodes, version_targets,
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

use crate::catalog::evaluate_monitor_preset;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::hooks::TargetLifecycleHook;
use crate::quality::load_compiled_ruleset_from_db;

const MAX_TARGET_LABEL_CHARS: usize = 64;
const ACTIVE_DOWNLOAD_STATES: [&str; 2] = ["importing", "relocating"];
const MERGE_BATCH_CHUNK_SIZE: usize = 400;

/// Compile-time + debug-verified witness that `catalog:media:{source,dest}`,
/// `media_artwork:media:{source,dest}`, and source season artwork advisory locks were already
/// acquired in a single upfront sorted batch inside `tx`.
pub(super) struct CatalogMergeLock<'tx> {
    source_id: MediaItemId,
    dest_id: MediaItemId,
    _tx: PhantomData<&'tx DatabaseTransaction>,
}

impl<'tx> CatalogMergeLock<'tx> {
    pub(super) fn from_prelocked_media_ids(
        _tx: &'tx DatabaseTransaction,
        source_id: MediaItemId,
        dest_id: MediaItemId,
        prelocked_media_ids: &BTreeSet<i64>,
    ) -> Self {
        debug_assert!(
            prelocked_media_ids.contains(&source_id.as_i64()),
            "CatalogMergeLock missing source_id={} in prelocked_media_ids",
            source_id.as_i64()
        );
        debug_assert!(
            prelocked_media_ids.contains(&dest_id.as_i64()),
            "CatalogMergeLock missing dest_id={} in prelocked_media_ids",
            dest_id.as_i64()
        );
        Self {
            source_id,
            dest_id,
            _tx: PhantomData,
        }
    }
}

struct MergeInnerParams<'a> {
    source_id: MediaItemId,
    dest_id: MediaItemId,
    expected_dest_owner: Option<(ExternalIdProvider, String)>,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    target_hooks: &'a [Arc<dyn TargetLifecycleHook>],
    acquire_locks: bool,
}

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
        MergeInnerParams {
            source_id,
            dest_id,
            expected_dest_owner: None,
            preloaded_ruleset,
            now_utc,
            target_hooks,
            acquire_locks: true,
        },
    )
    .await?
    .unwrap_or_default())
}

/// Atomically merges `source_id` into `dest_id` only if `dest_id` still owns `expected_owner`
/// and still has at least one `version_targets` row after acquiring `catalog:media:{lo,hi}` locks.
/// Returns `Ok(None)` if the expected owner is stale so callers can fall through to normal rematch.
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
        MergeInnerParams {
            source_id,
            dest_id,
            expected_dest_owner: Some(expected_owner),
            preloaded_ruleset,
            now_utc,
            target_hooks,
            acquire_locks: true,
        },
    )
    .await
}

/// Same conditional merge as [`merge_media_items_if_still_owner_in_tx`], proven at compile time
/// by [`CatalogMergeLock`] to run under the caller's upfront sorted advisory lock batch.
pub(super) async fn merge_media_items_prelocked_if_still_owner_in_tx<'tx>(
    tx: &'tx DatabaseTransaction,
    lock: &CatalogMergeLock<'tx>,
    expected_owner: (ExternalIdProvider, String),
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    target_hooks: &[Arc<dyn TargetLifecycleHook>],
) -> Result<Option<(Vec<VersionTargetId>, Vec<DomainEvent>)>, CoreError> {
    merge_media_items_inner_tx(
        tx,
        MergeInnerParams {
            source_id: lock.source_id,
            dest_id: lock.dest_id,
            expected_dest_owner: Some(expected_owner),
            preloaded_ruleset,
            now_utc,
            target_hooks,
            acquire_locks: false,
        },
    )
    .await
}

async fn merge_media_items_inner_tx(
    tx: &DatabaseTransaction,
    params: MergeInnerParams<'_>,
) -> Result<Option<(Vec<VersionTargetId>, Vec<DomainEvent>)>, CoreError> {
    let MergeInnerParams {
        source_id,
        dest_id,
        expected_dest_owner,
        preloaded_ruleset,
        now_utc,
        target_hooks,
        acquire_locks,
    } = params;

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

    // Canonical PG lock order (`version_targets` -> `tracked_downloads` -> `pending_delayed_grabs`
    // BEFORE sidecar `on_media_merged_tx` hooks): lock all `pending_delayed_grabs` across both
    // items in one ascending-PK `FOR UPDATE` query so episode remapping never issues a second
    // out-of-order `FOR UPDATE` after locking `media_requests`.
    let locked_pending_grabs: Vec<(i64, i64, String)> = pending_delayed_grabs::Entity::find()
        .select_only()
        .column(pending_delayed_grabs::Column::Id)
        .column(pending_delayed_grabs::Column::MediaItemId)
        .column(pending_delayed_grabs::Column::State)
        .filter(
            pending_delayed_grabs::Column::MediaItemId
                .is_in([source_id.as_i64(), dest_id.as_i64()]),
        )
        .order_by_asc(pending_delayed_grabs::Column::Id)
        .lock_exclusive_pg(tx)
        .into_tuple::<(i64, i64, String)>()
        .all(tx)
        .await?;
    let locked_source_pending_ids: Vec<i64> = locked_pending_grabs
        .iter()
        .filter(|(_, mid, _)| *mid == source_id.as_i64())
        .map(|(pid, _, _)| *pid)
        .collect();
    let locked_active_pending_ids: Vec<i64> = locked_pending_grabs
        .iter()
        .filter(|(_, _, state)| state == "pending")
        .map(|(pid, _, _)| *pid)
        .collect();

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

    for chunk in locked_source_pending_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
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
            &locked_active_pending_ids,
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

/// Clears stale `source_id` episode links on `target_id` and its files, then seeds
/// `version_target_episodes` for `dest_episodes`.
async fn reseed_target_episodes_for_dest_tx(
    tx: &DatabaseTransaction,
    target_id: i64,
    target_monitored: bool,
    monitor_preset: MonitorPreset,
    dest_episodes: &[episodes::Model],
    latest_season: Option<i32>,
    now_utc: DateTime<Utc>,
) -> Result<(), CoreError> {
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
    for chunk in file_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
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
    Ok(())
}

/// Remaps `activity_history`, acquisition `*_episodes` join tables, and `active_download_claims`
/// from `source_id`'s episodes onto matching `(season_number, episode_number)` episodes of
/// `dest_episodes`, and cancels any pre-locked pending delayed grabs left with zero episode links.
async fn remap_source_episode_references_tx(
    tx: &DatabaseTransaction,
    source_id: MediaItemId,
    locked_active_pending_ids: &[i64],
    dest_episodes: &[episodes::Model],
    moved_tids: &[i64],
    now: DateTime<FixedOffset>,
) -> Result<(), CoreError> {
    let source_episodes = episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(source_id.as_i64()))
        .all(tx)
        .await?;
    let source_ep_ids: Vec<i64> = source_episodes.iter().map(|e| e.id).collect();
    if source_ep_ids.is_empty() {
        return Ok(());
    }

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

    // 1. Batch-remap activity_history.episode_id grouped by destination episode ID (unmapped -> NULL).
    let mut hist_ids_by_dest: HashMap<Option<i64>, Vec<i64>> = HashMap::new();
    for chunk in source_ep_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
        let hist_rows: Vec<(i64, Option<i64>)> = activity_history::Entity::find()
            .select_only()
            .column(activity_history::Column::Id)
            .column(activity_history::Column::EpisodeId)
            .filter(activity_history::Column::EpisodeId.is_in(chunk.to_vec()))
            .into_tuple()
            .all(tx)
            .await?;
        for (hid, eid_opt) in hist_rows {
            let mapped = eid_opt.and_then(|eid| ep_remap.get(&eid).copied());
            hist_ids_by_dest.entry(mapped).or_default().push(hid);
        }
    }
    for (mapped, hids) in hist_ids_by_dest {
        for chunk in hids.chunks(MERGE_BATCH_CHUNK_SIZE) {
            activity_history::Entity::update_many()
                .col_expr(activity_history::Column::EpisodeId, Expr::value(mapped))
                .filter(activity_history::Column::Id.is_in(chunk.to_vec()))
                .exec(tx)
                .await?;
        }
    }

    // 2. Remap activity_history_episodes, download_blocklist_episodes,
    //    tracked_download_episodes, and pending_delayed_grab_episodes.
    for chunk in source_ep_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
        let c = chunk.to_vec();
        let ahe = activity_history_episodes::Entity::find()
            .filter(activity_history_episodes::Column::EpisodeId.is_in(c.clone()))
            .all(tx)
            .await?;
        if !ahe.is_empty() {
            let new_rows: Vec<activity_history_episodes::ActiveModel> = ahe
                .iter()
                .filter_map(|r| {
                    ep_remap
                        .get(&r.episode_id)
                        .map(|&de| activity_history_episodes::ActiveModel {
                            activity_history_id: Set(r.activity_history_id),
                            episode_id: Set(de),
                        })
                })
                .collect();
            for ins_chunk in new_rows.chunks(MERGE_BATCH_CHUNK_SIZE) {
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
                    ep_remap
                        .get(&r.episode_id)
                        .map(|&de| download_blocklist_episodes::ActiveModel {
                            blocklist_id: Set(r.blocklist_id),
                            episode_id: Set(de),
                        })
                })
                .collect();
            for ins_chunk in new_rows.chunks(MERGE_BATCH_CHUNK_SIZE) {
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
                    ep_remap
                        .get(&r.episode_id)
                        .map(|&de| tracked_download_episodes::ActiveModel {
                            tracked_download_id: Set(r.tracked_download_id),
                            episode_id: Set(de),
                        })
                })
                .collect();
            for ins_chunk in new_rows.chunks(MERGE_BATCH_CHUNK_SIZE) {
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
                    ep_remap
                        .get(&r.episode_id)
                        .map(|&de| pending_delayed_grab_episodes::ActiveModel {
                            pending_grab_id: Set(r.pending_grab_id),
                            episode_id: Set(de),
                        })
                })
                .collect();
            for ins_chunk in new_rows.chunks(MERGE_BATCH_CHUNK_SIZE) {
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

    // 3. Cancel any pre-locked pending delayed grabs left with zero episode links so
    //    empty-episode wildcard holds never block the merged series.
    if !locked_active_pending_ids.is_empty() {
        let mut has_eps: HashSet<i64> = HashSet::new();
        for chunk in locked_active_pending_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
            let pids: Vec<i64> = pending_delayed_grab_episodes::Entity::find()
                .select_only()
                .column(pending_delayed_grab_episodes::Column::PendingGrabId)
                .filter(pending_delayed_grab_episodes::Column::PendingGrabId.is_in(chunk.to_vec()))
                .into_tuple()
                .all(tx)
                .await?;
            has_eps.extend(pids);
        }
        let orphaned_ids: Vec<i64> = locked_active_pending_ids
            .iter()
            .copied()
            .filter(|id| !has_eps.contains(id))
            .collect();
        for chunk in orphaned_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
            pending_delayed_grabs::Entity::update_many()
                .col_expr(pending_delayed_grabs::Column::State, Expr::value("cancelled"))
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
    if !moved_tids.is_empty() {
        let mut td_ids: Vec<i64> = Vec::new();
        for chunk in moved_tids.chunks(MERGE_BATCH_CHUNK_SIZE) {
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
        for chunk in td_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
            let claims = active_download_claims::Entity::find()
                .filter(active_download_claims::Column::TrackedDownloadId.is_in(chunk.to_vec()))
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

    Ok(())
}

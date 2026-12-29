//! Transactional persistence for refreshed series/anime metadata, details, and episodes.
//!
//! Owns `CatalogService::persist_refreshed_series`, handling rematch merges, orphan reclaim,
//! `series_details` upsert, episode sync, anime correlation, and target rescoring.
//! Does *not* fetch remote TMDB/TVDB/TVMaze/AniList payloads (`series::{tmdb,tvdb}`).
//! Invariant: publishes merge hook events strictly after `write_tx` commits.


use std::collections::{BTreeSet, HashSet};

use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, episodes, media_aliases, pending_delayed_grabs, seasons,
    series_details, tracked_downloads, version_targets,
};
use marquee_domain::{ExternalIdProvider, MediaItemId, MediaType, SeriesType, VersionTargetId};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};

use crate::catalog::CatalogService;
use crate::catalog::episodes::{
    SeriesEpisodesLock, apply_anime_episode_correlation_in_tx, sync_deferred_season_artwork,
    sync_seasons_and_episodes_unlocked_tx,
};
use crate::catalog::validation::{
    sync_aliases, sync_credits,
    sync_genres, upsert_external_ids,
};
use crate::error::CoreError;
use crate::events::DomainEvent;

use crate::catalog::refresh::{
    apply_refreshed_media_item_fields, collect_primary_external_id_owners,
    filter_colliding_secondary_external_ids_tx, maybe_merge_rematch_owner_in_tx,
    reclaim_orphaned_external_id_owners_in_tx, rescore_item_targets_in_tx,
};


use super::SeriesRefreshPersistInput;

impl CatalogService {
    pub(super) async fn persist_refreshed_series(
        &self,
        input: SeriesRefreshPersistInput,
    ) -> Result<MediaItemId, CoreError> {
        let target_hooks = self.target_hooks.clone();
        let original_id = input.id;
        let persist_now = input.now;
        let _target_guards = if input.merge_if_exists
            && let Some(ref tl) = self.target_locks
        {
            let merge_keys: Vec<(ExternalIdProvider, String)> = input
                .rematch_merge_keys
                .iter()
                .filter(|(p, _)| input.is_rematch || *p == ExternalIdProvider::TmdbTv)
                .map(|(p, v)| (*p, v.to_string()))
                .collect();
            if merge_keys.is_empty() {
                None
            } else {
                let owners = collect_primary_external_id_owners(
                    self.db.read().conn(),
                    input.id.as_i64(),
                    &merge_keys,
                )
                .await?;
                if owners.is_empty() {
                    None
                } else {
                    let mut media_ids: Vec<i64> = owners.into_iter().collect();
                    media_ids.push(input.id.as_i64());
                    let tids: Vec<VersionTargetId> = version_targets::Entity::find()
                        .select_only()
                        .column(version_targets::Column::Id)
                        .filter(version_targets::Column::MediaItemId.is_in(media_ids))
                        .into_tuple::<i64>()
                        .all(self.db.read().conn())
                        .await?
                        .into_iter()
                        .map(VersionTargetId::new)
                        .collect();
                    Some(tl.lock_targets(tids).await)
                }
            }
        } else {
            None
        };
        let (surviving_id, hook_events, deferred_season_artwork, reclaimed_ids) = self
            .db
            .write_tx_retry(move |tx| {
                let target_hooks = target_hooks.clone();
                let id = input.id;
                let existing_mt = input.existing_media_type;
                let rematch_merge_keys = input.rematch_merge_keys.clone();
                let fields = input.fields.clone();
                let ext_ids = input.ext_ids.clone();
                let aliases = input.aliases.clone();
                let genres = input.genres.clone();
                let credits = input.credits.clone();
                let seasons_input = input.seasons_input.clone();
                let xem_mappings = input.xem_mappings.clone();
                let cour_contexts = input.cour_contexts.clone();
                let cleaned_network = input.cleaned_network.clone();
                let air_time = input.air_time.clone();
                let tvmaze_broadcast_type = input.tvmaze_broadcast_type.clone();
                let auto_daily = input.auto_daily;
                let always_upsert_series_details = input.always_upsert_series_details;
                let rematch_ordering = input.rematch_ordering;
                let correlation_ordering = input.correlation_ordering;
                let is_rematch = input.is_rematch;
                let merge_if_exists = input.merge_if_exists;
                let full_sync_succeeded = input.full_sync_succeeded;
                let rescore_files = input.rescore_files;
                let preloaded_ruleset = input.preloaded_ruleset.clone();
                let now_utc = input.now_utc;
                let now = input.now;
                Box::pin(async move {
                    // Single upfront advisory lock batch covering `id`, any candidate rematch
                    // merge owners, any candidate orphan-reclaim owners, and all of their
                    // existing committed season artwork slots (preventing out-of-order locks on PG).
                    let mut prelocked_media_ids = BTreeSet::new();
                    prelocked_media_ids.insert(id.as_i64());
                    if merge_if_exists {
                        let merge_keys: Vec<(ExternalIdProvider, String)> = rematch_merge_keys
                            .iter()
                            .filter(|(p, _)| is_rematch || *p == ExternalIdProvider::TmdbTv)
                            .map(|(p, v)| (*p, v.to_string()))
                            .collect();
                        if !merge_keys.is_empty() {
                            prelocked_media_ids.extend(
                                collect_primary_external_id_owners(tx, id.as_i64(), &merge_keys)
                                    .await?,
                            );
                        }
                    }
                    if is_rematch {
                        prelocked_media_ids.extend(
                            collect_primary_external_id_owners(tx, id.as_i64(), &ext_ids).await?,
                        );
                    }
                    let all_media_ids_vec: Vec<i64> = prelocked_media_ids.iter().copied().collect();
                    let all_season_rows: Vec<(i64, i64)> = seasons::Entity::find()
                        .select_only()
                        .column(seasons::Column::Id)
                        .column(seasons::Column::MediaItemId)
                        .filter(seasons::Column::MediaItemId.is_in(all_media_ids_vec))
                        .into_tuple::<(i64, i64)>()
                        .all(tx)
                        .await?;
                    let mut advisory_keys =
                        Vec::with_capacity(prelocked_media_ids.len() * 2 + all_season_rows.len());
                    for &mid in &prelocked_media_ids {
                        advisory_keys.push(format!("catalog:media:{mid}"));
                        advisory_keys.push(crate::artwork::media_artwork_lock_key(mid));
                    }
                    let mut prelocked_season_ids: HashSet<i64> = HashSet::new();
                    for (sid, owner_mid) in all_season_rows {
                        advisory_keys.push(crate::artwork::season_artwork_lock_key(sid));
                        if owner_mid == id.as_i64() {
                            prelocked_season_ids.insert(sid);
                        }
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    marquee_db::acquire_tx_advisory_locks(tx, &advisory_refs).await?;

                    for (provider, ext_id) in rematch_merge_keys {
                        let allow_merge = merge_if_exists
                            && (is_rematch || provider == ExternalIdProvider::TmdbTv);
                        if let Some((dest_id, hook_events)) = maybe_merge_rematch_owner_in_tx(
                            tx,
                            id,
                            provider,
                            ext_id,
                            allow_merge,
                            &prelocked_media_ids,
                            preloaded_ruleset.clone(),
                            now_utc,
                            &target_hooks,
                        )
                        .await?
                        {
                            return Ok::<
                                (
                                    MediaItemId,
                                    Vec<DomainEvent>,
                                    Vec<(i64, Option<String>)>,
                                    Vec<i64>,
                                ),
                                CoreError,
                            >((dest_id, hook_events, Vec::new(), Vec::new()));
                        }
                    }

                    // Block destructive in-place series rematch while any download is actively
                    // importing or relocating on this series or its targets, locking tracked rows
                    // ascending and reusing their IDs for stale episode-claim cleanup.
                    let mut rematch_td_ids = Vec::new();
                    if is_rematch {
                        let target_ids: Vec<i64> = version_targets::Entity::find()
                            .select_only()
                            .column(version_targets::Column::Id)
                            .filter(version_targets::Column::MediaItemId.eq(id.as_i64()))
                            .order_by_asc(version_targets::Column::Id)
                            .lock_exclusive_pg(tx)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?;
                        let mut td_cond = sea_orm::Condition::any()
                            .add(tracked_downloads::Column::MediaItemId.eq(id.as_i64()));
                        if !target_ids.is_empty() {
                            td_cond = td_cond.add(
                                tracked_downloads::Column::VersionTargetId.is_in(target_ids),
                            );
                        }
                        let locked_tds = tracked_downloads::Entity::find()
                            .filter(td_cond)
                            .order_by_asc(tracked_downloads::Column::Id)
                            .lock_exclusive_pg(tx)
                            .all(tx)
                            .await?;
                        if locked_tds
                            .iter()
                            .any(|td| matches!(td.state.as_str(), "importing" | "relocating"))
                        {
                            return Err(CoreError::Conflict(
                                "Cannot rematch series while an import or relocation is in progress"
                                    .to_string(),
                            ));
                        }
                        rematch_td_ids = locked_tds.into_iter().map(|td| td.id).collect();
                    }

                    // Only reclaim 0-target ghost owners during explicit rematches so normal
                    // refreshes never delete freshly-upserted or requested 0-target items.
                    let mut tx_events = Vec::new();
                    let reclaimed_ids = if is_rematch {
                        let (ids, evs) = reclaim_orphaned_external_id_owners_in_tx(
                            tx,
                            id.as_i64(),
                            &ext_ids,
                            &prelocked_media_ids,
                            &target_hooks,
                        )
                        .await?;
                        tx_events.extend(evs);
                        ids
                    } else {
                        Vec::new()
                    };

                    // Always skip secondary enrichment IDs already owned by another active item
                    // (including on rematch) so enrichment collisions never fail the rematch with 409.
                    let effective_ext_ids =
                        filter_colliding_secondary_external_ids_tx(tx, id.as_i64(), ext_ids)
                            .await?;

                    let artwork_lock = crate::artwork::MediaArtworkLock::from_acquired_keys(
                        tx,
                        id.as_i64(),
                        &advisory_keys,
                    );
                    apply_refreshed_media_item_fields(
                        tx,
                        &artwork_lock,
                        fields,
                        is_rematch,
                        false,
                        now,
                    )
                    .await?;

                    if always_upsert_series_details
                        || is_rematch
                        || cleaned_network.is_some()
                        || air_time.is_some()
                        || tvmaze_broadcast_type.is_some()
                        || auto_daily
                    {
                        let detected_series_type = if existing_mt == MediaType::Anime {
                            SeriesType::Anime
                        } else if auto_daily {
                            SeriesType::Daily
                        } else {
                            SeriesType::Standard
                        };
                        let should_promote_daily_targets = if let Some(existing_sd) =
                            series_details::Entity::find_by_id(id.as_i64())
                                .one(tx)
                                .await?
                        {
                            let next_network = if is_rematch {
                                cleaned_network
                            } else {
                                cleaned_network.or(existing_sd.network_name.clone())
                            };
                            let next_air_time = if is_rematch {
                                air_time
                            } else {
                                air_time.or(existing_sd.air_time.clone())
                            };
                            let next_broadcast = if is_rematch {
                                tvmaze_broadcast_type
                            } else {
                                tvmaze_broadcast_type.or(existing_sd.broadcast_type.clone())
                            };
                            let existing_is_standard =
                                existing_sd.series_type == SeriesType::Standard.as_str();
                            let mut sd_am: series_details::ActiveModel = existing_sd.into();
                            sd_am.network_name = Set(next_network);
                            sd_am.air_time = Set(next_air_time);
                            sd_am.broadcast_type = Set(next_broadcast);
                            if is_rematch {
                                sd_am.series_type = Set(detected_series_type.as_str().to_string());
                                sd_am.episode_ordering =
                                    Set(rematch_ordering.as_str().to_string());
                                sd_am.tmdb_episode_group_id = Set(None);
                            } else if auto_daily && existing_is_standard {
                                sd_am.series_type = Set(SeriesType::Daily.as_str().to_string());
                            }
                            sd_am.update(tx).await?;
                            !is_rematch
                                && auto_daily
                                && existing_is_standard
                                && detected_series_type == SeriesType::Daily
                        } else {
                            series_details::ActiveModel {
                                media_item_id: Set(id.as_i64()),
                                series_type: Set(detected_series_type.as_str().to_string()),
                                broadcast_type: Set(tvmaze_broadcast_type),
                                network_name: Set(cleaned_network),
                                air_time: Set(air_time),
                                episode_ordering: Set(rematch_ordering.as_str().to_string()),
                                tmdb_episode_group_id: Set(None),
                            }
                            .insert(tx)
                            .await?;
                            !is_rematch && auto_daily && detected_series_type == SeriesType::Daily
                        };

                        // Promote newly hydrated Daily targets that still use the library's Weekly
                        // default profile (`routing_mode = 'auto'`, no routing rule, non-scan, no
                        // files yet) to `default_daily_quality_profile_id`, strictly respecting
                        // canonical PG lock order (`libraries -> quality_profiles -> version_targets`).
                        if should_promote_daily_targets {
                            let peek_targets = version_targets::Entity::find()
                                .filter(version_targets::Column::MediaItemId.eq(id.as_i64()))
                                .filter(version_targets::Column::RoutingMode.eq("auto"))
                                .filter(version_targets::Column::RoutedByRuleId.is_null())
                                .filter(version_targets::Column::SourceKind.ne("scan"))
                                .filter(version_targets::Column::FileCount.eq(0))
                                .order_by_asc(version_targets::Column::Id)
                                .all(tx)
                                .await?;
                            if !peek_targets.is_empty() {
                                let lib_ids: Vec<i64> = peek_targets
                                    .iter()
                                    .map(|t| t.library_id)
                                    .collect::<BTreeSet<_>>()
                                    .into_iter()
                                    .collect();
                                let locked_libs = marquee_db::entities::libraries::Entity::find()
                                    .filter(
                                        marquee_db::entities::libraries::Column::Id
                                            .is_in(lib_ids),
                                    )
                                    .order_by_asc(marquee_db::entities::libraries::Column::Id)
                                    .lock_shared_pg(tx)
                                    .all(tx)
                                    .await?;
                                let daily_pids: Vec<i64> = locked_libs
                                    .iter()
                                    .filter_map(|l| l.default_daily_quality_profile_id)
                                    .collect::<BTreeSet<_>>()
                                    .into_iter()
                                    .collect();
                                if !daily_pids.is_empty() {
                                    let valid_daily_pids: HashSet<i64> =
                                        marquee_db::entities::quality_profiles::Entity::find()
                                            .filter(
                                                marquee_db::entities::quality_profiles::Column::Id
                                                    .is_in(daily_pids),
                                            )
                                            .order_by_asc(
                                                marquee_db::entities::quality_profiles::Column::Id,
                                            )
                                            .lock_shared_pg(tx)
                                            .all(tx)
                                            .await?
                                            .into_iter()
                                            .filter(|qp| {
                                                matches!(qp.media_type.as_str(), "series" | "any")
                                            })
                                            .map(|qp| qp.id)
                                            .collect();
                                    if !valid_daily_pids.is_empty() {
                                        let libs_by_id: std::collections::HashMap<i64, _> =
                                            locked_libs.into_iter().map(|l| (l.id, l)).collect();
                                        let cand_vt_ids: Vec<i64> =
                                            peek_targets.iter().map(|t| t.id).collect();
                                        let locked_targets = version_targets::Entity::find()
                                            .filter(
                                                version_targets::Column::Id.is_in(cand_vt_ids),
                                            )
                                            .filter(
                                                version_targets::Column::MediaItemId
                                                    .eq(id.as_i64()),
                                            )
                                            .filter(version_targets::Column::RoutingMode.eq("auto"))
                                            .filter(
                                                version_targets::Column::RoutedByRuleId.is_null(),
                                            )
                                            .filter(version_targets::Column::SourceKind.ne("scan"))
                                            .filter(version_targets::Column::FileCount.eq(0))
                                            .order_by_asc(version_targets::Column::Id)
                                            .lock_exclusive_pg(tx)
                                            .all(tx)
                                            .await?;
                                        for vt in locked_targets {
                                            if let Some(lib) = libs_by_id.get(&vt.library_id)
                                                && let Some(daily_pid) =
                                                    lib.default_daily_quality_profile_id
                                                && valid_daily_pids.contains(&daily_pid)
                                                && vt.quality_profile_id
                                                    == lib.default_quality_profile_id
                                                && vt.quality_profile_id != Some(daily_pid)
                                            {
                                                let mut vt_am: version_targets::ActiveModel =
                                                    vt.into();
                                                vt_am.quality_profile_id = Set(Some(daily_pid));
                                                vt_am.update(tx).await?;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    upsert_external_ids(tx, id.as_i64(), &effective_ext_ids, is_rematch).await?;

                    if is_rematch {
                        // Cancel pending delayed grabs before deleting episodes so cascaded
                        // `pending_delayed_grab_episodes` cannot become empty-episode wildcards,
                        // and delete dead `:ep:{old_eid}` claims from `active_download_claims`.
                        let pending_ids: Vec<i64> = pending_delayed_grabs::Entity::find()
                            .select_only()
                            .column(pending_delayed_grabs::Column::Id)
                            .filter(pending_delayed_grabs::Column::MediaItemId.eq(id.as_i64()))
                            .filter(pending_delayed_grabs::Column::State.eq("pending"))
                            .order_by_asc(pending_delayed_grabs::Column::Id)
                            .lock_exclusive_pg(tx)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?;
                        for chunk in pending_ids.chunks(400) {
                            pending_delayed_grabs::Entity::update_many()
                                .col_expr(
                                    pending_delayed_grabs::Column::State,
                                    Expr::value("cancelled"),
                                )
                                .col_expr(
                                    pending_delayed_grabs::Column::Reason,
                                    Expr::value("Cancelled during series rematch"),
                                )
                                .col_expr(
                                    pending_delayed_grabs::Column::UpdatedAt,
                                    Expr::value(now),
                                )
                                .filter(pending_delayed_grabs::Column::Id.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }
                        let old_ep_ids: HashSet<i64> = episodes::Entity::find()
                            .select_only()
                            .column(episodes::Column::Id)
                            .filter(episodes::Column::MediaItemId.eq(id.as_i64()))
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?
                            .into_iter()
                            .collect();
                        if !old_ep_ids.is_empty() && !rematch_td_ids.is_empty() {
                            for chunk in rematch_td_ids.chunks(400) {
                                let claims = active_download_claims::Entity::find()
                                    .filter(
                                        active_download_claims::Column::TrackedDownloadId
                                            .is_in(chunk.to_vec()),
                                    )
                                    .all(tx)
                                    .await?;
                                for claim in claims {
                                    if let Some((_, eid_str)) = claim.claim_key.rsplit_once(":ep:")
                                        && let Ok(old_eid) = eid_str.parse::<i64>()
                                        && old_ep_ids.contains(&old_eid)
                                    {
                                        active_download_claims::Entity::delete_by_id(
                                            claim.claim_key,
                                        )
                                        .exec(tx)
                                        .await?;
                                    }
                                }
                            }
                        }

                        media_aliases::Entity::delete_many()
                            .filter(media_aliases::Column::MediaItemId.eq(id.as_i64()))
                            .filter(media_aliases::Column::Source.ne("manual"))
                            .exec(tx)
                            .await?;
                        episodes::Entity::delete_many()
                            .filter(episodes::Column::MediaItemId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                        seasons::Entity::delete_many()
                            .filter(seasons::Column::MediaItemId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;

                        let new_tmdb_opt = effective_ext_ids
                            .iter()
                            .find(|(p, _)| *p == ExternalIdProvider::TmdbTv)
                            .and_then(|(_, v)| v.parse::<i32>().ok())
                            .filter(|&n| n > 0);
                        let new_tvdb_opt = effective_ext_ids
                            .iter()
                            .find(|(p, _)| *p == ExternalIdProvider::Tvdb)
                            .and_then(|(_, v)| v.parse::<i32>().ok())
                            .filter(|&n| n > 0);
                        for hook in &target_hooks {
                            tx_events.extend(
                                hook.on_media_rematched_tx(tx, id, new_tmdb_opt, new_tvdb_opt)
                                    .await?,
                            );
                        }
                    }

                    sync_aliases(tx, id.as_i64(), &aliases).await?;
                    sync_genres(tx, id.as_i64(), &genres).await?;
                    if !credits.is_empty() || is_rematch {
                        sync_credits(tx, id.as_i64(), &credits).await?;
                    }

                    let mut deferred_season_artwork = Vec::new();
                    if !seasons_input.is_empty() || is_rematch {
                        let ep_lock = SeriesEpisodesLock::from_acquired_keys(
                            tx,
                            id,
                            prelocked_season_ids,
                            &advisory_keys,
                        );
                        let (_, deferred) = sync_seasons_and_episodes_unlocked_tx(
                            tx,
                            &ep_lock,
                            seasons_input,
                            preloaded_ruleset.clone(),
                            now_utc,
                            full_sync_succeeded && !is_rematch,
                            rescore_files,
                        )
                        .await?;
                        deferred_season_artwork = deferred;
                    } else if rescore_files {
                        rescore_item_targets_in_tx(tx, id, preloaded_ruleset.clone(), true).await?;
                    }

                    if !xem_mappings.is_empty() || !cour_contexts.is_empty() {
                        let (_, air_ts_changed) = apply_anime_episode_correlation_in_tx(
                            tx,
                            id,
                            &xem_mappings,
                            &cour_contexts,
                            Some(correlation_ordering),
                        )
                        .await?;
                        if air_ts_changed > 0 {
                            rescore_item_targets_in_tx(tx, id, preloaded_ruleset, false).await?;
                        }
                    }

                    Ok::<
                        (
                            MediaItemId,
                            Vec<DomainEvent>,
                            Vec<(i64, Option<String>)>,
                            Vec<i64>,
                        ),
                        CoreError,
                    >((id, tx_events, deferred_season_artwork, reclaimed_ids))
                })
            })
            .await?;
        sync_deferred_season_artwork(&self.db, deferred_season_artwork, persist_now).await?;
        for ev in hook_events {
            self.events.publish(ev);
        }
        if surviving_id != original_id
            && let Some(ref art) = self.artwork
        {
            art.remove_media_dir(original_id.as_i64()).await;
        }
        for oid in reclaimed_ids {
            if let Some(ref art) = self.artwork {
                art.remove_media_dir(oid).await;
            }
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: MediaItemId::new(oid),
                reason: "reclaimed".to_string(),
            });
        }
        self.notify_artwork_pending();
        Ok(surviving_id)
    }
}



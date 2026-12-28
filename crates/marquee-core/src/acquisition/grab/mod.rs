//! Release grab execution (`AcquisitionService::grab_release`) and failover orchestration.
//!
//! Owns claim creation, ordered client selection/failover, and coordinating `grab::submit` and
//! `grab::finalize`. Does *not* own delay-profile holding (`grab::delayed`) or indexer searching
//! (`acquisition::search`).
//! Invariants: honors Read-Only Safe Mode, checks protocol/tags inside write TXs, runs HTTP
//! submission outside write TXs, and cleans up claims on failure or unique-key conflicts.

mod delayed;
mod finalize;
mod submit;
mod types;
mod validation;

pub use types::{
    DelayedProcessSummary, GrabOutcome, GrabReleaseRequest, PendingDelayedGrabView,
    TrackedDownloadView,
};

pub(crate) use types::model_to_tracked_view;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) use validation::select_download_client_by_tags;
pub(crate) use validation::{
    build_claim_keys, dedup_episode_ids, rank_download_clients_by_tags,
    select_delay_profile_for_media_type, validate_grab_download_url,
};

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::{PgLockExt, acquire_tx_advisory_locks};
use marquee_db::entities::{
    active_download_claims, download_client_tags, download_clients, indexers,
    tracked_download_episodes, tracked_downloads, version_target_tags, version_targets,
};
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::resolve_quality_name;
use marquee_domain::{DownloadClientId, DownloadProtocol, DownloadState, IndexerId, TagId};
use marquee_integrations::http::configured_env_proxy_url;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set};

use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};
use crate::events::DomainEvent;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::{AcquisitionService, SQL_IN_CHUNK_SIZE, clean_opt, validate_required_name};
use finalize::GrabFinalizeContext;
use submit::{SubmitClientError, category_for_media_type, load_client_tag_names, sanitize_info_hash};
use validation::load_and_validate_target_and_episodes;

impl AcquisitionService {
    /// Unified grab entry point used by interactive search, RSS sync, sweeps, and delayed release processing.
    pub async fn grab_release(
        &self,
        req: GrabReleaseRequest,
    ) -> Result<TrackedDownloadView, CoreError> {
        let enforce_concurrency_cap = !req.bypass_delay;
        self.grab_release_inner(req, None, enforce_concurrency_cap)
            .await
    }

    pub(super) async fn grab_release_inner(
        &self,
        req: GrabReleaseRequest,
        source_pending_grab_id: Option<i64>,
        enforce_concurrency_cap: bool,
    ) -> Result<TrackedDownloadView, CoreError> {
        if crate::media_fs::load_media_management_config(&self.config_store)
            .await?
            .read_only_mode
        {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; download grabs are blocked".to_string(),
            ));
        }

        let release_title = validate_required_name(&req.release_title, 512, "release_title")?;
        if req.size_bytes.is_some_and(|n| n < 0) {
            return Err(CoreError::validation(
                "size_bytes must be non-negative",
                Some("size_bytes"),
            ));
        }
        let info_hash_hint = sanitize_info_hash(req.info_hash.as_deref());
        let resolved_url = self
            .resolve_grab_url(req.indexer_id, &req.download_url)
            .await?;
        let download_url = resolved_url.as_str();
        validate_grab_download_url(req.protocol, download_url)?;

        let ep_ids_raw = dedup_episode_ids(&req.episode_ids);

        let (target, item, indexer_opt, eligible_clients) = {
            let conn = self.db.read().conn();
            let (target, item) =
                load_and_validate_target_and_episodes(conn, req.version_target_id, &ep_ids_raw)
                    .await?;

            let indexer_opt = match req.indexer_id {
                Some(iid) => {
                    let row = indexers::Entity::find_by_id(iid.as_i64())
                        .one(conn)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Indexer {} not found", iid.as_i64()))
                        })?;
                    Some(row)
                }
                None => None,
            };

            let preferred_client_id = req
                .download_client_id
                .map(DownloadClientId::as_i64)
                .or_else(|| indexer_opt.as_ref().and_then(|i| i.download_client_id));

            let eligible_clients = if let Some(cid) = preferred_client_id {
                let c = download_clients::Entity::find_by_id(cid)
                    .one(conn)
                    .await?
                    .ok_or_else(|| {
                        CoreError::NotFound(format!("Download client {cid} not found"))
                    })?;
                if !c.enabled {
                    return Err(CoreError::validation(
                        format!("Download client '{}' is disabled", c.name),
                        Some("download_client_id"),
                    ));
                }
                if c.protocol != req.protocol.as_str() {
                    return Err(CoreError::validation(
                        format!(
                            "Download client '{}' expects '{}' protocol, not '{}'",
                            c.name, c.protocol, req.protocol
                        ),
                        Some("download_client_id"),
                    ));
                }
                vec![c]
            } else {
                let target_tags: Vec<TagId> = version_target_tags::Entity::find()
                    .filter(version_target_tags::Column::VersionTargetId.eq(target.id))
                    .all(conn)
                    .await?
                    .into_iter()
                    .map(|r| TagId::new(r.tag_id))
                    .collect();
                let candidates = download_clients::Entity::find()
                    .filter(download_clients::Column::Enabled.eq(true))
                    .filter(download_clients::Column::Protocol.eq(req.protocol.as_str()))
                    .order_by_asc(download_clients::Column::Priority)
                    .order_by_asc(download_clients::Column::Id)
                    .all(conn)
                    .await?;
                let mut client_tags_map: HashMap<i64, Vec<TagId>> = HashMap::new();
                if !candidates.is_empty() {
                    let cids: Vec<i64> = candidates.iter().map(|c| c.id).collect();
                    for chunk in cids.chunks(SQL_IN_CHUNK_SIZE) {
                        for jt in download_client_tags::Entity::find()
                            .filter(
                                download_client_tags::Column::DownloadClientId
                                    .is_in(chunk.iter().copied()),
                            )
                            .all(conn)
                            .await?
                        {
                            client_tags_map
                                .entry(jt.download_client_id)
                                .or_default()
                                .push(TagId::new(jt.tag_id));
                        }
                    }
                }
                let ranked =
                    rank_download_clients_by_tags(candidates, &client_tags_map, &target_tags);
                if ranked.is_empty() {
                    return Err(CoreError::validation(
                        format!(
                            "No enabled '{}' download client configured matching target tags",
                            req.protocol
                        ),
                        Some("protocol"),
                    ));
                }
                ranked
            };

            (target, item, indexer_opt, eligible_clients)
        };

        let primary_client = &eligible_clients[0];
        let primary_category = category_for_media_type(primary_client, &item.media_type);
        let mut seed_ratio_limit = indexer_opt.as_ref().and_then(|i| i.seed_ratio_limit);
        let mut seed_time_limit_mins = indexer_opt.as_ref().and_then(|i| {
            if req.is_season_pack {
                i.season_pack_seed_time_mins.or(i.seed_time_limit_mins)
            } else {
                i.seed_time_limit_mins
            }
        });
        let auto_cfg: AutomationSettings = match self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
        {
            Ok(Some((_, v))) => v,
            Ok(None) => AutomationSettings::default(),
            Err(err) => {
                tracing::warn!(error = %err, "Failed loading automation settings during grab");
                AutomationSettings::default()
            }
        };
        let max_concurrent_cap = (enforce_concurrency_cap && auto_cfg.max_concurrent_downloads > 0)
            .then(|| u64::try_from(auto_cfg.max_concurrent_downloads.clamp(1, 100)).unwrap_or(100));
        if req.protocol == DownloadProtocol::Torrent
            && (seed_ratio_limit.is_none() || seed_time_limit_mins.is_none())
        {
            if seed_ratio_limit.is_none() {
                seed_ratio_limit = auto_cfg.default_seed_ratio_limit;
            }
            if seed_time_limit_mins.is_none() {
                seed_time_limit_mins = auto_cfg.default_seed_time_limit_mins;
            }
        }
        let claim_keys = build_claim_keys(target.id, &item.media_type, &ep_ids_raw);
        let effective_quality = clean_opt(req.quality.clone(), 64)
            .unwrap_or_else(|| resolve_quality_name(&parse_release_name(&release_title)));
        let indexer_name = clean_opt(req.indexer_name.clone(), 128)
            .or_else(|| indexer_opt.as_ref().map(|i| i.name.clone()));

        // Step A: Atomic claim lock + inserting tracked_downloads(state='submitting')
        let now = Utc::now().fixed_offset();
        let primary_client_id = primary_client.id;
        let target_id_raw = target.id;
        let media_item_id_raw = item.id;
        let mut claim_keys = claim_keys;
        claim_keys.sort();
        claim_keys.dedup();
        let (tracked_row, live_primary_client) = self
            .db
            .write_tx_retry(|tx| {
                let claim_keys = claim_keys.clone();
                let ep_ids_raw = ep_ids_raw.clone();
                let category = primary_category.clone();
                let release_title = release_title.clone();
                let indexer_name = indexer_name.clone();
                let quality = effective_quality.clone();
                let expected_proto = req.protocol;
                let indexer_id_raw = req.indexer_id.map(IndexerId::as_i64);
                let cf_score = req.custom_format_score;
                let size_bytes = req.size_bytes;
                let fallback_triggered = req.fallback_triggered;
                Box::pin(async move {
                    if max_concurrent_cap.is_some() {
                        acquire_tx_advisory_locks(tx, &["acquisition:concurrency_cap"]).await?;
                    }
                    // Canonical lock order: download_clients (SHARE) -> version_targets (UPDATE).
                    // Serializes with `delete_download_client` so the client cannot be deleted
                    // concurrently leaving this active tracked_download with client_id = NULL.
                    let Some(live_client) = download_clients::Entity::find_by_id(primary_client_id)
                        .lock_shared_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Download client {primary_client_id} not found"
                        )));
                    };
                    if !live_client.enabled {
                        return Err(CoreError::validation(
                            format!("Download client '{}' is disabled", live_client.name),
                            Some("download_client_id"),
                        ));
                    }
                    if live_client.protocol != expected_proto.as_str() {
                        return Err(CoreError::validation(
                            format!(
                                "Download client '{}' expects '{}' protocol, not '{}'",
                                live_client.name, live_client.protocol, expected_proto
                            ),
                            Some("download_client_id"),
                        ));
                    }
                    if version_targets::Entity::find_by_id(target_id_raw)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Version target {target_id_raw} not found"
                        )));
                    }
                    if let Some(cap) = max_concurrent_cap {
                        let active_count = tracked_downloads::Entity::find()
                            .filter(tracked_downloads::Column::State.is_in([
                                DownloadState::Submitting.as_str(),
                                DownloadState::Queued.as_str(),
                                DownloadState::Downloading.as_str(),
                            ]))
                            .count(tx)
                            .await?;
                        if active_count >= cap {
                            return Err(CoreError::Conflict(format!(
                                "Maximum concurrent downloads limit reached ({active_count}/{cap})"
                            )));
                        }
                    }

                    let row = tracked_downloads::ActiveModel {
                        client_id: Set(Some(live_client.id)),
                        external_id: Set(None),
                        protocol: Set(expected_proto.as_str().to_string()),
                        category: Set(Some(category)),
                        release_title: Set(release_title),
                        indexer_id: Set(indexer_id_raw),
                        indexer_name: Set(indexer_name),
                        media_item_id: Set(Some(media_item_id_raw)),
                        version_target_id: Set(Some(target_id_raw)),
                        quality: Set(Some(quality)),
                        custom_format_score: Set(cf_score),
                        size_bytes: Set(size_bytes),
                        state: Set(DownloadState::Submitting.as_str().to_string()),
                        status_message: Set(None),
                        retry_count: Set(0),
                        fallback_triggered: Set(fallback_triggered),
                        files_checked: Set(false),
                        stalled_since: Set(None),
                        grabbed_at: Set(now),
                        imported_at: Set(None),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_foreign_key_violation(&e) {
                            CoreError::NotFound(
                                "Target, episode, or indexer no longer exists".to_string(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    for chunk in ep_ids_raw.chunks(SQL_IN_CHUNK_SIZE) {
                        let models: Vec<tracked_download_episodes::ActiveModel> = chunk
                            .iter()
                            .map(|eid| tracked_download_episodes::ActiveModel {
                                tracked_download_id: Set(row.id),
                                episode_id: Set(*eid),
                            })
                            .collect();
                        tracked_download_episodes::Entity::insert_many(models)
                            .exec(tx)
                            .await
                            .map_err(|e| {
                                if is_foreign_key_violation(&e) {
                                    CoreError::NotFound(
                                        "Target, episode, or indexer no longer exists".to_string(),
                                    )
                                } else {
                                    CoreError::from(e)
                                }
                            })?;
                    }

                    for chunk in claim_keys.chunks(SQL_IN_CHUNK_SIZE) {
                        let models: Vec<active_download_claims::ActiveModel> = chunk
                            .iter()
                            .map(|key| active_download_claims::ActiveModel {
                                claim_key: Set(key.clone()),
                                tracked_download_id: Set(row.id),
                                created_at: Set(now),
                            })
                            .collect();
                        active_download_claims::Entity::insert_many(models)
                            .exec(tx)
                            .await
                            .map_err(|e| {
                                if is_unique_violation(&e) {
                                    CoreError::Conflict(
                                        "An active download claim already exists for this target or episode"
                                            .to_string(),
                                    )
                                } else {
                                    CoreError::from(e)
                                }
                            })?;
                    }

                    Ok::<_, CoreError>((row, live_client))
                })
            })
            .await?;

        // Step B: Submit download outside any DB transaction, failing over across eligible
        // unpinned clients on deterministic client rejection errors.
        let allow_insecure = indexer_opt
            .as_ref()
            .is_some_and(|i| i.allow_insecure_tls);
        let indexer_proxy_url = if indexer_opt.as_ref().is_some_and(|i| i.use_proxy) {
            configured_env_proxy_url()
        } else {
            None
        };

        // Step B: Prefetch payload once outside any DB transaction so failover never re-fetches
        // single-use tracker URLs or retries indexer 5xx errors across clients.
        let mut last_err: Option<CoreError> = None;
        let mut ambiguous_submit_err: Option<CoreError> = None;
        let mut chosen_client = live_primary_client.clone();
        let mut chosen_category = category_for_media_type(&live_primary_client, &item.media_type);
        let mut submitted_ext_id: Option<String> = None;
        let mut succeeded = false;

        match self
            .resolve_grab_payload(
                download_url,
                req.protocol,
                allow_insecure,
                indexer_proxy_url.as_deref(),
            )
            .await
        {
            Ok(resolved_payload) => {
                for (idx, cand) in eligible_clients.iter().enumerate() {
                    let live_cand = if idx == 0 {
                        live_primary_client.clone()
                    } else {
                        let cand_id = cand.id;
                        let tracked_id = tracked_row.id;
                        let expected_proto = req.protocol;
                        let media_type = item.media_type.clone();
                        let sw_now = Utc::now().fixed_offset();
                        match self
                            .db
                            .write_tx_retry(|tx| {
                                let media_type = media_type.clone();
                                Box::pin(async move {
                                    let Some(live_c) = download_clients::Entity::find_by_id(cand_id)
                                        .lock_shared_pg(tx)
                                        .one(tx)
                                        .await?
                                    else {
                                        return Ok::<_, CoreError>(None);
                                    };
                                    if !live_c.enabled
                                        || live_c.protocol != expected_proto.as_str()
                                    {
                                        return Ok::<_, CoreError>(None);
                                    }
                                    let Some(td_row) =
                                        tracked_downloads::Entity::find_by_id(tracked_id)
                                            .lock_exclusive_pg(tx)
                                            .one(tx)
                                            .await?
                                    else {
                                        return Err(CoreError::NotFound(
                                            "Tracked download vanished during failover".into(),
                                        ));
                                    };
                                    if td_row.state != DownloadState::Submitting.as_str() {
                                        return Err(CoreError::Conflict(
                                            "Tracked download state changed concurrently during failover"
                                                .into(),
                                        ));
                                    }
                                    let next_cat = category_for_media_type(&live_c, &media_type);
                                    let mut active: tracked_downloads::ActiveModel = td_row.into();
                                    active.client_id = Set(Some(live_c.id));
                                    active.category = Set(Some(next_cat));
                                    active.updated_at = Set(sw_now);
                                    active.update(tx).await?;
                                    Ok::<_, CoreError>(Some(live_c))
                                })
                            })
                            .await
                        {
                            Ok(Some(c)) => c,
                            Ok(None) => {
                                tracing::info!(
                                    tracked_download_id = tracked_row.id,
                                    skipped_client = %cand.name,
                                    "Skipping deleted, disabled, or protocol-mismatched failover client"
                                );
                                continue;
                            }
                            Err(err) => {
                                ambiguous_submit_err = Some(err);
                                break;
                            }
                        }
                    };
                    let category = category_for_media_type(&live_cand, &item.media_type);
                    let client_tag_names =
                        load_client_tag_names(self.db.read().conn(), live_cand.id)
                            .await
                            .unwrap_or_default();

                    match self
                        .submit_resolved_payload_to_client(
                            &live_cand,
                            &resolved_payload,
                            &release_title,
                            &category,
                            &client_tag_names,
                            req.protocol,
                            info_hash_hint.as_deref(),
                            seed_ratio_limit,
                            seed_time_limit_mins,
                            req.published_at,
                        )
                        .await
                    {
                        Ok(ext_id) => {
                            chosen_client = live_cand;
                            chosen_category = category;
                            submitted_ext_id = ext_id;
                            succeeded = true;
                            break;
                        }
                        Err(SubmitClientError::Ambiguous(err)) => {
                            tracing::warn!(
                                tracked_download_id = tracked_row.id,
                                client = %live_cand.name,
                                error = %err,
                                "Download client submission ended ambiguously; preserving submitting state and claims for recovery"
                            );
                            chosen_client = live_cand;
                            chosen_category = category;
                            ambiguous_submit_err = Some(err);
                            break;
                        }
                        Err(SubmitClientError::Deterministic(err)) => {
                            let can_failover = matches!(err, CoreError::External(_))
                                && idx + 1 < eligible_clients.len();
                            if can_failover {
                                tracing::warn!(
                                    tracked_download_id = tracked_row.id,
                                    failed_client = %live_cand.name,
                                    next_client = %eligible_clients[idx + 1].name,
                                    error = %err,
                                    "Download client grab failed; failing over to next eligible client"
                                );
                            }
                            chosen_client = live_cand;
                            chosen_category = category;
                            last_err = Some(err);
                            if !can_failover {
                                break;
                            }
                        }
                    }
                }
            }
            Err(err) => {
                last_err = Some(err);
            }
        }

        let ctx = GrabFinalizeContext {
            tracked_id: tracked_row.id,
            client_id: chosen_client.id,
            client_name: chosen_client.name,
            category: chosen_category,
            item_id: item.id,
            item_title: item.title,
            target_id: target.id,
            release_title,
            effective_quality,
            custom_format_score: req.custom_format_score,
            size_bytes: req.size_bytes,
            protocol: req.protocol,
            indexer_name,
            source_pending_grab_id,
        };

        // Step C: Finalize state in a short write_tx_retry. Never clear claims on ambiguous
        // post-send timeouts so `recover_stale_submitting` can reconcile against the client.
        if succeeded {
            self.finalize_grab_success(&ctx, submitted_ext_id).await
        } else if let Some(err) = ambiguous_submit_err {
            self.events.publish(DomainEvent::QueueUpdated);
            Err(err)
        } else {
            let err = last_err.unwrap_or_else(|| CoreError::External("Grab failed".to_string()));
            self.finalize_grab_failure(&ctx, &err).await;
            Err(err)
        }
    }
}

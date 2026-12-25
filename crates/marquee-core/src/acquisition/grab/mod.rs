//! Release grab execution (`AcquisitionService::grab_release`) and download-client submission.
//!
//! Owns client selection, payload resolution, `active_download_claims` / `tracked_downloads`
//! creation, and outbox notification dispatch. Does *not* own delay-profile holding
//! (`acquisition::grab::delayed`) or indexer searching (`acquisition::search`).
//! Invariants: honors Read-Only Safe Mode, resolves torrent/NZB HTTP payloads outside write TXs, and guards concurrent grabs with claims.

mod delayed;
mod types;
mod validation;

use marquee_db::PgLockExt;
pub use types::{
    DelayedProcessSummary, GrabOutcome, GrabReleaseRequest, PendingDelayedGrabView,
    TrackedDownloadView,
};

pub(crate) use types::model_to_tracked_view;
pub(crate) use validation::{
    build_claim_keys, dedup_episode_ids, select_delay_profile_for_media_type,
    select_download_client_by_tags, validate_grab_download_url,
};

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::{
    active_download_claims, activity_history, download_client_tags, download_clients, indexers,
    pending_delayed_grab_episodes, pending_delayed_grabs, tags, tracked_download_episodes,
    tracked_downloads, version_target_tags,
};
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::resolve_quality_name;
use marquee_domain::{
    ActivityEventType, DelayedGrabState, DownloadClientId, DownloadEvent, DownloadProtocol,
    DownloadState, EpisodeId, IndexerId, MediaItemId, TagId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{
    AddDownloadRequest, ResolvedNzbPayload, ResolvedTorrentPayload, extract_magnet_infohash,
    extract_torrent_infohash, resolve_nzb_payload_with_proxy, resolve_torrent_payload_with_proxy,
};
use marquee_integrations::http::{configured_env_proxy_url, redact_urls_in_text};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, Set,
};
use serde_json::json;

use crate::error::{CoreError, is_unique_violation};
use crate::events::DomainEvent;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::{AcquisitionService, SQL_IN_CHUNK_SIZE, clean_opt, validate_required_name};
use validation::{
    episodes_overlap, load_and_validate_target_and_episodes, validate_usenet_dns_target,
};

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
        let resolved_url = self
            .resolve_grab_url(req.indexer_id, &req.download_url)
            .await?;
        let download_url = resolved_url.as_str();
        validate_grab_download_url(req.protocol, download_url)?;

        let ep_ids_raw = dedup_episode_ids(&req.episode_ids);

        let (target, item, indexer_opt, client_row, client_tag_names) = {
            let conn = self.db.read().conn();
            let (target, item) =
                load_and_validate_target_and_episodes(conn, req.version_target_id, &ep_ids_raw)
                    .await?;

            let indexer_opt = match req.indexer_id {
                Some(iid) => indexers::Entity::find_by_id(iid.as_i64()).one(conn).await?,
                None => None,
            };

            let preferred_client_id = req
                .download_client_id
                .map(DownloadClientId::as_i64)
                .or_else(|| indexer_opt.as_ref().and_then(|i| i.download_client_id));

            let client_row = if let Some(cid) = preferred_client_id {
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
                c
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
                select_download_client_by_tags(candidates, &client_tags_map, &target_tags)
                    .ok_or_else(|| {
                        CoreError::validation(
                            format!(
                                "No enabled '{}' download client configured matching target tags",
                                req.protocol
                            ),
                            Some("protocol"),
                        )
                    })?
            };

            let client_tag_ids: Vec<i64> = download_client_tags::Entity::find()
                .filter(download_client_tags::Column::DownloadClientId.eq(client_row.id))
                .all(conn)
                .await?
                .into_iter()
                .map(|r| r.tag_id)
                .collect();
            let mut client_tag_names: Vec<String> = Vec::new();
            for chunk in client_tag_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for t in tags::Entity::find()
                    .filter(tags::Column::Id.is_in(chunk.iter().copied()))
                    .order_by_asc(tags::Column::Name)
                    .all(conn)
                    .await?
                {
                    client_tag_names.push(t.name);
                }
            }
            client_tag_names.sort();

            (target, item, indexer_opt, client_row, client_tag_names)
        };

        let category = match item.media_type.as_str() {
            "movie" => client_row.category_movies.clone(),
            "anime" => client_row.category_anime.clone(),
            _ => client_row.category_tv.clone(),
        };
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
                tracing::warn!(
                    error = %err,
                    "Failed loading automation settings during grab"
                );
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
        let tracked_row = self
            .db
            .write_tx(|tx| {
                let claim_keys = claim_keys.clone();
                let ep_ids_raw = ep_ids_raw.clone();
                let category = category.clone();
                let release_title = release_title.clone();
                let indexer_name = indexer_name.clone();
                let quality = effective_quality.clone();
                Box::pin(async move {
                    // Serialize with `delete_download_client` on PostgreSQL so the client cannot
                    // be deleted concurrently leaving this active tracked_download with client_id = NULL.
                    let Some(live_client) = download_clients::Entity::find_by_id(client_row.id)
                        .lock_shared_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Download client {} not found",
                            client_row.id
                        )));
                    };
                    if !live_client.enabled {
                        return Err(CoreError::validation(
                            format!("Download client '{}' is disabled", live_client.name),
                            Some("download_client_id"),
                        ));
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
                        client_id: Set(Some(client_row.id)),
                        external_id: Set(None),
                        protocol: Set(req.protocol.as_str().to_string()),
                        category: Set(Some(category)),
                        release_title: Set(release_title),
                        indexer_id: Set(req.indexer_id.map(IndexerId::as_i64)),
                        indexer_name: Set(indexer_name),
                        media_item_id: Set(Some(item.id)),
                        version_target_id: Set(Some(target.id)),
                        quality: Set(Some(quality)),
                        custom_format_score: Set(req.custom_format_score),
                        size_bytes: Set(req.size_bytes),
                        state: Set(DownloadState::Submitting.as_str().to_string()),
                        status_message: Set(None),
                        retry_count: Set(0),
                        fallback_triggered: Set(req.fallback_triggered),
                        files_checked: Set(false),
                        stalled_since: Set(None),
                        grabbed_at: Set(now),
                        imported_at: Set(None),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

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
                            .await?;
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

                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        // Step B: Submit download outside any DB transaction
        let allow_insecure = indexer_opt
            .as_ref()
            .is_some_and(|i| i.allow_insecure_tls);
        let indexer_proxy_url = if indexer_opt.as_ref().is_some_and(|i| i.use_proxy) {
            configured_env_proxy_url()
        } else {
            None
        };
        let submit_res = self
            .submit_to_client(
                &client_row,
                download_url,
                &release_title,
                &category,
                &client_tag_names,
                req.protocol,
                req.info_hash.as_deref(),
                allow_insecure,
                indexer_proxy_url.as_deref(),
                seed_ratio_limit,
                seed_time_limit_mins,
                req.published_at,
            )
            .await;

        // Step C: Finalize state in a short write_tx
        let finalize_now = Utc::now().fixed_offset();
        let primary_ep_id = ep_ids_raw.first().copied();
        match submit_res {
            Ok(ext_id) => {
                let next_state = DownloadState::Submitting
                    .transition(DownloadEvent::Submitted)
                    .map_err(|e| CoreError::Internal(e.into()))?;
                let updated = self
                    .db
                    .write_tx(|tx| {
                        let ext_id = ext_id.clone();
                        let release_title = release_title.clone();
                        let effective_quality = effective_quality.clone();
                        let indexer_name = indexer_name.clone();
                        let client_name = client_row.name.clone();
                        let item_title = item.title.clone();
                        let category = category.clone();
                        let ep_ids_tx = ep_ids_raw.clone();
                        Box::pin(async move {
                            let Some(row) = tracked_downloads::Entity::find_by_id(tracked_row.id)
                                .one(tx)
                                .await?
                            else {
                                return Err(CoreError::NotFound(
                                    "Tracked download vanished during submission".into(),
                                ));
                            };
                            let mut active: tracked_downloads::ActiveModel = row.into();
                            active.external_id = Set(ext_id.clone());
                            active.state = Set(next_state.as_str().to_string());
                            active.updated_at = Set(finalize_now);
                            let saved = active.update(tx).await?;

                            activity_history::ActiveModel {
                                event_type: Set(ActivityEventType::Grabbed.as_str().to_string()),
                                media_item_id: Set(Some(item.id)),
                                version_target_id: Set(Some(target.id)),
                                episode_id: Set(primary_ep_id),
                                tracked_download_id: Set(Some(saved.id)),
                                source_title: Set(release_title.clone()),
                                quality: Set(Some(effective_quality.clone())),
                                custom_format_score: Set(req.custom_format_score),
                                protocol: Set(Some(req.protocol.as_str().to_string())),
                                indexer_name: Set(indexer_name.clone()),
                                download_client_name: Set(Some(client_name.clone())),
                                details_json: Set(json!({
                                    "category": category,
                                    "external_id": ext_id,
                                    "size_bytes": req.size_bytes,
                                })
                                .to_string()),
                                created_at: Set(finalize_now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;

                            OutboxDispatcher::enqueue_in_tx(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                    dedup_key: None,
                                    payload: json!({
                                        "event": "on_grab",
                                        "media_item_id": MediaItemId::new(item.id),
                                        "version_target_id": VersionTargetId::new(target.id),
                                        "tracked_download_id": TrackedDownloadId::new(saved.id),
                                        "title": item_title,
                                        "release_title": release_title,
                                        "quality": effective_quality,
                                        "protocol": req.protocol,
                                        "indexer": indexer_name,
                                        "client": client_name,
                                    }),
                                },
                            )
                            .await?;

                            // Atomically mark the source delayed grab as Grabbed in the same tx.
                            if let Some(src_id) = source_pending_grab_id {
                                let res = pending_delayed_grabs::Entity::update_many()
                                    .col_expr(
                                        pending_delayed_grabs::Column::State,
                                        sea_orm::sea_query::Expr::value(
                                            DelayedGrabState::Grabbed.as_str(),
                                        ),
                                    )
                                    .col_expr(
                                        pending_delayed_grabs::Column::UpdatedAt,
                                        sea_orm::sea_query::Expr::value(finalize_now),
                                    )
                                    .filter(pending_delayed_grabs::Column::Id.eq(src_id))
                                    .filter(
                                        pending_delayed_grabs::Column::State
                                            .eq(DelayedGrabState::Pending.as_str()),
                                    )
                                    .exec(tx)
                                    .await?;
                                if res.rows_affected == 0 {
                                    tracing::debug!(
                                        pending_grab_id = src_id,
                                        "Delayed grab state changed concurrently"
                                    );
                                }
                            }

                            // Supersede any overlapping pending delayed grabs for this target.
                            let pending_rows = pending_delayed_grabs::Entity::find()
                                .filter(
                                    pending_delayed_grabs::Column::VersionTargetId.eq(target.id),
                                )
                                .filter(
                                    pending_delayed_grabs::Column::State
                                        .eq(DelayedGrabState::Pending.as_str()),
                                )
                                .all(tx)
                                .await?;
                            let pending_ids: Vec<i64> = pending_rows
                                .iter()
                                .map(|p| p.id)
                                .filter(|id| Some(*id) != source_pending_grab_id)
                                .collect();
                            if !pending_ids.is_empty() {
                                let mut pend_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
                                for chunk in pending_ids.chunks(SQL_IN_CHUNK_SIZE) {
                                    for j in pending_delayed_grab_episodes::Entity::find()
                                        .filter(
                                            pending_delayed_grab_episodes::Column::PendingGrabId
                                                .is_in(chunk.iter().copied()),
                                        )
                                        .all(tx)
                                        .await?
                                    {
                                        pend_ep_map
                                            .entry(j.pending_grab_id)
                                            .or_default()
                                            .push(j.episode_id);
                                    }
                                }
                                let mut supersede_ids = Vec::new();
                                for pid in pending_ids {
                                    let p_eps =
                                        pend_ep_map.get(&pid).map(Vec::as_slice).unwrap_or(&[]);
                                    if episodes_overlap(p_eps, &ep_ids_tx) {
                                        supersede_ids.push(pid);
                                    }
                                }
                                for chunk in supersede_ids.chunks(SQL_IN_CHUNK_SIZE) {
                                    pending_delayed_grabs::Entity::update_many()
                                        .col_expr(
                                            pending_delayed_grabs::Column::State,
                                            sea_orm::sea_query::Expr::value(
                                                DelayedGrabState::Superseded.as_str(),
                                            ),
                                        )
                                        .col_expr(
                                            pending_delayed_grabs::Column::UpdatedAt,
                                            sea_orm::sea_query::Expr::value(finalize_now),
                                        )
                                        .filter(
                                            pending_delayed_grabs::Column::Id
                                                .is_in(chunk.iter().copied()),
                                        )
                                        .filter(
                                            pending_delayed_grabs::Column::State
                                                .eq(DelayedGrabState::Pending.as_str()),
                                        )
                                        .exec(tx)
                                        .await?;
                                }
                            }

                            Ok::<_, CoreError>(saved)
                        })
                    })
                    .await?;

                self.events.publish(DomainEvent::QueueUpdated);
                Ok(model_to_tracked_view(
                    updated,
                    ep_ids_raw.into_iter().map(EpisodeId::new).collect(),
                ))
            }
            Err(err) => {
                let err_msg = redact_urls_in_text(&err.to_string());
                let fail_state = DownloadState::Submitting
                    .transition(DownloadEvent::SubmitFailed)
                    .map_err(|e| CoreError::Internal(e.into()))?;
                if let Err(cleanup_err) = self
                    .db
                    .write_tx(|tx| {
                        let err_msg = err_msg.clone();
                        let release_title = release_title.clone();
                        let effective_quality = effective_quality.clone();
                        let indexer_name = indexer_name.clone();
                        let client_name = client_row.name.clone();
                        Box::pin(async move {
                            if let Some(row) = tracked_downloads::Entity::find_by_id(tracked_row.id)
                                .one(tx)
                                .await?
                            {
                                let mut active: tracked_downloads::ActiveModel = row.into();
                                active.state = Set(fail_state.as_str().to_string());
                                active.status_message = Set(Some(err_msg.clone()));
                                active.updated_at = Set(finalize_now);
                                active.update(tx).await?;
                            }
                            active_download_claims::Entity::delete_many()
                                .filter(
                                    active_download_claims::Column::TrackedDownloadId
                                        .eq(tracked_row.id),
                                )
                                .exec(tx)
                                .await?;
                            activity_history::ActiveModel {
                                event_type: Set(ActivityEventType::Failed.as_str().to_string()),
                                media_item_id: Set(Some(item.id)),
                                version_target_id: Set(Some(target.id)),
                                episode_id: Set(primary_ep_id),
                                tracked_download_id: Set(Some(tracked_row.id)),
                                source_title: Set(release_title),
                                quality: Set(Some(effective_quality)),
                                custom_format_score: Set(req.custom_format_score),
                                protocol: Set(Some(req.protocol.as_str().to_string())),
                                indexer_name: Set(indexer_name),
                                download_client_name: Set(Some(client_name)),
                                details_json: Set(json!({ "reason": err_msg }).to_string()),
                                created_at: Set(finalize_now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await
                {
                    tracing::warn!(
                        tracked_download_id = tracked_row.id,
                        error = %cleanup_err,
                        "Failed to release claim and record grab submission failure"
                    );
                }

                self.events.publish(DomainEvent::DownloadFailed {
                    tracked_download_id: TrackedDownloadId::new(tracked_row.id),
                    media_item_id: Some(MediaItemId::new(item.id)),
                    title: release_title,
                    reason: err_msg,
                });
                self.events.publish(DomainEvent::QueueUpdated);
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn submit_to_client(
        &self,
        client_row: &download_clients::Model,
        download_url: &str,
        release_title: &str,
        category: &str,
        client_tags: &[String],
        protocol: DownloadProtocol,
        info_hash_hint: Option<&str>,
        allow_insecure_tls: bool,
        indexer_proxy_url: Option<&str>,
        seed_ratio_limit: Option<f64>,
        seed_time_limit_mins: Option<i32>,
        published_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Option<String>, CoreError> {
        let client = self.build_client_adapter(client_row)?;
        let (final_url, torrent_bytes, nzb_bytes, extracted_hash) =
            if protocol == DownloadProtocol::Torrent {
                match resolve_torrent_payload_with_proxy(
                    &self.http_factory,
                    download_url,
                    allow_insecure_tls,
                    indexer_proxy_url,
                )
                .await
                {
                    Ok(ResolvedTorrentPayload::TorrentBytes(bytes)) => {
                        let h = extract_torrent_infohash(&bytes);
                        (download_url.to_string(), Some(bytes), None, h)
                    }
                    Ok(ResolvedTorrentPayload::Url(url)) => {
                        let h = extract_magnet_infohash(&url);
                        (url, None, None, h)
                    }
                    Err(err) => {
                        let safe_err = redact_urls_in_text(&err.to_string());
                        if is_permanent_torrent_url_error(&safe_err) {
                            return Err(CoreError::validation(
                                format!("Blocked download URL: {safe_err}"),
                                Some("download_url"),
                            ));
                        }
                        return Err(CoreError::External(format!(
                            "Transient failure resolving torrent payload: {safe_err}"
                        )));
                    }
                }
            } else {
                if indexer_proxy_url.is_none() {
                    validate_usenet_dns_target(download_url).await?;
                }
                match resolve_nzb_payload_with_proxy(
                    &self.http_factory,
                    download_url,
                    allow_insecure_tls,
                    indexer_proxy_url,
                )
                .await
                {
                    Ok(ResolvedNzbPayload::NzbBytes(bytes)) => {
                        (download_url.to_string(), None, Some(bytes), None)
                    }
                    Ok(ResolvedNzbPayload::Url(url)) => (url, None, None, None),
                    Err(err) => {
                        let safe_err = redact_urls_in_text(&err.to_string());
                        if is_permanent_torrent_url_error(&safe_err) {
                            return Err(CoreError::validation(
                                format!("Blocked download URL: {safe_err}"),
                                Some("download_url"),
                            ));
                        }
                        return Err(CoreError::External(format!(
                            "Transient failure resolving NZB payload: {safe_err}"
                        )));
                    }
                }
            };

        let mut options: marquee_domain::DownloadClientOptions =
            serde_json::from_str(&client_row.options_json).unwrap_or_default();
        options.normalize();
        let is_recent = published_at.map(|pub_dt| {
            (chrono::Utc::now() - pub_dt).num_days() < i64::from(options.effective_recent_age_days())
        });
        let add_res = client
            .add(&AddDownloadRequest {
                download_url: final_url.clone(),
                torrent_bytes,
                nzb_bytes,
                title: release_title.to_string(),
                category: category.to_string(),
                tags: client_tags.to_vec(),
                paused: client_row.add_paused,
                seed_ratio_limit,
                seed_time_limit_mins,
                options,
                is_recent,
            })
            .await
            .map_err(|e| {
                CoreError::External(format!(
                    "Download client '{}' rejected grab: {}",
                    client_row.name,
                    redact_urls_in_text(&e.to_string())
                ))
            })?;

        let ext_id = add_res
            .external_id
            .or(extracted_hash)
            .or_else(|| info_hash_hint.map(str::to_string))
            .or_else(|| extract_magnet_infohash(&final_url));

        Ok(ext_id)
    }
}

/// Classify `resolve_torrent_payload` errors into permanent validation/SSRF failures versus
/// transient HTTP/network/client errors so delayed grabs only cancel on permanent failures.
fn is_permanent_torrent_url_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("blocked")
        || lower.contains("restricted")
        || lower.contains("cloud metadata")
        || lower.contains("link-local")
        || lower.contains("ssrf")
        || lower.contains("unsupported")
        || lower.contains("control character")
        || lower.contains("missing host")
        || lower.contains("cannot be empty")
        || lower.contains("invalid download_url")
        || lower.contains("invalid url")
        || lower.contains("invalid magnet")
        || lower.contains("magnet url must contain")
        || lower.contains("omitted location")
        || lower.contains("redirect hops")
        || lower.contains("invalid scheme")
}

#[cfg(test)]
mod tests {
    use super::is_permanent_torrent_url_error;

    #[test]
    fn torrent_url_error_classification_separates_permanent_from_transient() {
        assert!(is_permanent_torrent_url_error(
            "Blocked torrent URL targeting restricted cloud metadata/link-local address"
        ));
        assert!(is_permanent_torrent_url_error(
            "Torrent download URL exceeded 5 redirect hops without resolving"
        ));
        assert!(is_permanent_torrent_url_error(
            "Unsupported scheme 'file' in download URL"
        ));
        assert!(is_permanent_torrent_url_error(
            "Torrent download redirect response omitted Location header"
        ));
        assert!(!is_permanent_torrent_url_error(
            "HTTP 503 Service Unavailable fetching torrent payload"
        ));
        assert!(!is_permanent_torrent_url_error(
            "operation timed out connecting to indexer"
        ));
    }
}

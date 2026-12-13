use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Duration, Utc};
use marquee_db::entities::{
    active_download_claims, activity_history, download_client_tags, download_clients, episodes,
    indexers, media_file_episodes, media_files, media_items, pending_delayed_grab_episodes,
    pending_delayed_grabs, tags, tracked_download_episodes, tracked_downloads,
    version_target_episodes, version_target_tags, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::quality::{effective_quality_rank, resolve_quality_name};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{
    ActivityEventType, DelayedGrabState, DownloadClientId, DownloadEvent, DownloadProtocol,
    DownloadState, EpisodeId, IndexerId, MediaItemId, PendingDelayedGrabId, QualityProfileId,
    TagId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{
    AddDownloadRequest, ResolvedTorrentPayload, extract_magnet_infohash, extract_torrent_infohash,
    resolve_torrent_payload,
};
use marquee_integrations::http::{
    is_blocked_metadata_ip, redact_urls_in_text, reject_cloud_metadata_url,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use secrecy::ExposeSecret;
use serde::Serialize;
use serde_json::json;

use crate::error::{CoreError, is_unique_violation};
use crate::events::DomainEvent;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use crate::quality::{DelayProfileView, PreferredProtocol};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::{AcquisitionService, aad_pending_grab, clean_opt};

#[derive(Debug, Clone)]
pub struct GrabReleaseRequest {
    pub version_target_id: VersionTargetId,
    pub episode_ids: Vec<EpisodeId>,
    pub release_title: String,
    pub download_url: String,
    pub protocol: DownloadProtocol,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub download_client_id: Option<DownloadClientId>,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub published_at: Option<DateTime<Utc>>,
    pub info_hash: Option<String>,
    pub is_season_pack: bool,
    pub bypass_delay: bool,
}

/// Arr-style download client tag routing (candidates pre-sorted by priority, id):
/// 1. Prefer the highest-priority enabled client whose tags overlap with `target_tags`.
/// 2. Otherwise fall back to the highest-priority untagged client.
///
/// Clients with tags that do not overlap `target_tags` are never selected.
pub(crate) fn select_download_client_by_tags(
    candidates: Vec<download_clients::Model>,
    client_tags: &HashMap<i64, Vec<TagId>>,
    target_tags: &[TagId],
) -> Option<download_clients::Model> {
    if !target_tags.is_empty()
        && let Some(pos) = candidates.iter().position(|c| {
            client_tags
                .get(&c.id)
                .is_some_and(|tags| !tags.is_empty() && tags.iter().any(|t| target_tags.contains(t)))
        })
    {
        return Some(candidates.into_iter().nth(pos).unwrap());
    }
    candidates.into_iter().find(|c| {
        client_tags
            .get(&c.id)
            .is_none_or(|tags| tags.is_empty())
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackedDownloadView {
    pub id: TrackedDownloadId,
    pub client_id: DownloadClientId,
    pub external_id: Option<String>,
    pub protocol: DownloadProtocol,
    pub category: Option<String>,
    pub release_title: String,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub state: DownloadState,
    pub status_message: Option<String>,
    pub retry_count: i32,
    pub fallback_triggered: bool,
    pub files_checked: bool,
    pub episode_ids: Vec<EpisodeId>,
    pub stalled_since: Option<DateTime<Utc>>,
    pub grabbed_at: DateTime<Utc>,
    pub imported_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingDelayedGrabView {
    pub id: PendingDelayedGrabId,
    pub delay_profile_id: Option<i64>,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub indexer_id: Option<IndexerId>,
    pub indexer_name: Option<String>,
    pub protocol: DownloadProtocol,
    pub release_title: String,
    pub quality: Option<String>,
    pub custom_format_score: Option<i32>,
    pub size_bytes: Option<i64>,
    pub reason: String,
    pub state: DelayedGrabState,
    pub episode_ids: Vec<EpisodeId>,
    pub published_at: DateTime<Utc>,
    pub grab_after_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum GrabOutcome {
    Grabbed(TrackedDownloadView),
    Delayed(PendingDelayedGrabView),
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DelayedProcessSummary {
    pub checked: usize,
    pub grabbed: usize,
    pub failed: usize,
    pub skipped: usize,
}

impl AcquisitionService {
    /// Unified grab entry point used by interactive search, RSS sync, sweeps, and delayed release processing.
    pub async fn grab_release(
        &self,
        req: GrabReleaseRequest,
    ) -> Result<TrackedDownloadView, CoreError> {
        self.grab_release_inner(req, None).await
    }

    async fn grab_release_inner(
        &self,
        req: GrabReleaseRequest,
        source_pending_grab_id: Option<i64>,
    ) -> Result<TrackedDownloadView, CoreError> {
        let release_title = req.release_title.trim();
        if release_title.is_empty() || release_title.len() > 512 {
            return Err(CoreError::validation(
                "release_title must be between 1 and 512 characters",
                Some("release_title"),
            ));
        }
        let resolved_url = self
            .resolve_grab_url(req.indexer_id, &req.download_url)
            .await?;
        let download_url = resolved_url.as_str();
        if download_url.is_empty() {
            return Err(CoreError::validation(
                "download_url cannot be empty",
                Some("download_url"),
            ));
        }
        validate_grab_download_url(req.protocol, download_url)?;

        let ep_ids_raw: Vec<i64> = req
            .episode_ids
            .iter()
            .map(|e| e.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let (target, item, indexer_opt, client_row, client_tag_names) = {
            let conn = self.db.read().conn();
            let target = version_targets::Entity::find_by_id(req.version_target_id.as_i64())
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!(
                        "Version target {} not found",
                        req.version_target_id.as_i64()
                    ))
                })?;
            let item = media_items::Entity::find_by_id(target.media_item_id)
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Media item {} not found", target.media_item_id))
                })?;

            if item.media_type == "movie" {
                if !ep_ids_raw.is_empty() {
                    return Err(CoreError::validation(
                        "Movie grabs cannot specify episode_ids",
                        Some("episode_ids"),
                    ));
                }
            } else {
                if ep_ids_raw.is_empty() {
                    return Err(CoreError::validation(
                        "Series/anime grabs must specify at least one episode_id",
                        Some("episode_ids"),
                    ));
                }
                let count = episodes::Entity::find()
                    .filter(episodes::Column::Id.is_in(ep_ids_raw.clone()))
                    .filter(episodes::Column::MediaItemId.eq(item.id))
                    .count(conn)
                    .await?;
                if count as usize != ep_ids_raw.len() {
                    return Err(CoreError::validation(
                        "One or more episode_ids do not belong to the target's media item",
                        Some("episode_ids"),
                    ));
                }
            }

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
                    for jt in download_client_tags::Entity::find()
                        .filter(download_client_tags::Column::DownloadClientId.is_in(cids))
                        .all(conn)
                        .await?
                    {
                        client_tags_map
                            .entry(jt.download_client_id)
                            .or_default()
                            .push(TagId::new(jt.tag_id));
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
            let client_tag_names: Vec<String> = if client_tag_ids.is_empty() {
                Vec::new()
            } else {
                tags::Entity::find()
                    .filter(tags::Column::Id.is_in(client_tag_ids))
                    .order_by_asc(tags::Column::Name)
                    .all(conn)
                    .await?
                    .into_iter()
                    .map(|t| t.name)
                    .collect()
            };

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
        if req.protocol == DownloadProtocol::Torrent
            && (seed_ratio_limit.is_none() || seed_time_limit_mins.is_none())
        {
            let auto_cfg: AutomationSettings = self
                .config_store
                .get_json(CONFIG_KEY_AUTOMATION)
                .await
                .ok()
                .flatten()
                .map(|(_, v)| v)
                .unwrap_or_default();
            if seed_ratio_limit.is_none() {
                seed_ratio_limit = auto_cfg.default_seed_ratio_limit;
            }
            if seed_time_limit_mins.is_none() {
                seed_time_limit_mins = auto_cfg.default_seed_time_limit_mins;
            }
        }
        let claim_keys = build_claim_keys(target.id, &item.media_type, &ep_ids_raw);
        let effective_quality = clean_opt(req.quality.clone(), 64)
            .unwrap_or_else(|| resolve_quality_name(&parse_release_name(release_title)));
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
                let release_title = release_title.to_string();
                let indexer_name = indexer_name.clone();
                let quality = effective_quality.clone();
                Box::pin(async move {
                    let row = tracked_downloads::ActiveModel {
                        client_id: Set(client_row.id),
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
                        fallback_triggered: Set(false),
                        files_checked: Set(false),
                        stalled_since: Set(None),
                        grabbed_at: Set(now),
                        imported_at: Set(None),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    for eid in &ep_ids_raw {
                        tracked_download_episodes::ActiveModel {
                            tracked_download_id: Set(row.id),
                            episode_id: Set(*eid),
                        }
                        .insert(tx)
                        .await?;
                    }

                    for key in claim_keys {
                        active_download_claims::ActiveModel {
                            claim_key: Set(key),
                            tracked_download_id: Set(row.id),
                            created_at: Set(now),
                        }
                        .insert(tx)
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
        let submit_res = self
            .submit_to_client(
                &client_row,
                download_url,
                release_title,
                &category,
                &client_tag_names,
                req.protocol,
                req.info_hash.as_deref(),
                allow_insecure,
                seed_ratio_limit,
                seed_time_limit_mins,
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
                        let release_title = release_title.to_string();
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
                                details_json: Set(
                                    json!({
                                        "category": category,
                                        "external_id": ext_id,
                                        "size_bytes": req.size_bytes,
                                    })
                                    .to_string(),
                                ),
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

                            // Supersede any overlapping pending delayed grabs for this target.
                            let pending_rows = pending_delayed_grabs::Entity::find()
                                .filter(pending_delayed_grabs::Column::VersionTargetId.eq(target.id))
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
                                for j in pending_delayed_grab_episodes::Entity::find()
                                    .filter(
                                        pending_delayed_grab_episodes::Column::PendingGrabId
                                            .is_in(pending_ids.clone()),
                                    )
                                    .all(tx)
                                    .await?
                                {
                                    pend_ep_map
                                        .entry(j.pending_grab_id)
                                        .or_default()
                                        .push(j.episode_id);
                                }
                                let mut supersede_ids = Vec::new();
                                for pid in pending_ids {
                                    let p_eps = pend_ep_map.get(&pid).map(Vec::as_slice).unwrap_or(&[]);
                                    if episodes_overlap(p_eps, &ep_ids_tx) {
                                        supersede_ids.push(pid);
                                    }
                                }
                                if !supersede_ids.is_empty() {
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
                                        .filter(pending_delayed_grabs::Column::Id.is_in(supersede_ids))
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
                let _ = self
                    .db
                    .write_tx(|tx| {
                        let err_msg = err_msg.clone();
                        let release_title = release_title.to_string();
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
                    .await;

                self.events.publish(DomainEvent::DownloadFailed {
                    tracked_download_id: TrackedDownloadId::new(tracked_row.id),
                    media_item_id: Some(MediaItemId::new(item.id)),
                    title: release_title.to_string(),
                    reason: err_msg.clone(),
                });
                self.events.publish(DomainEvent::QueueUpdated);
                Err(err)
            }
        }
    }

    /// Evaluate Delay Profiles before grabbing: either submits immediately or records an encrypted delayed hold.
    pub async fn hold_or_grab_release(
        &self,
        mut req: GrabReleaseRequest,
    ) -> Result<GrabOutcome, CoreError> {
        req.download_url = self
            .resolve_grab_url(req.indexer_id, &req.download_url)
            .await?;
        if req.bypass_delay {
            let td = self.grab_release(req).await?;
            return Ok(GrabOutcome::Grabbed(td));
        }

        let (target, profile_id_opt, tag_ids) = {
            let conn = self.db.read().conn();
            let target = version_targets::Entity::find_by_id(req.version_target_id.as_i64())
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!(
                        "Version target {} not found",
                        req.version_target_id.as_i64()
                    ))
                })?;
            let tags = version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.eq(target.id))
                .all(conn)
                .await?
                .into_iter()
                .map(|r| TagId::new(r.tag_id))
                .collect::<Vec<_>>();
            (target.clone(), target.quality_profile_id.map(QualityProfileId::new), tags)
        };

        let delay_profiles = self.quality.list_delay_profiles().await?;
        let Some(dp) = select_delay_profile(&delay_profiles, &tag_ids) else {
            let td = self.grab_release(req).await?;
            return Ok(GrabOutcome::Grabbed(td));
        };

        let effective_quality = req
            .quality
            .clone()
            .unwrap_or_else(|| resolve_quality_name(&parse_release_name(&req.release_title)));
        let cf_score = req.custom_format_score.unwrap_or(0);

        let highest_quality_bypass = if dp.bypass_if_highest_quality
            && let Some(pid) = profile_id_opt
            && let Ok(prof) = self.quality.get_domain_profile(pid).await
        {
            let best_allowed_rank = prof
                .qualities
                .iter()
                .filter(|q| q.allowed)
                .filter_map(|q| effective_quality_rank(&prof.qualities, &q.name))
                .min();
            let cand_rank = effective_quality_rank(&prof.qualities, &effective_quality);
            best_allowed_rank.is_some() && cand_rank == best_allowed_rank
        } else {
            false
        };

        let cf_bypass = dp
            .bypass_if_above_cf_score
            .is_some_and(|threshold| cf_score >= threshold);

        let delay_mins = if highest_quality_bypass || cf_bypass {
            0i64
        } else {
            compute_delay_minutes(dp, req.protocol)
        };

        let now = Utc::now();
        let published_at = req.published_at.unwrap_or(now);
        let mut grab_after_at = published_at + Duration::minutes(delay_mins);
        if req.protocol == DownloadProtocol::Usenet && dp.min_usenet_age_mins > 0 {
            let min_age_at = published_at + Duration::minutes(i64::from(dp.min_usenet_age_mins));
            if min_age_at > grab_after_at {
                grab_after_at = min_age_at;
            }
        }

        if grab_after_at <= now {
            let td = self.grab_release(req).await?;
            return Ok(GrabOutcome::Grabbed(td));
        }

        let ep_ids_raw: Vec<i64> = req
            .episode_ids
            .iter()
            .map(|e| e.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        validate_grab_download_url(req.protocol, req.download_url.trim())?;
        let url_plain = req.download_url.trim().to_string();
        let reason = format!(
            "Delayed by profile '{}' ({} delay -> grab after {})",
            dp.name,
            req.protocol,
            grab_after_at.to_rfc3339()
        );
        let domain_prof = match profile_id_opt {
            Some(pid) => self.quality.get_domain_profile(pid).await.ok(),
            None => None,
        };
        let cand_tier_rank = domain_prof
            .as_ref()
            .and_then(|p| effective_quality_rank(&p.qualities, &effective_quality))
            .unwrap_or(usize::MAX);

        let dp_id = dp.id.as_i64();
        let now_fixed = now.fixed_offset();
        let info_hash_opt = clean_opt(req.info_hash.clone(), 128);
        let secret_key = self.secret_key.clone();
        let view = self
            .db
            .write_tx(|tx| {
                let url_plain = url_plain.clone();
                let reason = reason.clone();
                let ep_ids_raw = ep_ids_raw.clone();
                let effective_quality = effective_quality.clone();
                let indexer_name = clean_opt(req.indexer_name.clone(), 128);
                let release_title = req.release_title.trim().chars().take(512).collect::<String>();
                let domain_prof = domain_prof.clone();
                let info_hash_opt = info_hash_opt.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    if tx.get_database_backend() == sea_orm::DatabaseBackend::Postgres {
                        let _ = version_targets::Entity::find_by_id(target.id)
                            .lock_exclusive()
                            .one(tx)
                            .await?;
                    }
                    let existing_pending = pending_delayed_grabs::Entity::find()
                        .filter(pending_delayed_grabs::Column::VersionTargetId.eq(target.id))
                        .filter(
                            pending_delayed_grabs::Column::State
                                .eq(DelayedGrabState::Pending.as_str()),
                        )
                        .all(tx)
                        .await?;

                    let existing_ids: Vec<i64> = existing_pending.iter().map(|p| p.id).collect();
                    let mut existing_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
                    if !existing_ids.is_empty() {
                        for j in pending_delayed_grab_episodes::Entity::find()
                            .filter(
                                pending_delayed_grab_episodes::Column::PendingGrabId
                                    .is_in(existing_ids),
                            )
                            .all(tx)
                            .await?
                        {
                            existing_ep_map
                                .entry(j.pending_grab_id)
                                .or_default()
                                .push(j.episode_id);
                        }
                    }

                    for prev in existing_pending {
                        let mut prev_eps = existing_ep_map.remove(&prev.id).unwrap_or_default();
                        prev_eps.sort_unstable();
                        if !episodes_overlap(&prev_eps, &ep_ids_raw) {
                            continue;
                        }
                        let prev_rank = domain_prof
                            .as_ref()
                            .and_then(|p| {
                                prev.quality
                                    .as_deref()
                                    .and_then(|q| effective_quality_rank(&p.qualities, q))
                            })
                            .unwrap_or(usize::MAX);
                        let prev_cf = prev.custom_format_score.unwrap_or(0);
                        // Existing hold is strictly better or equal -> keep existing hold
                        if prev_rank < cand_tier_rank
                            || (prev_rank == cand_tier_rank && prev_cf >= cf_score)
                        {
                            return Ok::<_, CoreError>(model_to_delayed_view(
                                prev,
                                prev_eps.into_iter().map(EpisodeId::new).collect(),
                            ));
                        }
                        // Candidate is better -> supersede previous hold
                        let mut active: pending_delayed_grabs::ActiveModel = prev.into();
                        active.state = Set(DelayedGrabState::Superseded.as_str().to_string());
                        active.updated_at = Set(now_fixed);
                        active.update(tx).await?;
                    }

                    let inserted = pending_delayed_grabs::ActiveModel {
                        delay_profile_id: Set(Some(dp_id)),
                        media_item_id: Set(target.media_item_id),
                        version_target_id: Set(target.id),
                        indexer_id: Set(req.indexer_id.map(IndexerId::as_i64)),
                        indexer_name: Set(indexer_name),
                        protocol: Set(req.protocol.as_str().to_string()),
                        release_title: Set(release_title),
                        download_url_enc: Set(String::new()),
                        quality: Set(Some(effective_quality)),
                        custom_format_score: Set(req.custom_format_score),
                        size_bytes: Set(req.size_bytes),
                        info_hash: Set(info_hash_opt),
                        reason: Set(reason),
                        published_at: Set(published_at.fixed_offset()),
                        grab_after_at: Set(grab_after_at.fixed_offset()),
                        state: Set(DelayedGrabState::Pending.as_str().to_string()),
                        created_at: Set(now_fixed),
                        updated_at: Set(now_fixed),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let url_enc = secret_key.encrypt_with_aad(&url_plain, &aad_pending_grab(inserted.id))?;
                    let mut active_enc: pending_delayed_grabs::ActiveModel = inserted.into();
                    active_enc.download_url_enc = Set(url_enc);
                    let inserted = active_enc.update(tx).await?;

                    for eid in &ep_ids_raw {
                        pending_delayed_grab_episodes::ActiveModel {
                            pending_grab_id: Set(inserted.id),
                            episode_id: Set(*eid),
                        }
                        .insert(tx)
                        .await?;
                    }

                    Ok::<_, CoreError>(model_to_delayed_view(
                        inserted,
                        ep_ids_raw.into_iter().map(EpisodeId::new).collect(),
                    ))
                })
            })
            .await?;

        Ok(GrabOutcome::Delayed(view))
    }

    pub async fn list_pending_delayed_grabs(
        &self,
        state: Option<DelayedGrabState>,
        page: PageRequest,
    ) -> Result<Paginated<PendingDelayedGrabView>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();
        if let Some(st) = state {
            cond = cond.add(pending_delayed_grabs::Column::State.eq(st.as_str()));
        }
        let total = pending_delayed_grabs::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let rows = pending_delayed_grabs::Entity::find()
            .filter(cond)
            .order_by_asc(pending_delayed_grabs::Column::GrabAfterAt)
            .order_by_asc(pending_delayed_grabs::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;
        let ep_map = load_delayed_episodes_map(conn, &rows).await?;
        let items = rows
            .into_iter()
            .map(|r| {
                let eps = ep_map.get(&r.id).cloned().unwrap_or_default();
                model_to_delayed_view(r, eps)
            })
            .collect();
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn cancel_delayed_grab(
        &self,
        id: PendingDelayedGrabId,
    ) -> Result<PendingDelayedGrabView, CoreError> {
        let now = Utc::now().fixed_offset();
        let conn_read = self.db.read().conn();
        let eps: Vec<EpisodeId> = pending_delayed_grab_episodes::Entity::find()
            .filter(pending_delayed_grab_episodes::Column::PendingGrabId.eq(id.as_i64()))
            .all(conn_read)
            .await?
            .into_iter()
            .map(|j| EpisodeId::new(j.episode_id))
            .collect();

        let updated = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(row) = pending_delayed_grabs::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Pending delayed grab {} not found",
                            id.as_i64()
                        )));
                    };
                    if row.state != DelayedGrabState::Pending.as_str() {
                        return Err(CoreError::validation(
                            format!("Delayed grab {} is already '{}'", id.as_i64(), row.state),
                            Some("state"),
                        ));
                    }
                    let mut active: pending_delayed_grabs::ActiveModel = row.into();
                    active.state = Set(DelayedGrabState::Cancelled.as_str().to_string());
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(CoreError::from)
                })
            })
            .await?;

        Ok(model_to_delayed_view(updated, eps))
    }

    pub async fn grab_delayed_now(
        &self,
        id: PendingDelayedGrabId,
    ) -> Result<TrackedDownloadView, CoreError> {
        let (row, ep_ids) = {
            let conn = self.db.read().conn();
            let row = pending_delayed_grabs::Entity::find_by_id(id.as_i64())
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Pending delayed grab {} not found", id.as_i64()))
                })?;
            if row.state != DelayedGrabState::Pending.as_str() {
                return Err(CoreError::validation(
                    format!("Delayed grab {} is already '{}'", id.as_i64(), row.state),
                    Some("state"),
                ));
            }
            let eps = pending_delayed_grab_episodes::Entity::find()
                .filter(pending_delayed_grab_episodes::Column::PendingGrabId.eq(row.id))
                .all(conn)
                .await?
                .into_iter()
                .map(|j| EpisodeId::new(j.episode_id))
                .collect::<Vec<_>>();
            (row, eps)
        };

        let url = self
            .secret_key
            .decrypt_with_aad(&row.download_url_enc, &aad_pending_grab(row.id))?
            .expose_secret()
            .to_string();
        let protocol = row.protocol.parse::<DownloadProtocol>()?;
        let parsed = parse_release_name(&row.release_title);

        if !self.is_delayed_grab_still_upgrade(&row, &ep_ids).await? {
            let reason_msg = "Superseded: library files already meet or exceed delayed release".to_string();
            let _ = self
                .mark_delayed_grab_terminal(id, DelayedGrabState::Superseded, Some(reason_msg))
                .await?;
            return Err(CoreError::Conflict(format!(
                "Delayed grab {} superseded by existing library file",
                id.as_i64()
            )));
        }

        let row_id = row.id;
        let grabbed = self
            .grab_release_inner(
                GrabReleaseRequest {
                    version_target_id: VersionTargetId::new(row.version_target_id),
                    episode_ids: ep_ids,
                    release_title: row.release_title,
                    download_url: url,
                    protocol,
                    indexer_id: row.indexer_id.map(IndexerId::new),
                    indexer_name: row.indexer_name,
                    download_client_id: None,
                    quality: row.quality,
                    custom_format_score: row.custom_format_score,
                    size_bytes: row.size_bytes,
                    published_at: Some(row.published_at.with_timezone(&Utc)),
                    info_hash: row.info_hash.clone(),
                    is_season_pack: parsed.is_batch,
                    bypass_delay: true,
                },
                Some(row_id),
            )
            .await?;

        let now = Utc::now().fixed_offset();
        let updated = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = pending_delayed_grabs::Entity::update_many()
                        .col_expr(
                            pending_delayed_grabs::Column::State,
                            sea_orm::sea_query::Expr::value(DelayedGrabState::Grabbed.as_str()),
                        )
                        .col_expr(
                            pending_delayed_grabs::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        )
                        .filter(pending_delayed_grabs::Column::Id.eq(row_id))
                        .filter(
                            pending_delayed_grabs::Column::State
                                .eq(DelayedGrabState::Pending.as_str()),
                        )
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(res.rows_affected)
                })
            })
            .await?;
        if updated == 0 {
            tracing::debug!(pending_grab_id = row_id, "Delayed grab state changed concurrently");
        }

        Ok(grabbed)
    }

    async fn mark_delayed_grab_terminal(
        &self,
        id: PendingDelayedGrabId,
        target_state: DelayedGrabState,
        reason: Option<String>,
    ) -> Result<bool, CoreError> {
        let now = Utc::now().fixed_offset();
        let row_id = id.as_i64();
        let affected = self
            .db
            .write_tx(|tx| {
                let reason = reason.clone();
                Box::pin(async move {
                    let mut upd = pending_delayed_grabs::Entity::update_many()
                        .col_expr(
                            pending_delayed_grabs::Column::State,
                            sea_orm::sea_query::Expr::value(target_state.as_str()),
                        )
                        .col_expr(
                            pending_delayed_grabs::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        );
                    if let Some(r) = reason {
                        upd = upd.col_expr(
                            pending_delayed_grabs::Column::Reason,
                            sea_orm::sea_query::Expr::value(r),
                        );
                    }
                    let res = upd
                        .filter(pending_delayed_grabs::Column::Id.eq(row_id))
                        .filter(
                            pending_delayed_grabs::Column::State
                                .eq(DelayedGrabState::Pending.as_str()),
                        )
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(res.rows_affected)
                })
            })
            .await?;
        Ok(affected == 1)
    }

    async fn is_delayed_grab_still_upgrade(
        &self,
        row: &pending_delayed_grabs::Model,
        ep_ids: &[EpisodeId],
    ) -> Result<bool, CoreError> {
        let (target, item, files, file_ep_map, target_ep_mon) = {
            let conn = self.db.read().conn();
            let Some(target) = version_targets::Entity::find_by_id(row.version_target_id)
                .one(conn)
                .await?
            else {
                return Ok(true);
            };
            let Some(item) = media_items::Entity::find_by_id(target.media_item_id)
                .one(conn)
                .await?
            else {
                return Ok(true);
            };
            let files = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.eq(target.id))
                .all(conn)
                .await?;
            if files.is_empty() {
                return Ok(true);
            }
            let fids: Vec<i64> = files.iter().map(|f| f.id).collect();
            let mut file_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
            for j in media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.is_in(fids))
                .all(conn)
                .await?
            {
                file_ep_map
                    .entry(j.media_file_id)
                    .or_default()
                    .push(j.episode_id);
            }
            let target_ep_mon: HashMap<i64, bool> = version_target_episodes::Entity::find()
                .filter(version_target_episodes::Column::VersionTargetId.eq(target.id))
                .all(conn)
                .await?
                .into_iter()
                .map(|v| (v.episode_id, v.monitored))
                .collect();
            (target, item, files, file_ep_map, target_ep_mon)
        };

        let Some(profile_id) = target.quality_profile_id else {
            return Ok(true);
        };
        let Ok(profile) = self
            .quality
            .get_domain_profile(QualityProfileId::new(profile_id))
            .await
        else {
            return Ok(true);
        };
        let Ok(ruleset) = self.quality.compiled_ruleset().await else {
            return Ok(true);
        };

        let bad_groups = self.quality.active_bad_groups().await;
        let cand_ctx = marquee_domain::quality::ScoreContext {
            size_bytes: row
                .size_bytes
                .and_then(|b| u64::try_from(b).ok())
                .filter(|&b| b > 0),
            runtime_mins: item.runtime_mins,
            indexer_flags: &[],
            original_language: item.original_language.as_deref(),
            community_bad_groups: &bad_groups,
            seadex_match: None,
        };
        let cand_eval = marquee_domain::quality::score_release_with_context(
            &row.release_title,
            &profile,
            &ruleset,
            &cand_ctx,
        );
        Ok(super::search::is_candidate_upgrade_over_target(
            &cand_eval,
            &super::search::UpgradeTargetContext {
                matched_ep_ids: ep_ids,
                existing_files: &files,
                file_ep_map: &file_ep_map,
                target_ep_mon: &target_ep_mon,
                runtime_mins: item.runtime_mins,
                original_language: item.original_language.as_deref(),
                profile: &profile,
                ruleset: &ruleset,
            },
        ))
    }

    pub async fn process_due_delayed_grabs(&self) -> Result<DelayedProcessSummary, CoreError> {
        let now = Utc::now().fixed_offset();
        let due_ids: Vec<PendingDelayedGrabId> = pending_delayed_grabs::Entity::find()
            .filter(pending_delayed_grabs::Column::State.eq(DelayedGrabState::Pending.as_str()))
            .filter(pending_delayed_grabs::Column::GrabAfterAt.lte(now))
            .order_by_asc(pending_delayed_grabs::Column::GrabAfterAt)
            .all(self.db.read().conn())
            .await?
            .into_iter()
            .map(|r| PendingDelayedGrabId::new(r.id))
            .collect();

        let mut summary = DelayedProcessSummary {
            checked: due_ids.len(),
            ..Default::default()
        };

        for id in due_ids {
            match self.grab_delayed_now(id).await {
                Ok(_) => summary.grabbed += 1,
                Err(CoreError::Conflict(_)) => summary.skipped += 1,
                Err(CoreError::Validation { message: msg, .. })
                | Err(CoreError::NotFound(msg)) => {
                    summary.failed += 1;
                    let reason_msg = format!("Cancelled after permanent failure: {}", redact_urls_in_text(&msg));
                    let _ = self.mark_delayed_grab_terminal(id, DelayedGrabState::Cancelled, Some(reason_msg)).await;
                }
                Err(_) => summary.failed += 1,
            }
        }

        Ok(summary)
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
        seed_ratio_limit: Option<f64>,
        seed_time_limit_mins: Option<i32>,
    ) -> Result<Option<String>, CoreError> {
        let client = self.build_client_adapter(client_row)?;
        let (final_url, torrent_bytes, extracted_hash) = if protocol == DownloadProtocol::Torrent {
            match resolve_torrent_payload(&self.http_factory, download_url, allow_insecure_tls)
                .await
            {
                Ok(ResolvedTorrentPayload::TorrentBytes(bytes)) => {
                    let h = extract_torrent_infohash(&bytes);
                    (download_url.to_string(), Some(bytes), h)
                }
                Ok(ResolvedTorrentPayload::Url(url)) => {
                    let h = extract_magnet_infohash(&url);
                    (url, None, h)
                }
                Err(err) => {
                    return Err(CoreError::validation(
                        format!("Blocked download URL: {}", redact_urls_in_text(&err.to_string())),
                        Some("download_url"),
                    ));
                }
            }
        } else {
            validate_usenet_dns_target(download_url).await?;
            (download_url.to_string(), None, None)
        };

        let add_res = client
            .add(&AddDownloadRequest {
                download_url: final_url.clone(),
                torrent_bytes,
                title: release_title.to_string(),
                category: category.to_string(),
                tags: client_tags.to_vec(),
                paused: client_row.add_paused,
                seed_ratio_limit,
                seed_time_limit_mins,
            })
            .await
            .map_err(|e| {
                CoreError::BadRequest(format!(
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

pub(crate) fn build_claim_keys(target_id: i64, media_type: &str, ep_ids: &[i64]) -> Vec<String> {
    if media_type == "movie" {
        vec![format!("target:{target_id}:movie")]
    } else {
        ep_ids
            .iter()
            .map(|eid| format!("target:{target_id}:ep:{eid}"))
            .collect()
    }
}

fn select_delay_profile<'a>(
    profiles: &'a [DelayProfileView],
    target_tags: &[TagId],
) -> Option<&'a DelayProfileView> {
    if let Some(tagged) = profiles.iter().find(|p| {
        p.enabled
            && !p.is_default
            && !p.tag_ids.is_empty()
            && p.tag_ids.iter().any(|t| target_tags.contains(t))
    }) {
        return Some(tagged);
    }
    profiles.iter().find(|p| p.enabled && p.is_default)
}

fn compute_delay_minutes(dp: &DelayProfileView, protocol: DownloadProtocol) -> i64 {
    let proto_delay = match protocol {
        DownloadProtocol::Usenet => i64::from(dp.usenet_delay_mins.max(0)),
        DownloadProtocol::Torrent => i64::from(dp.torrent_delay_mins.max(0)),
    };
    let is_fallback = matches!(
        (&dp.preferred_protocol, protocol),
        (PreferredProtocol::Usenet, DownloadProtocol::Torrent)
            | (PreferredProtocol::Torrent, DownloadProtocol::Usenet)
    );
    if is_fallback {
        proto_delay.max(i64::from(dp.fallback_protocol_delay_mins.max(0)))
    } else {
        proto_delay
    }
}

async fn load_delayed_episodes_map(
    conn: &sea_orm::DatabaseConnection,
    rows: &[pending_delayed_grabs::Model],
) -> Result<HashMap<i64, Vec<EpisodeId>>, CoreError> {
    if rows.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let joins = pending_delayed_grab_episodes::Entity::find()
        .filter(pending_delayed_grab_episodes::Column::PendingGrabId.is_in(ids))
        .all(conn)
        .await?;
    let mut map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
    for j in joins {
        map.entry(j.pending_grab_id)
            .or_default()
            .push(EpisodeId::new(j.episode_id));
    }
    for v in map.values_mut() {
        v.sort_by_key(|e| e.as_i64());
    }
    Ok(map)
}

pub(crate) fn model_to_tracked_view(
    r: tracked_downloads::Model,
    episode_ids: Vec<EpisodeId>,
) -> TrackedDownloadView {
    TrackedDownloadView {
        id: TrackedDownloadId::new(r.id),
        client_id: DownloadClientId::new(r.client_id),
        external_id: r.external_id,
        protocol: r
            .protocol
            .parse::<DownloadProtocol>()
            .unwrap_or(DownloadProtocol::Torrent),
        category: r.category,
        release_title: r.release_title,
        indexer_id: r.indexer_id.map(IndexerId::new),
        indexer_name: r.indexer_name,
        media_item_id: r.media_item_id.map(MediaItemId::new),
        version_target_id: r.version_target_id.map(VersionTargetId::new),
        quality: r.quality,
        custom_format_score: r.custom_format_score,
        size_bytes: r.size_bytes,
        state: r
            .state
            .parse::<DownloadState>()
            .unwrap_or(DownloadState::Queued),
        status_message: r.status_message,
        retry_count: r.retry_count,
        fallback_triggered: r.fallback_triggered,
        files_checked: r.files_checked,
        episode_ids,
        stalled_since: r.stalled_since.map(|dt| dt.with_timezone(&Utc)),
        grabbed_at: r.grabbed_at.with_timezone(&Utc),
        imported_at: r.imported_at.map(|dt| dt.with_timezone(&Utc)),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}

fn model_to_delayed_view(
    r: pending_delayed_grabs::Model,
    episode_ids: Vec<EpisodeId>,
) -> PendingDelayedGrabView {
    PendingDelayedGrabView {
        id: PendingDelayedGrabId::new(r.id),
        delay_profile_id: r.delay_profile_id,
        media_item_id: MediaItemId::new(r.media_item_id),
        version_target_id: VersionTargetId::new(r.version_target_id),
        indexer_id: r.indexer_id.map(IndexerId::new),
        indexer_name: r.indexer_name,
        protocol: r
            .protocol
            .parse::<DownloadProtocol>()
            .unwrap_or(DownloadProtocol::Torrent),
        release_title: r.release_title,
        quality: r.quality,
        custom_format_score: r.custom_format_score,
        size_bytes: r.size_bytes,
        reason: r.reason,
        state: r
            .state
            .parse::<DelayedGrabState>()
            .unwrap_or(DelayedGrabState::Pending),
        episode_ids,
        published_at: r.published_at.with_timezone(&Utc),
        grab_after_at: r.grab_after_at.with_timezone(&Utc),
        created_at: r.created_at.with_timezone(&Utc),
        updated_at: r.updated_at.with_timezone(&Utc),
    }
}

fn episodes_overlap(a: &[i64], b: &[i64]) -> bool {
    if a.is_empty() && b.is_empty() {
        return true;
    }
    if a.is_empty() || b.is_empty() {
        return true;
    }
    a.iter().any(|ep| b.contains(ep))
}

fn validate_grab_download_url(protocol: DownloadProtocol, download_url: &str) -> Result<(), CoreError> {
    if protocol == DownloadProtocol::Torrent && download_url.to_ascii_lowercase().starts_with("magnet:") {
        if marquee_integrations::downloads::extract_magnet_infohash(download_url).is_some()
            || download_url.to_ascii_lowercase().contains("xt=urn:btih:")
        {
            return Ok(());
        }
        return Err(CoreError::validation(
            "Magnet URL must contain a valid xt=urn:btih infohash",
            Some("download_url"),
        ));
    }
    let parsed = url::Url::parse(download_url).map_err(|e| {
        CoreError::validation(format!("Invalid download_url: {e}"), Some("download_url"))
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(CoreError::validation(
                format!("Unsupported download_url scheme '{other}' for protocol {protocol}"),
                Some("download_url"),
            ));
        }
    }
    reject_cloud_metadata_url(download_url).map_err(|e| {
        CoreError::validation(
            format!("Blocked download_url: {}", redact_urls_in_text(&e.to_string())),
            Some("download_url"),
        )
    })?;
    Ok(())
}

async fn validate_usenet_dns_target(download_url: &str) -> Result<(), CoreError> {
    let parsed = url::Url::parse(download_url).map_err(|e| {
        CoreError::validation(format!("Invalid download_url: {e}"), Some("download_url"))
    })?;
    let Some(host) = parsed.host_str() else {
        return Err(CoreError::validation("download_url missing host", Some("download_url")));
    };
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        if is_blocked_metadata_ip(ip) {
            return Err(CoreError::validation(
                "Download URL resolves to blocked cloud metadata IP",
                Some("download_url"),
            ));
        }
        return Ok(());
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    if let Ok(addrs) = tokio::net::lookup_host((host, port)).await {
        for addr in addrs {
            if is_blocked_metadata_ip(addr.ip()) {
                return Err(CoreError::validation(
                    "Download URL resolves to blocked cloud metadata IP",
                    Some("download_url"),
                ));
            }
        }
    }
    Ok(())
}

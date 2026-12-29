//! Delay-profile evaluation, encrypted pending delayed grabs CRUD, and immediate grab entry point.
//!
//! Owns `hold_or_grab_release`, `list_pending_delayed_grabs`, `cancel_delayed_grab`, and
//! `grab_delayed_now`. Delegates due-grab execution, upgrade re-checks, and retry backoff to
//! `delayed::execute`. Does *not* own direct client submission (`grab::mod`).
//! Invariants: encrypts `download_url` with per-row AAD, locks `version_targets` in write TXs, and
//! rejects holds when active download claims already cover the target or episode.

mod execute;

use std::collections::HashMap;

use chrono::{Duration, Utc};
use marquee_db::entities::{
    active_download_claims, download_clients, indexers, media_items,
    pending_delayed_grab_episodes, pending_delayed_grabs, tracked_downloads,
    version_target_tags, version_targets,
};
use marquee_db::{PageRequest, Paginated, PgLockExt};
use marquee_domain::quality::{effective_quality_rank, resolve_quality_name};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{
    DelayedGrabState, DownloadClientId, DownloadProtocol, DownloadState, EpisodeId, IndexerId,
    MediaItemId, MediaType, PendingDelayedGrabId, QualityProfileId, TagId,
};
use marquee_integrations::downloads::{extract_magnet_infohash, normalize_infohash};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use crate::acquisition::search::parse_protocol_preference;
use crate::error::{CoreError, is_foreign_key_violation};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::super::{
    AcquisitionService, SQL_IN_CHUNK_SIZE, aad_pending_grab, clean_opt, validate_required_name,
};
use super::types::{
    GrabOutcome, GrabReleaseRequest, PendingDelayedGrabView, TrackedDownloadView,
    model_to_delayed_view,
};
use super::validation::{
    DelayedHoldCandidate, build_claim_keys, compute_delay_minutes, dedup_episode_ids,
    effective_preferred_protocol, episodes_overlap, load_and_validate_target_and_episodes,
    select_delay_profile_for_media_type, should_keep_existing_delayed_hold,
    validate_grab_download_url,
};

impl AcquisitionService {
    pub async fn hold_or_grab_release(
        &self,
        mut req: GrabReleaseRequest,
    ) -> Result<GrabOutcome, CoreError> {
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
        req.release_title = release_title.clone();
        req.download_url = self
            .resolve_grab_url(req.indexer_id, &req.download_url)
            .await?;
        validate_grab_download_url(req.protocol, &req.download_url)?;

        if req.bypass_delay {
            let td = self.grab_release(req).await?;
            return Ok(GrabOutcome::Grabbed(td));
        }

        let ep_ids_raw = dedup_episode_ids(&req.episode_ids);
        let (target, item, profile_id_opt, tag_ids) = {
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
            if let Some(cid) = preferred_client_id {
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
            }
            let tags = version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.eq(target.id))
                .all(conn)
                .await?
                .into_iter()
                .map(|r| TagId::new(r.tag_id))
                .collect::<Vec<_>>();
            let pid = target.quality_profile_id.map(QualityProfileId::new);
            (target, item, pid, tags)
        };

        let delay_profiles = self.quality.list_delay_profiles().await?;
        let target_media_type = item.media_type.parse::<MediaType>().ok();
        let Some(dp) =
            select_delay_profile_for_media_type(&delay_profiles, &tag_ids, target_media_type)
        else {
            let td = self.grab_release(req).await?;
            return Ok(GrabOutcome::Grabbed(td));
        };
        if (req.protocol == DownloadProtocol::Usenet && !dp.enable_usenet)
            || (req.protocol == DownloadProtocol::Torrent && !dp.enable_torrent)
        {
            return Err(CoreError::validation(
                format!(
                    "Delay profile '{}' disables {} downloads",
                    dp.name, req.protocol
                ),
                Some("protocol"),
            ));
        }

        let effective_quality = clean_opt(req.quality.clone(), 64)
            .unwrap_or_else(|| resolve_quality_name(&parse_release_name(&release_title)));
        let cf_score = req.custom_format_score.unwrap_or(0);

        let domain_prof = match profile_id_opt {
            Some(pid) => self.quality.get_effective_domain_profile(pid).await.ok(),
            None => None,
        };

        let highest_quality_bypass = if dp.bypass_if_highest_quality
            && let Some(ref prof) = domain_prof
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

        let is_daily_item = if item.media_type != MediaType::Movie.as_str() {
            marquee_db::entities::series_details::Entity::find_by_id(item.id)
                .one(self.db.read().conn())
                .await
                .ok()
                .flatten()
                .is_some_and(|sd| sd.series_type.eq_ignore_ascii_case("daily"))
        } else {
            false
        };
        let daily_fast_bypass = is_daily_item
            || domain_prof.as_ref().is_some_and(|p| {
                p.simple_config
                    .as_ref()
                    .is_some_and(|c| c.enabled && c.archetype.eq_ignore_ascii_case("tv_daily"))
            });

        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();
        let global_override = parse_protocol_preference(&auto_cfg.protocol_preference);
        let effective_pref = effective_preferred_protocol(dp, global_override);

        let delay_mins = compute_delay_minutes(
            dp,
            req.protocol,
            global_override,
            highest_quality_bypass || cf_bypass || daily_fast_bypass,
        );

        let now = Utc::now();
        let published_at = req.published_at.unwrap_or(now);
        let mut grab_after_at = published_at + Duration::minutes(delay_mins);
        if req.protocol == DownloadProtocol::Usenet && dp.min_usenet_age_mins > 0 {
            let min_age_at = published_at + Duration::minutes(i64::from(dp.min_usenet_age_mins));
            if min_age_at > grab_after_at {
                grab_after_at = min_age_at;
            }
        }

        let cand_tier_rank = domain_prof
            .as_ref()
            .and_then(|p| effective_quality_rank(&p.qualities, &effective_quality))
            .unwrap_or(usize::MAX);

        if grab_after_at <= now {
            // Fast pre-check before client selection so an expired inferior release still yields
            // to a superior hold even when no client is configured for its protocol; Step A repeats
            // this check under `version_targets` FOR UPDATE to close the concurrent insert race.
            {
                let conn = self.db.read().conn();
                let existing_pending = pending_delayed_grabs::Entity::find()
                    .filter(pending_delayed_grabs::Column::VersionTargetId.eq(target.id))
                    .filter(
                        pending_delayed_grabs::Column::State
                            .eq(DelayedGrabState::Pending.as_str()),
                    )
                    .order_by_asc(pending_delayed_grabs::Column::Id)
                    .all(conn)
                    .await?;
                let existing_ep_map = load_delayed_episodes_map(conn, &existing_pending).await?;
                for prev in existing_pending {
                    let prev_eps_typed = existing_ep_map.get(&prev.id).cloned().unwrap_or_default();
                    let mut prev_eps: Vec<i64> =
                        prev_eps_typed.iter().map(|e| e.as_i64()).collect();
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
                    let prev_proto = prev.protocol.parse::<DownloadProtocol>().ok();
                    if should_keep_existing_delayed_hold(
                        DelayedHoldCandidate {
                            protocol: prev_proto,
                            quality_rank: prev_rank,
                            cf_score: prev_cf,
                            episode_count: prev_eps.len(),
                        },
                        DelayedHoldCandidate {
                            protocol: Some(req.protocol),
                            quality_rank: cand_tier_rank,
                            cf_score,
                            episode_count: ep_ids_raw.len(),
                        },
                        global_override,
                        effective_pref,
                    ) {
                        return Ok(GrabOutcome::Delayed(model_to_delayed_view(
                            prev,
                            prev_eps_typed,
                        )));
                    }
                }
            }
            let protocol = req.protocol;
            return self
                .grab_release_or_keep_superior_hold(
                    req,
                    super::ImmediateHoldCheck {
                        domain_prof,
                        cand_tier_rank,
                        cf_score,
                        global_override,
                        effective_pref,
                        protocol,
                    },
                )
                .await;
        }

        let url_plain = req.download_url.trim().to_string();
        let reason = format!(
            "Delayed by profile '{}' ({} delay -> grab after {})",
            dp.name,
            req.protocol,
            grab_after_at.to_rfc3339()
        );

        let dp_id = dp.id.as_i64();
        let now_fixed = now.fixed_offset();
        let info_hash_opt = req
            .info_hash
            .as_deref()
            .and_then(normalize_infohash)
            .or_else(|| extract_magnet_infohash(&url_plain))
            .or_else(|| clean_opt(req.info_hash.clone(), 128));
        let claim_keys = build_claim_keys(target.id, &item.media_type, &ep_ids_raw);
        let fallback_triggered = req.fallback_triggered;
        let preferred_client_id = req.download_client_id.map(DownloadClientId::as_i64);
        let expected_proto = req.protocol;
        let secret_key = self.secret_key.clone();
        let view = self
            .db
            .write_tx_retry(|tx| {
                let url_plain = url_plain.clone();
                let reason = reason.clone();
                let ep_ids_raw = ep_ids_raw.clone();
                let claim_keys = claim_keys.clone();
                let effective_quality = effective_quality.clone();
                let indexer_name = clean_opt(req.indexer_name.clone(), 128);
                let release_title = release_title.clone();
                let domain_prof = domain_prof.clone();
                let info_hash_opt = info_hash_opt.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    // Canonical lock order: download_clients (SHARE) -> version_targets (UPDATE)
                    // -> sorted pending_delayed_grabs (UPDATE).
                    if let Some(cid) = preferred_client_id {
                        let Some(live_client) = download_clients::Entity::find_by_id(cid)
                            .lock_shared_pg(tx)
                            .one(tx)
                            .await?
                        else {
                            return Err(CoreError::NotFound(format!(
                                "Download client {cid} not found"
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
                    }
                    if version_targets::Entity::find_by_id(target.id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            target.id
                        )));
                    }
                    // Reject delayed hold creation when an active download claim already covers
                    // this target or episode so we don't accumulate duplicate queued holds.
                    for chunk in claim_keys.chunks(SQL_IN_CHUNK_SIZE) {
                        let existing_claims = active_download_claims::Entity::find()
                            .filter(
                                active_download_claims::Column::ClaimKey
                                    .is_in(chunk.iter().cloned()),
                            )
                            .count(tx)
                            .await?;
                        if existing_claims > 0 {
                            return Err(CoreError::Conflict(
                                "An active download claim already exists for this target or episode"
                                    .to_string(),
                            ));
                        }
                    }
                    let existing_pending = pending_delayed_grabs::Entity::find()
                        .filter(pending_delayed_grabs::Column::VersionTargetId.eq(target.id))
                        .filter(
                            pending_delayed_grabs::Column::State
                                .eq(DelayedGrabState::Pending.as_str()),
                        )
                        .order_by_asc(pending_delayed_grabs::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;

                    let existing_ids: Vec<i64> = existing_pending.iter().map(|p| p.id).collect();
                    let mut existing_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
                    for chunk in existing_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        for j in pending_delayed_grab_episodes::Entity::find()
                            .filter(
                                pending_delayed_grab_episodes::Column::PendingGrabId
                                    .is_in(chunk.iter().copied()),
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

                    // Evaluate ALL overlapping holds before mutating any row so a rejected
                    // candidate can never partially supersede an earlier overlapping hold.
                    let mut to_supersede_ids: Vec<i64> = Vec::new();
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
                        let prev_proto = prev.protocol.parse::<DownloadProtocol>().ok();
                        // Existing hold is strictly better or equal -> keep existing hold intact.
                        if should_keep_existing_delayed_hold(
                            DelayedHoldCandidate {
                                protocol: prev_proto,
                                quality_rank: prev_rank,
                                cf_score: prev_cf,
                                episode_count: prev_eps.len(),
                            },
                            DelayedHoldCandidate {
                                protocol: Some(req.protocol),
                                quality_rank: cand_tier_rank,
                                cf_score,
                                episode_count: ep_ids_raw.len(),
                            },
                            global_override,
                            effective_pref,
                        ) {
                            return Ok::<_, CoreError>(model_to_delayed_view(
                                prev,
                                prev_eps.into_iter().map(EpisodeId::new).collect(),
                            ));
                        }
                        to_supersede_ids.push(prev.id);
                    }

                    to_supersede_ids.sort_unstable();
                    to_supersede_ids.dedup();
                    for chunk in to_supersede_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        pending_delayed_grabs::Entity::update_many()
                            .col_expr(
                                pending_delayed_grabs::Column::State,
                                sea_orm::sea_query::Expr::value(
                                    DelayedGrabState::Superseded.as_str(),
                                ),
                            )
                            .col_expr(
                                pending_delayed_grabs::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now_fixed),
                            )
                            .filter(pending_delayed_grabs::Column::Id.is_in(chunk.iter().copied()))
                            .filter(
                                pending_delayed_grabs::Column::State
                                    .eq(DelayedGrabState::Pending.as_str()),
                            )
                            .exec(tx)
                            .await?;
                    }

                    let inserted = pending_delayed_grabs::ActiveModel {
                        delay_profile_id: Set(Some(dp_id)),
                        media_item_id: Set(target.media_item_id),
                        version_target_id: Set(target.id),
                        indexer_id: Set(req.indexer_id.map(IndexerId::as_i64)),
                        indexer_name: Set(indexer_name),
                        download_client_id: Set(preferred_client_id),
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
                        retry_count: Set(0),
                        fallback_triggered: Set(fallback_triggered),
                        created_at: Set(now_fixed),
                        updated_at: Set(now_fixed),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_foreign_key_violation(&e) {
                            CoreError::NotFound(
                                "Target, indexer, or download client no longer exists".to_string(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    let url_enc =
                        secret_key.encrypt_with_aad(&url_plain, &aad_pending_grab(inserted.id))?;
                    let mut active_enc: pending_delayed_grabs::ActiveModel = inserted.into();
                    active_enc.download_url_enc = Set(url_enc);
                    let inserted = active_enc.update(tx).await?;

                    for chunk in ep_ids_raw.chunks(SQL_IN_CHUNK_SIZE) {
                        let models: Vec<pending_delayed_grab_episodes::ActiveModel> = chunk
                            .iter()
                            .map(|eid| pending_delayed_grab_episodes::ActiveModel {
                                pending_grab_id: Set(inserted.id),
                                episode_id: Set(*eid),
                            })
                            .collect();
                        pending_delayed_grab_episodes::Entity::insert_many(models)
                            .exec(tx)
                            .await
                            .map_err(|e| {
                                if is_foreign_key_violation(&e) {
                                    CoreError::NotFound("Episode no longer exists".to_string())
                                } else {
                                    CoreError::from(e)
                                }
                            })?;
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
        media_item_id: Option<MediaItemId>,
        page: PageRequest,
    ) -> Result<Paginated<PendingDelayedGrabView>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();
        if let Some(st) = state {
            cond = cond.add(pending_delayed_grabs::Column::State.eq(st.as_str()));
        }
        if let Some(mid) = media_item_id {
            cond = cond.add(pending_delayed_grabs::Column::MediaItemId.eq(mid.as_i64()));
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

    pub async fn get_pending_delayed_grab(
        &self,
        id: PendingDelayedGrabId,
    ) -> Result<Option<PendingDelayedGrabView>, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = pending_delayed_grabs::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let eps = pending_delayed_grab_episodes::Entity::find()
            .filter(pending_delayed_grab_episodes::Column::PendingGrabId.eq(row.id))
            .order_by_asc(pending_delayed_grab_episodes::Column::EpisodeId)
            .all(conn)
            .await?
            .into_iter()
            .map(|j| EpisodeId::new(j.episode_id))
            .collect();
        Ok(Some(model_to_delayed_view(row, eps)))
    }

    pub async fn cancel_delayed_grab(
        &self,
        id: PendingDelayedGrabId,
    ) -> Result<PendingDelayedGrabView, CoreError> {
        let now = Utc::now().fixed_offset();
        let conn_read = self.db.read().conn();
        let existing_meta = pending_delayed_grabs::Entity::find_by_id(id.as_i64())
            .one(conn_read)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Pending delayed grab {} not found", id.as_i64()))
            })?;
        let vt_id = existing_meta.version_target_id;
        let media_type = media_items::Entity::find_by_id(existing_meta.media_item_id)
            .one(conn_read)
            .await?
            .map(|m| m.media_type)
            .unwrap_or_else(|| "series".to_string());
        let eps: Vec<EpisodeId> = pending_delayed_grab_episodes::Entity::find()
            .filter(pending_delayed_grab_episodes::Column::PendingGrabId.eq(id.as_i64()))
            .order_by_asc(pending_delayed_grab_episodes::Column::EpisodeId)
            .all(conn_read)
            .await?
            .into_iter()
            .map(|j| EpisodeId::new(j.episode_id))
            .collect();
        let ep_ids_raw: Vec<i64> = eps.iter().map(|e| e.as_i64()).collect();
        let claim_keys = build_claim_keys(vt_id, &media_type, &ep_ids_raw);

        let updated = self
            .db
            .write_tx_retry(|tx| {
                let claim_keys = claim_keys.clone();
                Box::pin(async move {
                    // Canonical lock order: version_targets (UPDATE) -> pending_delayed_grabs (UPDATE)
                    // -> tracked_downloads (read).
                    let _ = version_targets::Entity::find_by_id(vt_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;
                    let Some(row) = pending_delayed_grabs::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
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
                    // Block cancellation while an in-flight submission holds overlapping claims.
                    let mut submitting_td_ids: Vec<i64> = Vec::new();
                    for chunk in claim_keys.chunks(SQL_IN_CHUNK_SIZE) {
                        for claim in active_download_claims::Entity::find()
                            .filter(
                                active_download_claims::Column::ClaimKey
                                    .is_in(chunk.iter().cloned()),
                            )
                            .all(tx)
                            .await?
                        {
                            submitting_td_ids.push(claim.tracked_download_id);
                        }
                    }
                    submitting_td_ids.sort_unstable();
                    submitting_td_ids.dedup();
                    for chunk in submitting_td_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        let inflight = tracked_downloads::Entity::find()
                            .filter(tracked_downloads::Column::Id.is_in(chunk.iter().copied()))
                            .filter(
                                tracked_downloads::Column::State
                                    .eq(DownloadState::Submitting.as_str()),
                            )
                            .count(tx)
                            .await?;
                        if inflight > 0 {
                            return Err(CoreError::Conflict(format!(
                                "Delayed grab {} is currently submitting and cannot be cancelled",
                                id.as_i64()
                            )));
                        }
                    }
                    let cas = pending_delayed_grabs::Entity::update_many()
                        .col_expr(
                            pending_delayed_grabs::Column::State,
                            sea_orm::sea_query::Expr::value(DelayedGrabState::Cancelled.as_str()),
                        )
                        .col_expr(
                            pending_delayed_grabs::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        )
                        .filter(pending_delayed_grabs::Column::Id.eq(id.as_i64()))
                        .filter(
                            pending_delayed_grabs::Column::State
                                .eq(DelayedGrabState::Pending.as_str()),
                        )
                        .exec(tx)
                        .await?;
                    if cas.rows_affected != 1 {
                        return Err(CoreError::Conflict(format!(
                            "Delayed grab {} state changed concurrently",
                            id.as_i64()
                        )));
                    }
                    pending_delayed_grabs::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Pending delayed grab {} not found",
                                id.as_i64()
                            ))
                        })
                })
            })
            .await?;

        Ok(model_to_delayed_view(updated, eps))
    }

    pub async fn grab_delayed_now(
        &self,
        id: PendingDelayedGrabId,
    ) -> Result<TrackedDownloadView, CoreError> {
        self.execute_delayed_grab(id, false).await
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
    let mut map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
    for chunk in ids.chunks(SQL_IN_CHUNK_SIZE) {
        let joins = pending_delayed_grab_episodes::Entity::find()
            .filter(
                pending_delayed_grab_episodes::Column::PendingGrabId.is_in(chunk.iter().copied()),
            )
            .all(conn)
            .await?;
        for j in joins {
            map.entry(j.pending_grab_id)
                .or_default()
                .push(EpisodeId::new(j.episode_id));
        }
    }
    for v in map.values_mut() {
        v.sort_by_key(|e| e.as_i64());
    }
    Ok(map)
}


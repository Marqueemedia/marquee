//! Delay-profile evaluation, encrypted pending delayed grabs, and due-grab processing.
//!
//! Owns `hold_or_grab_release`, pending delayed grab CRUD, and scheduled due-hold dispatch on
//! `AcquisitionService`. Does *not* own immediate client submission (`acquisition::grab`) or
//! delay profile CRUD (`quality/`).
//! Invariants: encrypts `download_url` with per-row AAD, locks `version_targets` in write TXs, and skips when active claims exist.

use marquee_db::PgLockExt;
use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use marquee_db::entities::{
    active_download_claims, download_blocklist, media_file_episodes, media_files, media_items,
    pending_delayed_grab_episodes, pending_delayed_grabs, version_target_episodes,
    version_target_tags, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::{effective_quality_rank, resolve_quality_name};
use marquee_domain::{
    DelayedGrabState, DownloadProtocol, EpisodeId, IndexerId, MediaItemId, MediaType,
    PendingDelayedGrabId, QualityProfileId, TagId, VersionTargetId,
};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use secrecy::ExposeSecret;

use crate::acquisition::search::parse_protocol_preference;
use crate::error::CoreError;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::super::{AcquisitionService, SQL_IN_CHUNK_SIZE, aad_pending_grab, clean_opt, validate_required_name};
use super::types::{
    DelayedProcessSummary, GrabOutcome, GrabReleaseRequest, PendingDelayedGrabView,
    TrackedDownloadView, model_to_delayed_view,
};
use super::validation::{
    DelayedHoldCandidate, build_claim_keys, compute_delay_minutes, dedup_episode_ids,
    effective_preferred_protocol, episodes_overlap, load_and_validate_target_and_episodes,
    select_delay_profile_for_media_type, should_keep_existing_delayed_hold,
    validate_grab_download_url,
};

const DELAYED_GRAB_MAX_RETRIES: i32 = 5;
const DELAYED_GRAB_MAX_OVERDUE_HOURS: i64 = 24;
const DELAYED_GRAB_CIRCUIT_SKIP_MINS: i64 = 2;

fn delayed_grab_backoff_minutes(next_retry_count: i32) -> i64 {
    match next_retry_count {
        ..=1 => 2,
        2 => 5,
        3 => 15,
        4 => 30,
        _ => 60,
    }
}

impl AcquisitionService {
    /// Evaluate Delay Profiles before grabbing: either submits immediately or records an encrypted delayed hold.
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
            highest_quality_bypass || cf_bypass,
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

        if grab_after_at <= now {
            let td = self.grab_release(req).await?;
            return Ok(GrabOutcome::Grabbed(td));
        }

        let url_plain = req.download_url.trim().to_string();
        let reason = format!(
            "Delayed by profile '{}' ({} delay -> grab after {})",
            dp.name,
            req.protocol,
            grab_after_at.to_rfc3339()
        );
        let cand_tier_rank = domain_prof
            .as_ref()
            .and_then(|p| effective_quality_rank(&p.qualities, &effective_quality))
            .unwrap_or(usize::MAX);

        let dp_id = dp.id.as_i64();
        let now_fixed = now.fixed_offset();
        let info_hash_opt = clean_opt(req.info_hash.clone(), 128);
        let claim_keys = build_claim_keys(target.id, &item.media_type, &ep_ids_raw);
        let fallback_triggered = req.fallback_triggered;
        let secret_key = self.secret_key.clone();
        let view = self
            .db
            .write_tx(|tx| {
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
                    let _ = version_targets::Entity::find_by_id(target.id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;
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
                            },
                            DelayedHoldCandidate {
                                protocol: Some(req.protocol),
                                quality_rank: cand_tier_rank,
                                cf_score,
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
                    .await?;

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
        self.execute_delayed_grab(id, false, false).await
    }

    async fn execute_delayed_grab(
        &self,
        id: PendingDelayedGrabId,
        forced: bool,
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
        validate_grab_download_url(protocol, &url)?;
        let parsed = parse_release_name(&row.release_title);

        if !forced {
            // Re-check download blocklist (global + media_item_id) and target/episode monitoring.
            let conn = self.db.read().conn();
            let block_rows = download_blocklist::Entity::find()
                .filter(
                    Condition::any()
                        .add(download_blocklist::Column::MediaItemId.eq(row.media_item_id))
                        .add(download_blocklist::Column::MediaItemId.is_null()),
                )
                .all(conn)
                .await?;
            let title_lower = row.release_title.trim().to_ascii_lowercase();
            let hash_lower = row
                .info_hash
                .as_deref()
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| !h.is_empty());
            let is_blocklisted = block_rows.iter().any(|b| {
                b.release_title.trim().to_ascii_lowercase() == title_lower
                    || hash_lower.as_deref().is_some_and(|h| {
                        b.download_id
                            .as_deref()
                            .is_some_and(|bh| bh.trim().to_ascii_lowercase() == h)
                    })
            });
            if is_blocklisted {
                let reason_msg = "Cancelled: release is on the download blocklist".to_string();
                let _ = self
                    .mark_delayed_grab_terminal(id, DelayedGrabState::Cancelled, Some(reason_msg))
                    .await?;
                return Err(CoreError::Conflict(format!(
                    "Delayed grab {} cancelled because release is blocklisted",
                    id.as_i64()
                )));
            }

            let target = version_targets::Entity::find_by_id(row.version_target_id)
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!(
                        "Version target {} not found",
                        row.version_target_id
                    ))
                })?;
            if !target.monitored {
                let reason_msg = "Cancelled: target is no longer monitored".to_string();
                let _ = self
                    .mark_delayed_grab_terminal(id, DelayedGrabState::Cancelled, Some(reason_msg))
                    .await?;
                return Err(CoreError::Conflict(format!(
                    "Delayed grab {} cancelled because target is unmonitored",
                    id.as_i64()
                )));
            }

            let item = media_items::Entity::find_by_id(target.media_item_id)
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Media item {} not found", target.media_item_id))
                })?;
            if item.media_type != "movie" && !ep_ids.is_empty() {
                let ep_raw: Vec<i64> = ep_ids.iter().map(|e| e.as_i64()).collect();
                let mut ep_mon_map: HashMap<i64, bool> = HashMap::new();
                for chunk in ep_raw.chunks(SQL_IN_CHUNK_SIZE) {
                    for vte in version_target_episodes::Entity::find()
                        .filter(version_target_episodes::Column::VersionTargetId.eq(target.id))
                        .filter(
                            version_target_episodes::Column::EpisodeId
                                .is_in(chunk.iter().copied()),
                        )
                        .all(conn)
                        .await?
                    {
                        ep_mon_map.insert(vte.episode_id, vte.monitored);
                    }
                }
                let any_ep_monitored = ep_raw
                    .iter()
                    .any(|eid| ep_mon_map.get(eid).copied().unwrap_or(false));
                if !any_ep_monitored {
                    let reason_msg =
                        "Cancelled: matched episode(s) are no longer monitored".to_string();
                    let _ = self
                        .mark_delayed_grab_terminal(
                            id,
                            DelayedGrabState::Cancelled,
                            Some(reason_msg),
                        )
                        .await?;
                    return Err(CoreError::Conflict(format!(
                        "Delayed grab {} cancelled because matched episodes are unmonitored",
                        id.as_i64()
                    )));
                }
            }
        }

        if !self.is_delayed_grab_still_upgrade(&row, &ep_ids).await? {
            let reason_msg =
                "Superseded: library files already meet or exceed delayed release".to_string();
            let _ = self
                .mark_delayed_grab_terminal(id, DelayedGrabState::Superseded, Some(reason_msg))
                .await?;
            return Err(CoreError::Conflict(format!(
                "Delayed grab {} superseded by existing library file",
                id.as_i64()
            )));
        }

        let row_id = row.id;
        // `grab_release_inner` atomically marks `source_pending_grab_id` as `Grabbed` inside its
        // Step C finalization transaction alongside `tracked_downloads = Queued`.
        self.grab_release_inner(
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
                fallback_triggered: row.fallback_triggered,
            },
            Some(row_id),
            enforce_concurrency_cap,
        )
        .await
    }

    async fn mark_delayed_grab_terminal(
        &self,
        id: PendingDelayedGrabId,
        target_state: DelayedGrabState,
        reason: Option<String>,
    ) -> Result<bool, CoreError> {
        self.mark_delayed_grab_terminal_with_retry(id, target_state, reason, None)
            .await
    }

    async fn mark_delayed_grab_terminal_with_retry(
        &self,
        id: PendingDelayedGrabId,
        target_state: DelayedGrabState,
        reason: Option<String>,
        retry_count: Option<i32>,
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
                    if let Some(rc) = retry_count {
                        upd = upd.col_expr(
                            pending_delayed_grabs::Column::RetryCount,
                            sea_orm::sea_query::Expr::value(rc),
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

    async fn schedule_delayed_grab_retry(
        &self,
        id: PendingDelayedGrabId,
        next_retry_count: Option<i32>,
        next_grab_after: chrono::DateTime<Utc>,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let next_after_fixed = next_grab_after.fixed_offset();
        let row_id = id.as_i64();
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let mut upd = pending_delayed_grabs::Entity::update_many()
                        .col_expr(
                            pending_delayed_grabs::Column::GrabAfterAt,
                            sea_orm::sea_query::Expr::value(next_after_fixed),
                        )
                        .col_expr(
                            pending_delayed_grabs::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        );
                    if let Some(rc) = next_retry_count {
                        upd = upd.col_expr(
                            pending_delayed_grabs::Column::RetryCount,
                            sea_orm::sea_query::Expr::value(rc),
                        );
                    }
                    upd.filter(pending_delayed_grabs::Column::Id.eq(row_id))
                        .filter(
                            pending_delayed_grabs::Column::State
                                .eq(DelayedGrabState::Pending.as_str()),
                        )
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    async fn is_delayed_grab_still_upgrade(
        &self,
        row: &pending_delayed_grabs::Model,
        ep_ids: &[EpisodeId],
    ) -> Result<bool, CoreError> {
        let (target, item, files, file_ep_map, target_ep_mon) = {
            let conn = self.db.read().conn();
            let target = version_targets::Entity::find_by_id(row.version_target_id)
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!(
                        "Version target {} not found",
                        row.version_target_id
                    ))
                })?;
            let item = media_items::Entity::find_by_id(target.media_item_id)
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Media item {} not found", target.media_item_id))
                })?;
            let files = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.eq(target.id))
                .all(conn)
                .await?;
            let mut file_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
            if !files.is_empty() {
                let fids: Vec<i64> = files.iter().map(|f| f.id).collect();
                for chunk in fids.chunks(SQL_IN_CHUNK_SIZE) {
                    for j in media_file_episodes::Entity::find()
                        .filter(
                            media_file_episodes::Column::MediaFileId.is_in(chunk.iter().copied()),
                        )
                        .all(conn)
                        .await?
                    {
                        file_ep_map
                            .entry(j.media_file_id)
                            .or_default()
                            .push(j.episode_id);
                    }
                }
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
        let profile = self
            .quality
            .get_effective_domain_profile(QualityProfileId::new(profile_id))
            .await?;
        let eff_profile = marquee_domain::quality::effective_profile_for_target_language(
            &profile,
            target.preferred_language.as_deref(),
        );
        let ruleset = self.quality.compiled_ruleset().await?;

        let bad_groups = self.quality.active_bad_groups().await;
        let auto_cfg: crate::settings::AutomationSettings = self
            .config_store
            .get_json(crate::settings::CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();
        let seadex_match = if auto_cfg.seadex_enabled && item.media_type == "anime" {
            self.resolve_seadex_entry_for_item(&item, None)
                .await
                .and_then(|entry| {
                    let parsed = marquee_domain::parser::parse_release_name(&row.release_title);
                    marquee_integrations::quality_sync::match_release_to_seadex(
                        &entry,
                        row.info_hash.as_deref(),
                        &parsed,
                    )
                })
        } else {
            None
        };
        let cand_size = row
            .size_bytes
            .and_then(|b| u64::try_from(b).ok())
            .filter(|&b| b > 0)
            .map(|b| {
                if ep_ids.len() > 1 {
                    (b / (ep_ids.len() as u64)).max(1)
                } else {
                    b
                }
            });
        let cand_ctx = marquee_domain::quality::ScoreContext {
            size_bytes: cand_size,
            runtime_mins: item.runtime_mins,
            indexer_flags: &[],
            original_language: item.original_language.as_deref(),
            release_year: item.year,
            community_bad_groups: &bad_groups,
            seadex_match: seadex_match.as_ref(),
            seadex_best_bonus: Some(auto_cfg.seadex_best_bonus),
            seadex_preferred_bonus: Some(auto_cfg.seadex_preferred_bonus),
        };
        let cand_eval = marquee_domain::quality::score_release_with_context(
            &row.release_title,
            eff_profile.as_ref(),
            &ruleset,
            &cand_ctx,
        );
        if !cand_eval.accepted {
            return Ok(false);
        }
        if let Some(req_lang) = target
            .preferred_language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !marquee_domain::parser::release_matches_target_language(
                &row.release_title,
                &cand_eval.parsed,
                req_lang,
            )
        {
            return Ok(false);
        }
        if let Some(req_ed) = target
            .edition
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !marquee_domain::parser::release_matches_target_edition(
                &row.release_title,
                &cand_eval.parsed,
                req_ed,
            )
        {
            return Ok(false);
        }
        if files.is_empty() {
            return Ok(true);
        }
        Ok(super::super::search::is_candidate_upgrade_over_target(
            &cand_eval,
            &super::super::search::UpgradeTargetContext {
                matched_ep_ids: ep_ids,
                existing_files: &files,
                file_ep_map: &file_ep_map,
                target_ep_mon: &target_ep_mon,
                runtime_mins: item.runtime_mins,
                original_language: item.original_language.as_deref(),
                community_bad_groups: &bad_groups,
                profile: eff_profile.as_ref(),
                ruleset: &ruleset,
                propers_repacks_policy: auto_cfg.propers_repacks_policy,
            },
        ))
    }

    pub async fn process_due_delayed_grabs(&self) -> Result<DelayedProcessSummary, CoreError> {
        if crate::media_fs::load_media_management_config(&self.config_store)
            .await?
            .read_only_mode
        {
            tracing::warn!("Read-Only Safe Mode is enabled; skipping due delayed grabs");
            return Ok(DelayedProcessSummary::default());
        }

        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();
        let due_rows = pending_delayed_grabs::Entity::find()
            .filter(pending_delayed_grabs::Column::State.eq(DelayedGrabState::Pending.as_str()))
            .filter(pending_delayed_grabs::Column::GrabAfterAt.lte(now))
            .order_by_asc(pending_delayed_grabs::Column::GrabAfterAt)
            .order_by_asc(pending_delayed_grabs::Column::Id)
            .limit(500)
            .all(self.db.read().conn())
            .await?;

        let mut summary = DelayedProcessSummary {
            checked: due_rows.len(),
            ..Default::default()
        };
        let mut failed_protocols: HashSet<String> = HashSet::new();

        for row in due_rows {
            let id = PendingDelayedGrabId::new(row.id);
            let proto_key = row.protocol.to_ascii_lowercase();
            if failed_protocols.contains(&proto_key) {
                summary.skipped += 1;
                let defer_until = Utc::now() + Duration::minutes(DELAYED_GRAB_CIRCUIT_SKIP_MINS);
                if let Err(defer_err) = self
                    .schedule_delayed_grab_retry(id, None, defer_until)
                    .await
                {
                    tracing::warn!(
                        pending_grab_id = row.id,
                        error = %defer_err,
                        "Failed deferring delayed grab for unreachable protocol"
                    );
                }
                continue;
            }

            match self.execute_delayed_grab(id, false, true).await {
                Ok(_) => summary.grabbed += 1,
                Err(CoreError::Conflict(_)) => summary.skipped += 1,
                Err(CoreError::Forbidden(_)) => {
                    summary.skipped += 1;
                    break;
                }
                Err(CoreError::Validation { message: msg, .. }) | Err(CoreError::NotFound(msg)) => {
                    summary.failed += 1;
                    let reason_msg = format!(
                        "Cancelled after permanent failure: {}",
                        redact_urls_in_text(&msg)
                    );
                    if let Err(mark_err) = self
                        .mark_delayed_grab_terminal(
                            id,
                            DelayedGrabState::Cancelled,
                            Some(reason_msg),
                        )
                        .await
                    {
                        tracing::warn!(
                            pending_grab_id = id.as_i64(),
                            error = %mark_err,
                            "Failed marking permanently failing delayed grab as cancelled"
                        );
                    }
                }
                Err(err) => {
                    summary.failed += 1;
                    failed_protocols.insert(proto_key);
                    let safe_err = redact_urls_in_text(&err.to_string());
                    let next_retry = row.retry_count.saturating_add(1);
                    let overdue_hours = Utc::now()
                        .signed_duration_since(row.grab_after_at.with_timezone(&Utc))
                        .num_hours();
                    if next_retry >= DELAYED_GRAB_MAX_RETRIES
                        || overdue_hours >= DELAYED_GRAB_MAX_OVERDUE_HOURS
                    {
                        let reason_msg = if overdue_hours >= DELAYED_GRAB_MAX_OVERDUE_HOURS {
                            format!(
                                "Cancelled after delayed grab overdue >{DELAYED_GRAB_MAX_OVERDUE_HOURS}h: {safe_err}"
                            )
                        } else {
                            format!("Exceeded max retry attempts ({next_retry}): {safe_err}")
                        };
                        tracing::warn!(
                            pending_grab_id = id.as_i64(),
                            retry_count = next_retry,
                            overdue_hours,
                            error = %safe_err,
                            "Cancelling delayed grab after transient retries exhausted"
                        );
                        if let Err(mark_err) = self
                            .mark_delayed_grab_terminal_with_retry(
                                id,
                                DelayedGrabState::Cancelled,
                                Some(reason_msg),
                                Some(next_retry),
                            )
                            .await
                        {
                            tracing::warn!(
                                pending_grab_id = id.as_i64(),
                                error = %mark_err,
                                "Failed marking retry-exhausted delayed grab as cancelled"
                            );
                        }
                    } else {
                        let backoff_mins = delayed_grab_backoff_minutes(next_retry);
                        let next_after = Utc::now() + Duration::minutes(backoff_mins);
                        tracing::warn!(
                            pending_grab_id = id.as_i64(),
                            retry_count = next_retry,
                            backoff_mins,
                            error = %safe_err,
                            "Transient failure executing due delayed grab; scheduling backoff retry"
                        );
                        if let Err(sched_err) = self
                            .schedule_delayed_grab_retry(id, Some(next_retry), next_after)
                            .await
                        {
                            tracing::warn!(
                                pending_grab_id = id.as_i64(),
                                error = %sched_err,
                                "Failed persisting retry backoff for delayed grab"
                            );
                        }
                    }
                }
            }
        }

        Ok(summary)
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

#[cfg(test)]
mod tests {
    use super::delayed_grab_backoff_minutes;

    #[test]
    fn delayed_grab_backoff_schedule_grows_exponentially_and_caps_at_60m() {
        assert_eq!(delayed_grab_backoff_minutes(1), 2);
        assert_eq!(delayed_grab_backoff_minutes(2), 5);
        assert_eq!(delayed_grab_backoff_minutes(3), 15);
        assert_eq!(delayed_grab_backoff_minutes(4), 30);
        assert_eq!(delayed_grab_backoff_minutes(5), 60);
        assert_eq!(delayed_grab_backoff_minutes(10), 60);
    }
}

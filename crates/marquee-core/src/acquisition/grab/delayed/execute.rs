//! Due delayed-grab execution, upgrade re-evaluation, backoff retry, and max-age cancellation.
//!
//! Owns `execute_delayed_grab`, `mark_delayed_grab_terminal*`, `schedule_delayed_grab_retry`,
//! `is_delayed_grab_still_upgrade`, and `process_due_delayed_grabs`. Does *not* own hold creation
//! or listing (`delayed::mod`).
//! Invariants: enforces `max_auto_grabs_per_hour`, defers `Conflict` skips cleanly, caps absolute
//! age at `DELAYED_GRAB_MAX_AGE_DAYS`, and scores on-disk files symmetrically with SeaDex/year.

use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use marquee_db::entities::{
    download_blocklist, media_file_episodes, media_files, media_items,
    pending_delayed_grab_episodes, pending_delayed_grabs, tracked_downloads,
    version_target_episodes, version_targets,
};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{
    DelayedGrabState, DownloadClientId, DownloadProtocol, EpisodeId, IndexerId,
    PendingDelayedGrabId, QualityProfileId, VersionTargetId,
};
use marquee_integrations::downloads::{extract_magnet_infohash, normalize_infohash};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
};
use secrecy::ExposeSecret;

use crate::acquisition::grab::types::{
    DelayedProcessSummary, GrabReleaseRequest, TrackedDownloadView,
};
use crate::acquisition::grab::validation::validate_grab_download_url;
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE, aad_pending_grab};
use crate::error::CoreError;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

const DELAYED_GRAB_MAX_RETRIES: i32 = 5;
const DELAYED_GRAB_MAX_OVERDUE_HOURS: i64 = 24;
const DELAYED_GRAB_MAX_AGE_DAYS: i64 = 7;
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
    pub(super) async fn execute_delayed_grab(
        &self,
        id: PendingDelayedGrabId,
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

        {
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
            let effective_hash = row
                .info_hash
                .as_deref()
                .and_then(normalize_infohash)
                .or_else(|| extract_magnet_infohash(&url))
                .or_else(|| row.info_hash.clone());
            let is_blocklisted = crate::acquisition::history::BlocklistMatcher::from_rows(
                &block_rows,
            )
            .is_blocked(protocol, &row.release_title, effective_hash.as_deref());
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
                download_client_id: row.download_client_id.map(DownloadClientId::new),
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

    pub(in crate::acquisition::grab) async fn mark_delayed_grab_terminal(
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
            .write_tx_retry(|tx| {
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
            .write_tx_retry(|tx| {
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
        let (is_mapped_anime, seadex_entry) =
            if matches!(item.media_type.as_str(), "anime" | "movie" | "series") {
                self.resolve_anime_and_seadex_for_item(&item, None, auto_cfg.seadex_enabled)
                    .await
            } else {
                (false, None)
            };
        let seadex_match = seadex_entry.as_ref().and_then(|entry| {
            let parsed = marquee_domain::parser::parse_release_name(&row.release_title);
            marquee_integrations::quality_sync::match_release_to_seadex(
                entry,
                row.info_hash.as_deref(),
                &parsed,
            )
        });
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
        let is_anime_content = is_mapped_anime
            || item.media_type == "anime"
            || seadex_entry.is_some()
            || eff_profile.media_type.eq_ignore_ascii_case("anime")
            || eff_profile
                .simple_config
                .as_ref()
                .is_some_and(|c| c.archetype.starts_with("anime"));
        let item_is_daily = if item.media_type != "movie" {
            marquee_db::entities::series_details::Entity::find_by_id(item.id)
                .one(self.db.read().conn())
                .await?
                .is_some_and(|sd| sd.series_type.eq_ignore_ascii_case("daily"))
        } else {
            false
        };
        let is_daily_series = item_is_daily
            || eff_profile
                .simple_config
                .as_ref()
                .is_some_and(|c| c.enabled && c.archetype.eq_ignore_ascii_case("tv_daily"));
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
            skip_unscored_cfs: true,
            quality_tier_override: None,
            is_anime_content,
            is_daily_series,
            languages_explicit: false,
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
        let ep_runtime_by_id: HashMap<i64, i32> = if ep_ids.is_empty() {
            HashMap::new()
        } else {
            marquee_db::entities::episodes::Entity::find()
                .filter(marquee_db::entities::episodes::Column::MediaItemId.eq(item.id))
                .all(self.db.read().conn())
                .await?
                .into_iter()
                .filter_map(|e| e.runtime_mins.filter(|&m| m > 0).map(|m| (e.id, m)))
                .collect()
        };
        Ok(crate::acquisition::search::is_candidate_upgrade_over_target(
            &cand_eval,
            &crate::acquisition::search::UpgradeTargetContext {
                matched_ep_ids: ep_ids,
                existing_files: &files,
                file_ep_map: &file_ep_map,
                target_ep_mon: &target_ep_mon,
                runtime_mins: item.runtime_mins,
                ep_runtime_by_id: &ep_runtime_by_id,
                original_language: item.original_language.as_deref(),
                release_year: item.year,
                community_bad_groups: &bad_groups,
                seadex_entry: seadex_entry.as_ref(),
                seadex_best_bonus: Some(auto_cfg.seadex_best_bonus),
                seadex_preferred_bonus: Some(auto_cfg.seadex_preferred_bonus),
                is_mapped_anime: is_anime_content,
                is_daily_series,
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

        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();
        let max_per_hour = usize::try_from(auto_cfg.max_auto_grabs_per_hour.max(0)).unwrap_or(0);
        let mut hourly_grabs = if max_per_hour > 0 {
            let since = (Utc::now() - Duration::hours(1)).fixed_offset();
            let count = tracked_downloads::Entity::find()
                .filter(tracked_downloads::Column::GrabbedAt.gte(since))
                .count(self.db.read().conn())
                .await?;
            usize::try_from(count).unwrap_or(usize::MAX)
        } else {
            0
        };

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
        if max_per_hour > 0 && hourly_grabs >= max_per_hour {
            summary.skipped = due_rows.len();
            return Ok(summary);
        }
        let mut failed_protocols: HashSet<String> = HashSet::new();

        for row in due_rows {
            if max_per_hour > 0 && hourly_grabs >= max_per_hour {
                summary.skipped += 1;
                continue;
            }
            let id = PendingDelayedGrabId::new(row.id);
            let age_days = Utc::now()
                .signed_duration_since(row.created_at.with_timezone(&Utc))
                .num_days();
            if age_days >= DELAYED_GRAB_MAX_AGE_DAYS {
                summary.failed += 1;
                let reason_msg = format!(
                    "Cancelled after delayed grab exceeded max age of {DELAYED_GRAB_MAX_AGE_DAYS} days"
                );
                let _ = self
                    .mark_delayed_grab_terminal(id, DelayedGrabState::Cancelled, Some(reason_msg))
                    .await;
                continue;
            }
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

            match self.execute_delayed_grab(id, true).await {
                Ok(_) => {
                    summary.grabbed += 1;
                    hourly_grabs = hourly_grabs.saturating_add(1);
                }
                Err(CoreError::Conflict(_)) => {
                    summary.skipped += 1;
                    // Defer still-pending rows (e.g. blocked by max_concurrent_downloads or active
                    // claim); rows already cancelled/superseded ignore this WHERE state='pending' update.
                    let defer_until =
                        Utc::now() + Duration::minutes(DELAYED_GRAB_CIRCUIT_SKIP_MINS);
                    let _ = self
                        .schedule_delayed_grab_retry(id, None, defer_until)
                        .await;
                }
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

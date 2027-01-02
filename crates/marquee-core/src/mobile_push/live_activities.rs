//! Owner-scoped iOS Live Activity registration and throttled numeric progress dispatch.
//!
//! Owns `MobilePushService::{register_live_activity, delete_live_activity,
//! enqueue_progress_updates}`. Does *not* own APNs HTTP transport (`outbox.rs`).
//! Invariants: strictly rejects non-iOS/non-APNs devices; verifies episode belongs to target's
//! media item; enforces 10-activity cap per user; emits outbox updates only on stage change,
//! `|delta| >= 5%`, `>= 15s` elapsed, or terminal state (`available`/`failed`); outbox payloads
//! hold strictly numeric/enum state — zero titles, usernames, or URLs.

use chrono::{Duration, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set};
use secrecy::ExposeSecret;
use serde_json::json;

use marquee_db::PgLockExt;
use marquee_db::entities::{episodes, user_live_activities, user_push_devices, users, version_targets};
use marquee_domain::{EpisodeId, VersionTargetId};
use marquee_integrations::mobile_push::LiveActivityStage;

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::outbox::{OUTBOX_TOPIC_MOBILE_PUSH, OutboxDispatcher, OutboxEventInput};

use super::devices::validate_apns_token;
use super::{
    LiveActivityView, MAX_LIVE_ACTIVITIES_PER_USER, MobilePushService, RegisterLiveActivityInput,
    aad_mobile_live_activity,
};

const DEFAULT_ACTIVITY_TTL_HOURS: i64 = 8;
const MIN_ACTIVITY_TTL_HOURS: i64 = 1;
const MAX_ACTIVITY_TTL_HOURS: i64 = 24;
const PROGRESS_DELTA_THRESHOLD: i32 = 5;
const PROGRESS_MIN_INTERVAL_SECS: i64 = 15;

fn model_to_view(row: user_live_activities::Model) -> LiveActivityView {
    LiveActivityView {
        id: row.id,
        device_id: row.device_id,
        version_target_id: row.version_target_id,
        episode_id: row.episode_id,
        last_stage: row.last_stage,
        last_progress_pct: row.last_progress_pct,
        last_pushed_at: row.last_pushed_at.map(|dt| dt.with_timezone(&Utc)),
        expires_at: row.expires_at.with_timezone(&Utc),
        created_at: row.created_at.with_timezone(&Utc),
    }
}

fn should_emit_update(
    row: &user_live_activities::Model,
    stage: LiveActivityStage,
    progress_pct: u8,
    now: chrono::DateTime<Utc>,
) -> bool {
    // Terminal states are strictly monotonic; never regress an already-ended activity back to an
    // active progress update or overwrite its pending End outbox push.
    if matches!(row.last_stage.as_deref(), Some("available" | "failed")) {
        return false;
    }
    if stage.is_terminal() {
        return true;
    }
    if row.last_stage.as_deref() != Some(stage.as_str()) {
        return true;
    }
    let next_pct = i32::from(progress_pct.min(100));
    let delta_ok = match row.last_progress_pct {
        Some(prev) => (next_pct - prev).abs() >= PROGRESS_DELTA_THRESHOLD,
        None => true,
    };
    if delta_ok {
        return true;
    }
    match row.last_pushed_at {
        Some(prev_at) => (now - prev_at.with_timezone(&Utc)).num_seconds() >= PROGRESS_MIN_INTERVAL_SECS,
        None => true,
    }
}

impl MobilePushService {
    /// Registers an iOS APNs Live Activity token for sanitized numeric progress pushes.
    pub async fn register_live_activity(
        &self,
        principal: &AuthPrincipal,
        input: RegisterLiveActivityInput,
    ) -> Result<LiveActivityView, CoreError> {
        principal.require_session()?;
        principal.require_permission("library.view")?;
        if input.device_id <= 0 {
            return Err(CoreError::validation("device_id must be positive", Some("device_id")));
        }
        if input.version_target_id <= 0 {
            return Err(CoreError::validation(
                "version_target_id must be positive",
                Some("version_target_id"),
            ));
        }
        if let Some(eid) = input.episode_id
            && eid <= 0
        {
            return Err(CoreError::validation("episode_id must be positive", Some("episode_id")));
        }
        let clean_token = validate_apns_token(input.push_token.expose_secret())
            .map_err(|_| CoreError::validation("push_token must be 64..=200 hex characters", Some("push_token")))?;
        let ttl_hours = input.ttl_hours.unwrap_or(DEFAULT_ACTIVITY_TTL_HOURS);
        if !(MIN_ACTIVITY_TTL_HOURS..=MAX_ACTIVITY_TTL_HOURS).contains(&ttl_hours) {
            return Err(CoreError::validation(
                format!("ttl_hours must be between {MIN_ACTIVITY_TTL_HOURS} and {MAX_ACTIVITY_TTL_HOURS}"),
                Some("ttl_hours"),
            ));
        }

        let user_id = principal.user_id;
        let uid = user_id.to_string();
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let expires_at = (now + Duration::hours(ttl_hours)).fixed_offset();
        let secret_key = self.inner.secret_key.clone();

        let saved = self
            .inner
            .db
            .write_tx_retry(|tx| {
                let uid = uid.clone();
                let clean_token = clean_token.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    // Canonical PG lock order: lock version_targets BEFORE users to prevent 40P01
                    // deadlocks against target-locked pipelines that insert into user_notifications
                    // (acquiring FOR KEY SHARE on users).
                    let Some(target) = version_targets::Entity::find_by_id(input.version_target_id)
                        .lock_shared_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            input.version_target_id
                        )));
                    };
                    let Some(user) = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    let live_perms = super::dispatch::resolve_live_user_permissions_conn(
                        tx,
                        user_id,
                    )
                    .await?;
                    if !live_perms.is_some_and(|p| p.contains("library.view")) {
                        return Err(CoreError::Forbidden(
                            "Missing required permission 'library.view'".to_string(),
                        ));
                    }
                    let Some(device) = user_push_devices::Entity::find_by_id(input.device_id)
                        .filter(user_push_devices::Column::UserId.eq(&uid))
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Push device {} not found",
                            input.device_id
                        )));
                    };
                    if device.platform != "ios"
                        || device.transport != "relay"
                        || device.push_provider != "apns"
                    {
                        return Err(CoreError::validation(
                            "Live Activities require an iOS device registered with relay/apns transport",
                            Some("device_id"),
                        ));
                    }
                    if let Some(ep_id) = input.episode_id {
                        let Some(ep) = episodes::Entity::find_by_id(ep_id).one(tx).await? else {
                            return Err(CoreError::NotFound(format!("Episode {ep_id} not found")));
                        };
                        if ep.media_item_id != target.media_item_id {
                            return Err(CoreError::validation(
                                "episode_id does not belong to the requested version_target_id",
                                Some("episode_id"),
                            ));
                        }
                    }

                    let mut existing_q = user_live_activities::Entity::find()
                        .filter(user_live_activities::Column::UserId.eq(&uid))
                        .filter(user_live_activities::Column::DeviceId.eq(input.device_id))
                        .filter(
                            user_live_activities::Column::VersionTargetId
                                .eq(input.version_target_id),
                        );
                    existing_q = match input.episode_id {
                        Some(eid) => {
                            existing_q.filter(user_live_activities::Column::EpisodeId.eq(eid))
                        }
                        None => existing_q.filter(user_live_activities::Column::EpisodeId.is_null()),
                    };
                    if let Some(existing) = existing_q.lock_exclusive_pg(tx).one(tx).await? {
                        let aad = aad_mobile_live_activity(existing.id);
                        let enc = secret_key.encrypt_with_aad(&clean_token, &aad)?;
                        let was_terminal = matches!(
                            existing.last_stage.as_deref(),
                            Some("available" | "failed")
                        );
                        let mut am: user_live_activities::ActiveModel = existing.into();
                        am.push_token_enc = Set(enc);
                        am.expires_at = Set(expires_at);
                        if was_terminal {
                            am.last_stage = Set(None);
                            am.last_progress_pct = Set(None);
                            am.last_pushed_at = Set(None);
                        }
                        return Ok::<_, CoreError>(am.update(tx).await?);
                    }

                    let active_count = user_live_activities::Entity::find()
                        .filter(user_live_activities::Column::UserId.eq(&uid))
                        .filter(user_live_activities::Column::ExpiresAt.gt(now_fixed))
                        .count(tx)
                        .await?;
                    if active_count >= MAX_LIVE_ACTIVITIES_PER_USER {
                        return Err(CoreError::validation(
                            format!(
                                "Maximum of {MAX_LIVE_ACTIVITIES_PER_USER} active Live Activities per user reached"
                            ),
                            Some("live_activities"),
                        ));
                    }

                    let inserted = user_live_activities::ActiveModel {
                        user_id: Set(uid),
                        device_id: Set(input.device_id),
                        version_target_id: Set(input.version_target_id),
                        episode_id: Set(input.episode_id),
                        push_token_enc: Set(String::new()),
                        last_stage: Set(None),
                        last_progress_pct: Set(None),
                        last_pushed_at: Set(None),
                        expires_at: Set(expires_at),
                        created_at: Set(now_fixed),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let aad = aad_mobile_live_activity(inserted.id);
                    let enc = secret_key.encrypt_with_aad(&clean_token, &aad)?;
                    let mut am: user_live_activities::ActiveModel = inserted.into();
                    am.push_token_enc = Set(enc);
                    Ok::<_, CoreError>(am.update(tx).await?)
                })
            })
            .await?;

        Ok(model_to_view(saved))
    }

    /// Deletes an owner-scoped Live Activity registration.
    pub async fn delete_live_activity(
        &self,
        principal: &AuthPrincipal,
        activity_id: i64,
    ) -> Result<(), CoreError> {
        principal.require_session()?;
        if activity_id <= 0 {
            return Err(CoreError::NotFound("Live Activity not found".to_string()));
        }
        let uid = principal.user_id.to_string();
        self.inner
            .db
            .write_tx_retry(|tx| {
                let uid = uid.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    let res = user_live_activities::Entity::delete_many()
                        .filter(user_live_activities::Column::Id.eq(activity_id))
                        .filter(user_live_activities::Column::UserId.eq(&uid))
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Live Activity {activity_id} not found"
                        )));
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Throttles and enqueues sanitized numeric Live Activity outbox pushes for active
    /// subscribers of `(version_target_id, episode_ids)`. Fast `ReadDb` pre-check ensures zero
    /// write overhead when no Live Activities are registered.
    pub async fn enqueue_progress_updates(
        &self,
        version_target_id: VersionTargetId,
        episode_ids: &[EpisodeId],
        stage: LiveActivityStage,
        progress_pct: u8,
        eta_secs: Option<u32>,
    ) -> Result<usize, CoreError> {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let vt_raw = version_target_id.as_i64();
        let ep_cond = if episode_ids.is_empty() {
            Condition::any().add(user_live_activities::Column::EpisodeId.is_null())
        } else {
            let raw_ids: Vec<i64> = episode_ids.iter().map(|e| e.as_i64()).collect();
            Condition::any()
                .add(user_live_activities::Column::EpisodeId.is_null())
                .add(user_live_activities::Column::EpisodeId.is_in(raw_ids))
        };

        let candidates = user_live_activities::Entity::find()
            .filter(user_live_activities::Column::VersionTargetId.eq(vt_raw))
            .filter(user_live_activities::Column::ExpiresAt.gt(now_fixed))
            .filter(ep_cond.clone())
            .all(self.inner.db.read().conn())
            .await?;
        let clamped_pct = progress_pct.min(100);
        let clamped_eta = eta_secs.map(|e| e.min(86_400));
        if !candidates
            .iter()
            .any(|row| should_emit_update(row, stage, clamped_pct, now))
        {
            return Ok(0);
        }

        let enqueued = self
            .inner
            .db
            .write_tx_retry(|tx| {
                let ep_cond = ep_cond.clone();
                Box::pin(async move {
                    let rows = user_live_activities::Entity::find()
                        .filter(user_live_activities::Column::VersionTargetId.eq(vt_raw))
                        .filter(user_live_activities::Column::ExpiresAt.gt(now_fixed))
                        .filter(ep_cond)
                        .order_by_asc(user_live_activities::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;
                    let mut count = 0usize;
                    for row in rows {
                        if !should_emit_update(&row, stage, clamped_pct, now) {
                            continue;
                        }
                        let activity_id = row.id;
                        let mut am: user_live_activities::ActiveModel = row.into();
                        am.last_stage = Set(Some(stage.as_str().to_string()));
                        am.last_progress_pct = Set(Some(i32::from(clamped_pct)));
                        am.last_pushed_at = Set(Some(now_fixed));
                        am.update(tx).await?;

                        let dedup_key = if stage.is_terminal() {
                            format!("mobile_live_activity:{activity_id}:end")
                        } else {
                            format!("mobile_live_activity:{activity_id}")
                        };
                        OutboxDispatcher::enqueue_in_tx(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MOBILE_PUSH.to_string(),
                                dedup_key: Some(dedup_key),
                                payload: json!({
                                    "kind": "live_activity",
                                    "activity_id": activity_id,
                                    "stage": stage.as_str(),
                                    "progress_pct": clamped_pct,
                                    "eta_secs": clamped_eta,
                                }),
                            },
                        )
                        .await?;
                        count += 1;
                    }
                    Ok::<usize, CoreError>(count)
                })
            })
            .await?;

        Ok(enqueued)
    }
}

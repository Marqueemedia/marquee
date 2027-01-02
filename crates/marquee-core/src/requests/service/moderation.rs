//! Media request moderation actions (`approve`, `decline`, `cancel`/`delete`, `retry`).
//!
//! Owns status transitions for existing requests, target-lock conflict re-validation on approve
//! and retry, and atomic outbox notification/email dispatch. Does *not* own request creation
//! (`create`), read queries (`queries`), or fulfillment orchestration (`fulfill`).
//! Invariants: reloads live actor principal (`IamService::resolve_live_principal_tx`) inside every
//! `write_tx`; acquires normalized target advisory locks before row locks on approve/retry.

use std::collections::HashSet;
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{media_request_seasons, media_requests};
use marquee_domain::{
    MediaRequestId, MediaType, QualityProfileId, RequestStatus, TvQuotaMode, UserId,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set};
use serde_json::json;

use super::super::RequestService;
use super::super::policy::{
    CONFIG_KEY_REQUESTS_SETTINGS, compute_user_quota_conn, is_unlimited_quota,
    is_unrestricted_manager, resolve_principal_profile_grants_conn,
};
use super::super::types::{
    ApproveRequestInput, BulkRequestAction, BulkRequestActionInput, BulkRequestActionItemResult,
    BulkRequestActionResult, DeclineRequestInput, MediaRequestView, RequestSettings,
    UpdateRequestInput,
};
use super::{
    MAX_DECLINE_REASON_CHARS, MAX_NOTE_CHARS, clean_opt_multiline,
    ensure_no_conflict_or_already_available_tx, normalize_seasons, request_target_lock_key,
    resolve_existing_media_item_id_conn, update_request_seasons_status_tx,
    validate_quality_profile_tx, validate_target_library_tx,
};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::iam::IamService;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OUTBOX_TOPIC_EMAIL_SEND, OutboxDispatcher, OutboxEventInput};

impl RequestService {
    async fn peek_request_target(
        &self,
        id: MediaRequestId,
    ) -> Result<(MediaType, i32), CoreError> {
        let Some((mt_raw, tmdb_id)) = media_requests::Entity::find_by_id(id.as_i64())
            .select_only()
            .column(media_requests::Column::MediaType)
            .column(media_requests::Column::TmdbId)
            .into_tuple::<(String, i32)>()
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Request {} not found",
                id.as_i64()
            )));
        };
        Ok((MediaType::from_str(&mt_raw)?, tmdb_id))
    }

    /// Approves a `pending` request (with optional profile/library/season overrides) and
    /// fulfills it into `CatalogService` + `TargetService`.
    pub async fn approve_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
        input: ApproveRequestInput,
    ) -> Result<MediaRequestView, CoreError> {
        principal.require_permission("requests.manage")?;
        let now = Utc::now().fixed_offset();
        let override_seasons = match input.seasons {
            Some(ref s) => Some(normalize_seasons(s)?),
            None => None,
        };
        let (peek_mt, peek_tmdb) = self.peek_request_target(id).await?;
        let principal_clone = principal.clone();
        let config_store = self.config_store.clone();

        self.db
            .write_tx_retry(|tx| {
                let principal_clone = principal_clone.clone();
                let override_seasons = override_seasons.clone();
                let config_store = config_store.clone();
                Box::pin(async move {
                    let target_lock = request_target_lock_key(peek_mt, peek_tmdb);
                    let req_lock = format!("marquee:req:id:{}", id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(
                        tx,
                        &[target_lock.as_str(), req_lock.as_str()],
                    )
                    .await?;

                    let live_principal =
                        IamService::resolve_live_principal_tx(tx, &principal_clone).await?;
                    live_principal.require_permission("requests.manage")?;

                    let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Request {} not found",
                            id.as_i64()
                        )));
                    };
                    let current = RequestStatus::from_str(&row.status)?;
                    if current != RequestStatus::Pending {
                        return Err(CoreError::Conflict(format!(
                            "Only pending requests can be approved (current status: '{}')",
                            current.as_str()
                        )));
                    }

                    let media_type = MediaType::from_str(&row.media_type)?;
                    if media_type != peek_mt || row.tmdb_id != peek_tmdb {
                        return Err(CoreError::Conflict(
                            "Request target changed concurrently; please retry".to_string(),
                        ));
                    }
                    if !is_unrestricted_manager(&live_principal) {
                        let (actor_grants, _) =
                            resolve_principal_profile_grants_conn(tx, &live_principal, media_type)
                                .await?;
                        let pid = QualityProfileId::new(row.quality_profile_id);
                        if !actor_grants.iter().any(|g| g.quality_profile_id == pid) {
                            return Err(CoreError::Forbidden(
                                "Cannot retry a request for a quality profile you do not hold"
                                    .to_string(),
                            ));
                        }
                    }

                    let effective_profile_id = input
                        .quality_profile_id
                        .unwrap_or_else(|| QualityProfileId::new(row.quality_profile_id));
                    if !is_unrestricted_manager(&live_principal) {
                        let (actor_grants, _) =
                            resolve_principal_profile_grants_conn(tx, &live_principal, media_type)
                                .await?;
                        if !actor_grants
                            .iter()
                            .any(|g| g.quality_profile_id == effective_profile_id)
                        {
                            return Err(CoreError::Forbidden(
                                "Cannot approve a request for a quality profile you do not hold"
                                    .to_string(),
                            ));
                        }
                    }
                    if let Some(pid) = input.quality_profile_id {
                        validate_quality_profile_tx(tx, pid, media_type).await?;
                    }
                    if let Some(lib_id) = input.target_library_id {
                        validate_target_library_tx(tx, lib_id.as_i64(), media_type).await?;
                    }

                    let existing_seasons: Vec<i32> = if media_type == MediaType::Movie {
                        Vec::new()
                    } else if let Some(ref new_s) = override_seasons {
                        if new_s.is_empty() {
                            return Err(CoreError::validation(
                                "At least one season must be selected",
                                Some("seasons"),
                            ));
                        }
                        if row.user_id == live_principal.user_id.to_string()
                            && !is_unlimited_quota(&live_principal)
                        {
                            let req_settings: RequestSettings = config_store
                                .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                                .await?
                                .unwrap_or_default();
                            if req_settings.tv_quota_mode == TvQuotaMode::Season {
                                let orig_count = media_request_seasons::Entity::find()
                                    .select_only()
                                    .column(media_request_seasons::Column::SeasonNumber)
                                    .filter(media_request_seasons::Column::RequestId.eq(id.as_i64()))
                                    .into_tuple::<i32>()
                                    .all(tx)
                                    .await?
                                    .len() as i32;
                                let delta = (new_s.len() as i32) - orig_count;
                                if delta > 0 {
                                    let quota = compute_user_quota_conn(
                                        tx,
                                        &live_principal,
                                        &req_settings,
                                        now.with_timezone(&Utc),
                                    )
                                    .await?;
                                    if !quota.tv.unlimited
                                        && quota.tv.remaining.is_some_and(|rem| delta > rem)
                                    {
                                        return Err(CoreError::Forbidden(
                                            "Adding these seasons would exceed your rolling TV request quota"
                                                .to_string(),
                                        ));
                                    }
                                }
                            }
                        }
                        new_s.clone()
                    } else {
                        media_request_seasons::Entity::find()
                            .select_only()
                            .column(media_request_seasons::Column::SeasonNumber)
                            .filter(media_request_seasons::Column::RequestId.eq(id.as_i64()))
                            .into_tuple::<i32>()
                            .all(tx)
                            .await?
                    };

                    let existing_media_item_id = match row.media_item_id {
                        Some(mid) => Some(mid),
                        None => {
                            resolve_existing_media_item_id_conn(
                                tx,
                                media_type,
                                row.tmdb_id,
                                row.tvdb_id,
                            )
                            .await?
                        }
                    };
                    ensure_no_conflict_or_already_available_tx(
                        tx,
                        media_type,
                        row.tmdb_id,
                        effective_profile_id,
                        existing_media_item_id,
                        &existing_seasons,
                        Some(row.id),
                    )
                    .await?;

                    let req_title = row.title.clone();
                    let req_uid = row.user_id.clone();

                    let mut active: media_requests::ActiveModel = row.into();
                    if let Some(pid) = input.quality_profile_id {
                        active.quality_profile_id = Set(pid.as_i64());
                    }
                    if let Some(lib_id) = input.target_library_id {
                        active.target_library_id = Set(Some(lib_id.as_i64()));
                    }
                    if let Some(mf) = input.monitor_future_seasons
                        && media_type != MediaType::Movie
                    {
                        active.monitor_future_seasons = Set(mf);
                    }
                    active.status = Set(RequestStatus::Approved.as_str().to_string());
                    active.reviewed_by = Set(Some(live_principal.user_id.to_string()));
                    active.reviewed_at = Set(Some(now));
                    active.decline_reason = Set(None);
                    active.failure_reason = Set(None);
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    if let Some(new_seasons) = override_seasons
                        && media_type != MediaType::Movie
                    {
                        media_request_seasons::Entity::delete_many()
                            .filter(media_request_seasons::Column::RequestId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                        for sn in new_seasons {
                            media_request_seasons::ActiveModel {
                                request_id: Set(id.as_i64()),
                                season_number: Set(sn),
                                status: Set(RequestStatus::Approved.as_str().to_string()),
                                created_at: Set(now),
                                updated_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                        }
                    } else {
                        update_request_seasons_status_tx(
                            tx,
                            id.as_i64(),
                            RequestStatus::Approved,
                            now,
                        )
                        .await?;
                    }

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: Some(format!("request_approved:{}", id.as_i64())),
                            payload: json!({
                                "event": "request_approved",
                                "request_id": id.as_i64(),
                                "user_id": req_uid,
                                "title": format!("Request Approved: {req_title}"),
                                "message": format!("Your request for '{req_title}' has been approved."),
                            }),
                        },
                    )
                    .await?;

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_EMAIL_SEND.to_string(),
                            dedup_key: Some(format!("email:request_approved:{}", id.as_i64())),
                            payload: json!({
                                "kind": "user_notification",
                                "event": "request_approved",
                                "request_id": id.as_i64(),
                                "user_id": req_uid,
                                "title": format!("Request Approved: {req_title}"),
                                "message": format!("Your request for '{req_title}' has been approved."),
                            }),
                        },
                    )
                    .await?;
                    if let Ok(uid) = req_uid.parse::<marquee_domain::UserId>() {
                        let _ = crate::mobile_push::enqueue_mobile_notification_for_users_tx(
                            tx,
                            &[uid],
                            None,
                            &crate::mobile_push::MobileNotificationInput {
                                category: "request_approved".to_string(),
                                title: format!("Request Approved: {req_title}"),
                                body: format!("Your request for '{req_title}' has been approved."),
                                deep_link: Some(format!("marquee://request/{}", id.as_i64())),
                                metadata: crate::mobile_push::MobileNotificationMetadata {
                                    request_id: Some(id.as_i64()),
                                    actions: vec!["open_media".to_string()],
                                    ..Default::default()
                                },
                            },
                        )
                        .await?;
                    }

                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.fulfill_approved_request(id).await
    }

    /// Declines a `pending` or `failed` request, freeing the requester's rolling quota immediately.
    pub async fn decline_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
        input: DeclineRequestInput,
    ) -> Result<MediaRequestView, CoreError> {
        principal.require_permission("requests.manage")?;
        let now = Utc::now().fixed_offset();
        let reason =
            clean_opt_multiline(input.reason.as_deref(), MAX_DECLINE_REASON_CHARS, "reason")?;
        let principal_clone = principal.clone();

        let owner_uid = self
            .db
            .write_tx_retry(|tx| {
                let principal_clone = principal_clone.clone();
                let reason = reason.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:req:id:{}", id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let live_principal =
                        IamService::resolve_live_principal_tx(tx, &principal_clone).await?;
                    live_principal.require_permission("requests.manage")?;

                    let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Request {} not found",
                            id.as_i64()
                        )));
                    };
                    let current = RequestStatus::from_str(&row.status)?;
                    if !matches!(current, RequestStatus::Pending | RequestStatus::Failed) {
                        return Err(CoreError::Conflict(format!(
                            "Only pending or failed requests can be declined (current status: '{}')",
                            current.as_str()
                        )));
                    }

                    let req_title = row.title.clone();
                    let req_uid = row.user_id.clone();

                    let mut active: media_requests::ActiveModel = row.into();
                    active.status = Set(RequestStatus::Declined.as_str().to_string());
                    active.reviewed_by = Set(Some(live_principal.user_id.to_string()));
                    active.reviewed_at = Set(Some(now));
                    active.decline_reason = Set(reason.clone());
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    update_request_seasons_status_tx(tx, id.as_i64(), RequestStatus::Declined, now)
                        .await?;

                    let declined_msg = match reason {
                        Some(ref r) => format!("Your request for '{req_title}' was declined: {r}"),
                        None => format!("Your request for '{req_title}' was declined."),
                    };
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: Some(format!("request_declined:{}", id.as_i64())),
                            payload: json!({
                                "event": "request_declined",
                                "request_id": id.as_i64(),
                                "user_id": req_uid,
                                "title": format!("Request Declined: {req_title}"),
                                "message": declined_msg,
                            }),
                        },
                    )
                    .await?;

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_EMAIL_SEND.to_string(),
                            dedup_key: Some(format!("email:request_declined:{}", id.as_i64())),
                            payload: json!({
                                "kind": "user_notification",
                                "event": "request_declined",
                                "request_id": id.as_i64(),
                                "user_id": req_uid,
                                "title": format!("Request Declined: {req_title}"),
                                "message": declined_msg,
                            }),
                        },
                    )
                    .await?;
                    if let Ok(uid) = req_uid.parse::<marquee_domain::UserId>() {
                        let _ = crate::mobile_push::enqueue_mobile_notification_for_users_tx(
                            tx,
                            &[uid],
                            None,
                            &crate::mobile_push::MobileNotificationInput {
                                category: "request_declined".to_string(),
                                title: format!("Request Declined: {req_title}"),
                                body: declined_msg.clone(),
                                deep_link: Some(format!("marquee://request/{}", id.as_i64())),
                                metadata: crate::mobile_push::MobileNotificationMetadata {
                                    request_id: Some(id.as_i64()),
                                    ..Default::default()
                                },
                            },
                        )
                        .await?;
                    }

                    Ok::<_, CoreError>(req_uid)
                })
            })
            .await?;

        if let Ok(uid) = owner_uid.parse::<UserId>() {
            self.events.publish(DomainEvent::RequestUpdated {
                request_id: id,
                user_id: uid,
                status: RequestStatus::Declined,
            });
        }

        self.load_request_view_by_id(id).await
    }

    /// Cancels the requester's own `pending` request (freeing quota) or, for `requests.manage`,
    /// deletes any request outright.
    pub async fn cancel_or_delete_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let principal_clone = principal.clone();

        let (owner_uid_str, new_status) = self
            .db
            .write_tx_retry(|tx| {
                let principal_clone = principal_clone.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:req:id:{}", id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let live_principal =
                        IamService::resolve_live_principal_tx(tx, &principal_clone).await?;
                    let can_manage = live_principal.has_permission("requests.manage");
                    let principal_uid_str = live_principal.user_id.to_string();

                    let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Request {} not found",
                            id.as_i64()
                        )));
                    };
                    let owner = row.user_id.clone();
                    let status = RequestStatus::from_str(&row.status)?;

                    if can_manage {
                        if owner == principal_uid_str
                            && !is_unlimited_quota(&live_principal)
                            && status.counts_toward_quota()
                            && status != RequestStatus::Pending
                        {
                            return Err(CoreError::Forbidden(
                                "Cannot delete your own approved or fulfilled request without 'requests.unlimited' permission"
                                    .to_string(),
                            ));
                        }
                        media_requests::Entity::delete_by_id(id.as_i64())
                            .exec(tx)
                            .await?;
                        return Ok::<_, CoreError>((owner, RequestStatus::Cancelled));
                    }

                    if owner != principal_uid_str {
                        return Err(CoreError::Forbidden(
                            "You can only cancel your own pending requests".to_string(),
                        ));
                    }
                    if status != RequestStatus::Pending {
                        return Err(CoreError::Conflict(format!(
                            "Only pending requests can be cancelled (current status: '{}')",
                            status.as_str()
                        )));
                    }

                    let mut active: media_requests::ActiveModel = row.into();
                    active.status = Set(RequestStatus::Cancelled.as_str().to_string());
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    update_request_seasons_status_tx(
                        tx,
                        id.as_i64(),
                        RequestStatus::Cancelled,
                        now,
                    )
                    .await?;

                    Ok::<_, CoreError>((owner, RequestStatus::Cancelled))
                })
            })
            .await?;

        if let Ok(uid) = owner_uid_str.parse::<UserId>() {
            self.events.publish(DomainEvent::RequestUpdated {
                request_id: id,
                user_id: uid,
                status: new_status,
            });
        }

        Ok(())
    }

    async fn peek_request_scope(
        &self,
        id: MediaRequestId,
    ) -> Result<(MediaType, i32, String), CoreError> {
        let Some((mt_raw, tmdb_id, user_id)) = media_requests::Entity::find_by_id(id.as_i64())
            .select_only()
            .column(media_requests::Column::MediaType)
            .column(media_requests::Column::TmdbId)
            .column(media_requests::Column::UserId)
            .into_tuple::<(String, i32, String)>()
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Request {} not found",
                id.as_i64()
            )));
        };
        Ok((MediaType::from_str(&mt_raw)?, tmdb_id, user_id))
    }

    /// Updates a `pending` request (owner with `requests.create` or manager with `requests.manage`).
    pub async fn update_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
        input: UpdateRequestInput,
    ) -> Result<MediaRequestView, CoreError> {
        if !principal.has_permission("requests.create")
            && !principal.has_permission("requests.manage")
        {
            return Err(CoreError::Forbidden(
                "Missing required permission 'requests.create'".to_string(),
            ));
        }
        let override_seasons = match input.seasons {
            Some(ref s) => Some(normalize_seasons(s)?),
            None => None,
        };
        let note_provided = input.note.is_some();
        let cleaned_note = clean_opt_multiline(input.note.as_deref(), MAX_NOTE_CHARS, "note")?;
        if input.clear_target_library && input.target_library_id.is_some() {
            return Err(CoreError::validation(
                "Cannot specify both target_library_id and clear_target_library",
                Some("target_library_id"),
            ));
        }
        if input.clear_note && cleaned_note.is_some() {
            return Err(CoreError::validation(
                "Cannot specify both note and clear_note",
                Some("note"),
            ));
        }

        let (peek_mt, peek_tmdb, peek_owner_uid) = self.peek_request_scope(id).await?;
        let now = Utc::now().fixed_offset();
        let principal_clone = principal.clone();
        let config_store = self.config_store.clone();

        let owner_uid_str = self
            .db
            .write_tx_retry(|tx| {
                let principal_clone = principal_clone.clone();
                let override_seasons = override_seasons.clone();
                let cleaned_note = cleaned_note.clone();
                let config_store = config_store.clone();
                let peek_owner_uid = peek_owner_uid.clone();
                Box::pin(async move {
                    let user_lock = format!("marquee:req:user:{peek_owner_uid}");
                    let target_lock = request_target_lock_key(peek_mt, peek_tmdb);
                    let req_lock = format!("marquee:req:id:{}", id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(
                        tx,
                        &[user_lock.as_str(), target_lock.as_str(), req_lock.as_str()],
                    )
                    .await?;

                    let live_principal =
                        IamService::resolve_live_principal_tx(tx, &principal_clone).await?;
                    let can_manage = live_principal.has_permission("requests.manage");
                    if !can_manage && !live_principal.has_permission("requests.create") {
                        return Err(CoreError::Forbidden(
                            "Missing required permission 'requests.create'".to_string(),
                        ));
                    }

                    let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Request {} not found",
                            id.as_i64()
                        )));
                    };
                    let current = RequestStatus::from_str(&row.status)?;
                    if current != RequestStatus::Pending {
                        return Err(CoreError::Conflict(format!(
                            "Only pending requests can be edited (current status: '{}')",
                            current.as_str()
                        )));
                    }

                    let media_type = MediaType::from_str(&row.media_type)?;
                    if media_type != peek_mt || row.tmdb_id != peek_tmdb || row.user_id != peek_owner_uid {
                        return Err(CoreError::Conflict(
                            "Request target changed concurrently; please retry".to_string(),
                        ));
                    }

                    let is_owner = row.user_id == live_principal.user_id.to_string();
                    if !can_manage && !is_owner {
                        return Err(CoreError::Forbidden(
                            "You can only edit your own pending requests".to_string(),
                        ));
                    }
                    if !can_manage && (input.target_library_id.is_some() || input.clear_target_library) {
                        return Err(CoreError::Forbidden(
                            "Only request managers can modify target_library_id".to_string(),
                        ));
                    }

                    let req_settings: RequestSettings = config_store
                        .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                        .await?
                        .unwrap_or_default();
                    if !can_manage && !req_settings.allow_requester_note && cleaned_note.is_some() {
                        return Err(CoreError::Forbidden(
                            "Requester notes are disabled".to_string(),
                        ));
                    }

                    let effective_profile_id = input
                        .quality_profile_id
                        .unwrap_or_else(|| QualityProfileId::new(row.quality_profile_id));
                    if let Some(pid) = input.quality_profile_id {
                        validate_quality_profile_tx(tx, pid, media_type).await?;
                        if !is_unrestricted_manager(&live_principal) {
                            let (actor_grants, _) =
                                resolve_principal_profile_grants_conn(tx, &live_principal, media_type)
                                    .await?;
                            if !actor_grants.iter().any(|g| g.quality_profile_id == pid) {
                                return Err(CoreError::Forbidden(format!(
                                    "You do not have permission to request quality profile {}",
                                    pid.as_i64()
                                )));
                            }
                        }
                    }

                    if let Some(lib_id) = input.target_library_id {
                        validate_target_library_tx(tx, lib_id.as_i64(), media_type).await?;
                    }

                    let orig_seasons: Vec<i32> = if media_type == MediaType::Movie {
                        Vec::new()
                    } else {
                        media_request_seasons::Entity::find()
                            .select_only()
                            .column(media_request_seasons::Column::SeasonNumber)
                            .filter(media_request_seasons::Column::RequestId.eq(id.as_i64()))
                            .into_tuple::<i32>()
                            .all(tx)
                            .await?
                    };

                    let effective_seasons = if media_type == MediaType::Movie {
                        Vec::new()
                    } else if let Some(ref new_s) = override_seasons {
                        if new_s.is_empty() {
                            return Err(CoreError::validation(
                                "At least one season must be selected",
                                Some("seasons"),
                            ));
                        }
                        if req_settings.tv_quota_mode == TvQuotaMode::Season {
                            let delta = (new_s.len() as i32) - (orig_seasons.len() as i32);
                            if delta > 0 && !is_unlimited_quota(&live_principal) {
                                let quota_subject = if !can_manage || is_owner {
                                    Some(live_principal.clone())
                                } else if let Ok(owner_uid) = row.user_id.parse::<UserId>() {
                                    IamService::load_active_principal_conn(tx, owner_uid).await?
                                } else {
                                    None
                                };
                                if let Some(subj) = quota_subject {
                                    let quota = compute_user_quota_conn(
                                        tx,
                                        &subj,
                                        &req_settings,
                                        now.with_timezone(&Utc),
                                    )
                                    .await?;
                                    if !quota.tv.unlimited
                                        && quota.tv.remaining.is_some_and(|rem| delta > rem)
                                    {
                                        return Err(CoreError::TooManyRequests(
                                            "Adding these seasons would exceed the rolling TV request quota"
                                                .to_string(),
                                        ));
                                    }
                                }
                            }
                        }
                        new_s.clone()
                    } else {
                        orig_seasons
                    };

                    let existing_media_item_id = match row.media_item_id {
                        Some(mid) => Some(mid),
                        None => {
                            resolve_existing_media_item_id_conn(
                                tx,
                                media_type,
                                row.tmdb_id,
                                row.tvdb_id,
                            )
                            .await?
                        }
                    };
                    ensure_no_conflict_or_already_available_tx(
                        tx,
                        media_type,
                        row.tmdb_id,
                        effective_profile_id,
                        existing_media_item_id,
                        &effective_seasons,
                        Some(row.id),
                    )
                    .await?;

                    let owner_uid_str = row.user_id.clone();
                    let mut active: media_requests::ActiveModel = row.into();
                    if let Some(pid) = input.quality_profile_id {
                        active.quality_profile_id = Set(pid.as_i64());
                    }
                    if input.clear_target_library {
                        active.target_library_id = Set(None);
                    } else if let Some(lib_id) = input.target_library_id {
                        active.target_library_id = Set(Some(lib_id.as_i64()));
                    }
                    if let Some(mf) = input.monitor_future_seasons
                        && media_type != MediaType::Movie
                    {
                        active.monitor_future_seasons = Set(mf);
                    }
                    if input.clear_note {
                        active.note = Set(None);
                    } else if note_provided {
                        active.note = Set(cleaned_note);
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    if let Some(new_seasons) = override_seasons
                        && media_type != MediaType::Movie
                    {
                        media_request_seasons::Entity::delete_many()
                            .filter(media_request_seasons::Column::RequestId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                        for sn in new_seasons {
                            media_request_seasons::ActiveModel {
                                request_id: Set(id.as_i64()),
                                season_number: Set(sn),
                                status: Set(RequestStatus::Pending.as_str().to_string()),
                                created_at: Set(now),
                                updated_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                        }
                    }

                    Ok::<_, CoreError>(owner_uid_str)
                })
            })
            .await?;

        if let Ok(uid) = owner_uid_str.parse::<UserId>() {
            self.events.publish(DomainEvent::RequestUpdated {
                request_id: id,
                user_id: uid,
                status: RequestStatus::Pending,
            });
        }

        self.load_request_view_by_id(id).await
    }

    /// Executes a bulk `approve`, `decline`, or `delete` action over up to 100 deduplicated
    /// request IDs. Returns `400` on empty/invalid IDs and `404` when none of the IDs exist.
    pub async fn bulk_request_action(
        &self,
        principal: &AuthPrincipal,
        input: BulkRequestActionInput,
    ) -> Result<BulkRequestActionResult, CoreError> {
        principal.require_permission("requests.manage")?;
        if input.request_ids.is_empty() {
            return Err(CoreError::validation(
                "request_ids must not be empty",
                Some("request_ids"),
            ));
        }
        if input.request_ids.len() > 100 {
            return Err(CoreError::validation(
                "request_ids cannot exceed 100 items",
                Some("request_ids"),
            ));
        }
        let reason = clean_opt_multiline(
            input.decline_reason.as_deref(),
            MAX_DECLINE_REASON_CHARS,
            "decline_reason",
        )?;

        let mut seen = HashSet::new();
        let mut deduped = Vec::with_capacity(input.request_ids.len());
        for id in input.request_ids {
            if id.as_i64() <= 0 {
                return Err(CoreError::validation(
                    "request_ids must contain positive integers",
                    Some("request_ids"),
                ));
            }
            if seen.insert(id.as_i64()) {
                deduped.push(id);
            }
        }

        let raw_ids: Vec<i64> = deduped.iter().map(|id| id.as_i64()).collect();
        let existing_count: usize = media_requests::Entity::find()
            .select_only()
            .column(media_requests::Column::Id)
            .filter(media_requests::Column::Id.is_in(raw_ids))
            .into_tuple::<i64>()
            .all(self.db.read().conn())
            .await?
            .len();
        if existing_count == 0 {
            return Err(CoreError::NotFound(
                "None of the specified requests were found".to_string(),
            ));
        }

        let mut succeeded = 0usize;
        let mut failed = 0usize;
        let mut results = Vec::with_capacity(deduped.len());

        for id in deduped {
            let outcome = match input.action {
                BulkRequestAction::Approve => self
                    .approve_request(principal, id, ApproveRequestInput::default())
                    .await
                    .map(|v| Some(v.status)),
                BulkRequestAction::Decline => self
                    .decline_request(
                        principal,
                        id,
                        DeclineRequestInput {
                            reason: reason.clone(),
                        },
                    )
                    .await
                    .map(|v| Some(v.status)),
                BulkRequestAction::Delete => self
                    .cancel_or_delete_request(principal, id)
                    .await
                    .map(|()| None),
            };
            match outcome {
                Ok(status) => {
                    succeeded += 1;
                    results.push(BulkRequestActionItemResult {
                        request_id: id,
                        ok: true,
                        status,
                        error: None,
                    });
                }
                Err(err) => {
                    failed += 1;
                    results.push(BulkRequestActionItemResult {
                        request_id: id,
                        ok: false,
                        status: None,
                        error: Some(err.to_string()),
                    });
                }
            }
        }

        Ok(BulkRequestActionResult {
            action: input.action,
            succeeded,
            failed,
            results,
        })
    }

    /// Retries fulfillment for a `failed` (or stalled `approved`) request after re-verifying
    /// live actor permissions and normalized target conflict/availability checks.
    pub async fn retry_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
    ) -> Result<MediaRequestView, CoreError> {
        principal.require_permission("requests.manage")?;
        let now = Utc::now().fixed_offset();
        let (peek_mt, peek_tmdb) = self.peek_request_target(id).await?;
        let principal_clone = principal.clone();

        self.db
            .write_tx_retry(|tx| {
                let principal_clone = principal_clone.clone();
                Box::pin(async move {
                    let target_lock = request_target_lock_key(peek_mt, peek_tmdb);
                    let req_lock = format!("marquee:req:id:{}", id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(
                        tx,
                        &[target_lock.as_str(), req_lock.as_str()],
                    )
                    .await?;

                    let live_principal =
                        IamService::resolve_live_principal_tx(tx, &principal_clone).await?;
                    live_principal.require_permission("requests.manage")?;

                    let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Request {} not found",
                            id.as_i64()
                        )));
                    };
                    let current = RequestStatus::from_str(&row.status)?;
                    if !matches!(current, RequestStatus::Failed | RequestStatus::Approved) {
                        return Err(CoreError::Conflict(format!(
                            "Only failed or approved requests can be retried (current status: '{}')",
                            current.as_str()
                        )));
                    }

                    let media_type = MediaType::from_str(&row.media_type)?;
                    if media_type != peek_mt || row.tmdb_id != peek_tmdb {
                        return Err(CoreError::Conflict(
                            "Request target changed concurrently; please retry".to_string(),
                        ));
                    }
                    if !is_unrestricted_manager(&live_principal) {
                        let (actor_grants, _) =
                            resolve_principal_profile_grants_conn(tx, &live_principal, media_type)
                                .await?;
                        let pid = QualityProfileId::new(row.quality_profile_id);
                        if !actor_grants.iter().any(|g| g.quality_profile_id == pid) {
                            return Err(CoreError::Forbidden(
                                "Cannot retry a request for a quality profile you do not hold"
                                    .to_string(),
                            ));
                        }
                    }

                    let seasons = if media_type == MediaType::Movie {
                        Vec::new()
                    } else {
                        media_request_seasons::Entity::find()
                            .select_only()
                            .column(media_request_seasons::Column::SeasonNumber)
                            .filter(media_request_seasons::Column::RequestId.eq(id.as_i64()))
                            .into_tuple::<i32>()
                            .all(tx)
                            .await?
                    };
                    let existing_media_item_id = match row.media_item_id {
                        Some(mid) => Some(mid),
                        None => {
                            resolve_existing_media_item_id_conn(
                                tx,
                                media_type,
                                row.tmdb_id,
                                row.tvdb_id,
                            )
                            .await?
                        }
                    };
                    ensure_no_conflict_or_already_available_tx(
                        tx,
                        media_type,
                        row.tmdb_id,
                        QualityProfileId::new(row.quality_profile_id),
                        existing_media_item_id,
                        &seasons,
                        Some(row.id),
                    )
                    .await?;

                    let mut active: media_requests::ActiveModel = row.into();
                    active.status = Set(RequestStatus::Approved.as_str().to_string());
                    active.failure_reason = Set(None);
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    update_request_seasons_status_tx(tx, id.as_i64(), RequestStatus::Approved, now)
                        .await?;

                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.fulfill_approved_request(id).await
    }
}

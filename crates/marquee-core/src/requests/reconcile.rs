//! Transactional request availability reconciliation and `RequestTargetLifecycleHook`.
//!
//! Owns `reconcile_requests_for_target_tx` and the `TargetLifecycleHook` implementation wired into
//! `CatalogService`, `TargetService`, `ScannerService`, and `ImportService` during `AppRuntime` bootstrap.
//! Does *not* own request submission/approval (`requests::service`) or fulfillment (`requests::fulfill`).
//! Invariants: executes entirely inside the caller's `DatabaseTransaction` with zero external I/O,
//! enqueues `request_available` outbox notifications atomically, and returns post-commit `DomainEvent`s.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    episodes, media_external_ids, media_items, media_request_seasons, media_requests,
    version_target_episodes, version_targets,
};
use marquee_domain::{
    LibraryId, MediaItemId, MediaRequestId, MediaType, RequestStatus, UserId, VersionTargetId,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::json;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::hooks::TargetLifecycleHook;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OUTBOX_TOPIC_EMAIL_SEND, OutboxDispatcher, OutboxEventInput};

fn is_episode_aired(ep: &episodes::Model, now: DateTime<Utc>) -> bool {
    if let Some(ts) = ep.air_timestamp {
        return ts.with_timezone(&Utc) <= now;
    }
    if let Some(ref date_str) = ep.air_date {
        let trimmed = date_str.trim();
        if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
            return d <= now.date_naive();
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
            return dt.with_timezone(&Utc) <= now;
        }
    }
    // Episodes without air dates (TBA) are not yet aired unless a file already exists for them.
    false
}

/// Evaluates whether any open (`approved`, `processing`, `partially_available`) requests linked
/// to `version_target_id` have become `partially_available` or `available` after a file import
/// or rollup recomputation. Runs inside the caller's write transaction so `outbox_events` are
/// persisted atomically with the file commit.
///
/// Returns `(request_id, user_id, new_status)` for every request whose status changed, so the
/// caller can publish `DomainEvent::RequestUpdated` after the transaction commits.
pub(crate) async fn reconcile_requests_for_target_tx(
    tx: &DatabaseTransaction,
    version_target_id: VersionTargetId,
) -> Result<Vec<(MediaRequestId, UserId, RequestStatus)>, CoreError> {
    let open_requests = media_requests::Entity::find()
        .filter(media_requests::Column::VersionTargetId.eq(version_target_id.as_i64()))
        .filter(media_requests::Column::Status.is_in([
            RequestStatus::Approved.as_str(),
            RequestStatus::Processing.as_str(),
            RequestStatus::PartiallyAvailable.as_str(),
        ]))
        .order_by_asc(media_requests::Column::Id)
        .lock_exclusive_pg(tx)
        .all(tx)
        .await?;

    if open_requests.is_empty() {
        return Ok(Vec::new());
    }

    let Some(target) = version_targets::Entity::find_by_id(version_target_id.as_i64())
        .one(tx)
        .await?
    else {
        return Ok(Vec::new());
    };

    let now_utc = Utc::now();
    let now = now_utc.fixed_offset();

    // Lazily load episode availability only when at least one request is TV/Anime.
    let needs_episodes = open_requests.iter().any(|r| {
        matches!(
            MediaType::from_str(&r.media_type),
            Ok(MediaType::Series | MediaType::Anime)
        )
    });

    let mut episodes_by_season: HashMap<i32, Vec<episodes::Model>> = HashMap::new();
    let mut have_file_ep_ids: HashSet<i64> = HashSet::new();
    let mut seasons_by_req: HashMap<i64, Vec<media_request_seasons::Model>> = HashMap::new();
    if needs_episodes {
        let ep_rows = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(target.media_item_id))
            .all(tx)
            .await?;
        for ep in ep_rows {
            episodes_by_season
                .entry(ep.season_number)
                .or_default()
                .push(ep);
        }
        let vte_rows = version_target_episodes::Entity::find()
            .filter(version_target_episodes::Column::VersionTargetId.eq(target.id))
            .filter(version_target_episodes::Column::HasFile.eq(true))
            .all(tx)
            .await?;
        for vte in vte_rows {
            have_file_ep_ids.insert(vte.episode_id);
        }
        let tv_req_ids: Vec<i64> = open_requests
            .iter()
            .filter(|r| {
                matches!(
                    MediaType::from_str(&r.media_type),
                    Ok(MediaType::Series | MediaType::Anime)
                )
            })
            .map(|r| r.id)
            .collect();
        for chunk in tv_req_ids.chunks(500) {
            let srows = media_request_seasons::Entity::find()
                .filter(media_request_seasons::Column::RequestId.is_in(chunk.to_vec()))
                .all(tx)
                .await?;
            for s in srows {
                seasons_by_req.entry(s.request_id).or_default().push(s);
            }
        }
    }

    let mut changed = Vec::new();

    for req in open_requests {
        let Ok(media_type) = MediaType::from_str(&req.media_type) else {
            continue;
        };
        let Ok(old_status) = RequestStatus::from_str(&req.status) else {
            continue;
        };

        let new_status = match media_type {
            MediaType::Movie => {
                if target.file_count > 0 {
                    RequestStatus::Available
                } else {
                    old_status
                }
            }
            MediaType::Series | MediaType::Anime => {
                let season_rows = seasons_by_req.remove(&req.id).unwrap_or_default();
                if season_rows.is_empty() {
                    if target.available_episode_count > 0
                        && target.missing_monitored_count == 0
                    {
                        RequestStatus::Available
                    } else if target.available_episode_count > 0 {
                        RequestStatus::PartiallyAvailable
                    } else {
                        old_status
                    }
                } else {
                    let mut all_available = true;
                    let mut any_available_or_partial = false;

                    for srow in season_rows {
                        let Ok(old_s_status) = RequestStatus::from_str(&srow.status) else {
                            all_available = false;
                            continue;
                        };
                        let eps = episodes_by_season
                            .get(&srow.season_number)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);

                        let new_s_status = if eps.is_empty() {
                            old_s_status
                        } else {
                            let aired_or_present: Vec<&episodes::Model> = eps
                                .iter()
                                .filter(|e| {
                                    is_episode_aired(e, now_utc)
                                        || have_file_ep_ids.contains(&e.id)
                                })
                                .collect();
                            let eligible: Vec<&episodes::Model> = if aired_or_present.is_empty() {
                                eps.iter().collect()
                            } else {
                                aired_or_present
                            };
                            let have_count = eligible
                                .iter()
                                .filter(|e| have_file_ep_ids.contains(&e.id))
                                .count();
                            if !eligible.is_empty() && have_count >= eligible.len() {
                                RequestStatus::Available
                            } else if have_count > 0 {
                                RequestStatus::PartiallyAvailable
                            } else {
                                old_s_status
                            }
                        };

                        if new_s_status != old_s_status {
                            let mut active: media_request_seasons::ActiveModel = srow.into();
                            active.status = Set(new_s_status.as_str().to_string());
                            active.updated_at = Set(now);
                            active.update(tx).await?;
                        }

                        if new_s_status != RequestStatus::Available {
                            all_available = false;
                        }
                        if matches!(
                            new_s_status,
                            RequestStatus::Available | RequestStatus::PartiallyAvailable
                        ) {
                            any_available_or_partial = true;
                        }
                    }

                    if all_available {
                        RequestStatus::Available
                    } else if any_available_or_partial {
                        RequestStatus::PartiallyAvailable
                    } else {
                        old_status
                    }
                }
            }
        };

        if new_status != old_status {
            let req_id = MediaRequestId::new(req.id);
            let req_title = req.title.clone();
            let req_media_type = req.media_type.clone();
            let req_media_item_id = req.media_item_id;
            let req_user_id_str = req.user_id.clone();

            let mut active: media_requests::ActiveModel = req.into();
            active.status = Set(new_status.as_str().to_string());
            active.updated_at = Set(now);
            active.update(tx).await?;

            if new_status == RequestStatus::Available {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                        dedup_key: Some(format!("request_available:{}", req_id.as_i64())),
                        payload: json!({
                            "event": "request_available",
                            "request_id": req_id.as_i64(),
                            "user_id": req_user_id_str,
                            "media_type": req_media_type,
                            "title": format!("Request Available: {req_title}"),
                            "message": format!("'{req_title}' is now available in your library."),
                        }),
                    },
                )
                .await?;

                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_EMAIL_SEND.to_string(),
                        dedup_key: Some(format!("email:request_available:{}", req_id.as_i64())),
                        payload: json!({
                            "kind": "user_notification",
                            "event": "request_available",
                            "request_id": req_id.as_i64(),
                            "user_id": req_user_id_str,
                            "media_type": req_media_type,
                            "title": format!("Request Available: {req_title}"),
                            "message": format!("'{req_title}' is now available in your library."),
                        }),
                    },
                )
                .await?;
                if let Ok(uid) = req_user_id_str.parse::<UserId>() {
                    let deep_link = req_media_item_id
                        .map(|m| format!("marquee://media/{m}"))
                        .or_else(|| Some(format!("marquee://request/{}", req_id.as_i64())));
                    let _ = crate::mobile_push::enqueue_mobile_notification_for_users_tx(
                        tx,
                        &[uid],
                        None,
                        &crate::mobile_push::MobileNotificationInput {
                            category: "request_available".to_string(),
                            title: format!("Request Available: {req_title}"),
                            body: format!("'{req_title}' is now available in your library."),
                            deep_link,
                            metadata: crate::mobile_push::MobileNotificationMetadata {
                                media_item_id: req_media_item_id,
                                request_id: Some(req_id.as_i64()),
                                actions: vec!["open_media".to_string()],
                                ..Default::default()
                            },
                        },
                    )
                    .await?;
                }
            }

            if let Ok(uid) = req_user_id_str.parse::<UserId>() {
                changed.push((req_id, uid, new_status));
            }
        }
    }

    Ok(changed)
}

fn rows_to_request_events(rows: Vec<(i64, String, String)>) -> Vec<DomainEvent> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(rows.len());
    for (req_id, uid_raw, status_raw) in rows {
        if !seen.insert(req_id) {
            continue;
        }
        if let (Ok(user_id), Ok(status)) = (
            UserId::from_str(&uid_raw),
            RequestStatus::from_str(&status_raw),
        ) {
            out.push(DomainEvent::RequestUpdated {
                request_id: MediaRequestId::new(req_id),
                user_id,
                status,
            });
        }
    }
    out
}

/// Stateless Core-to-Sidecar hook implementing [`TargetLifecycleHook`] for `media_requests`.
///
/// Registered onto Core media pipelines (`CatalogService`, `TargetService`, `ScannerService`,
/// `ImportService`) during `AppRuntime` bootstrap so Core modules never import `media_requests`
/// or `crate::requests`.
pub struct RequestTargetLifecycleHook;

#[async_trait]
impl TargetLifecycleHook for RequestTargetLifecycleHook {
    async fn on_target_changed_tx(
        &self,
        tx: &DatabaseTransaction,
        version_target_id: VersionTargetId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        // Keep `media_requests.target_library_id` in sync after cross-library relocations,
        // and archive fulfilled requests when a target becomes unmonitored with zero files
        // and no populated sibling target (e.g. Retention PruneTarget with keep_unmonitored_target).
        let mut archived_events = Vec::new();
        if let Some(target) = version_targets::Entity::find_by_id(version_target_id.as_i64())
            .one(tx)
            .await?
        {
            let locked_reqs = media_requests::Entity::find()
                .filter(media_requests::Column::VersionTargetId.eq(version_target_id.as_i64()))
                .order_by_asc(media_requests::Column::Id)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            let stale_ids: Vec<i64> = locked_reqs
                .iter()
                .filter(|r| r.target_library_id != Some(target.library_id))
                .map(|r| r.id)
                .collect();
            for chunk in stale_ids.chunks(400) {
                media_requests::Entity::update_many()
                    .col_expr(
                        media_requests::Column::TargetLibraryId,
                        Expr::value(Some(target.library_id)),
                    )
                    .filter(media_requests::Column::Id.is_in(chunk.to_vec()))
                    .exec(tx)
                    .await?;
            }
            if !target.monitored && target.file_count == 0 {
                let has_populated_sibling = version_targets::Entity::find()
                    .filter(version_targets::Column::MediaItemId.eq(target.media_item_id))
                    .filter(version_targets::Column::Id.ne(target.id))
                    .filter(version_targets::Column::FileCount.gt(0))
                    .one(tx)
                    .await?
                    .is_some();
                if !has_populated_sibling {
                    let now = Utc::now().fixed_offset();
                    for row in locked_reqs {
                        if row.status == RequestStatus::Available.as_str()
                            || row.status == RequestStatus::PartiallyAvailable.as_str()
                        {
                            let req_id = row.id;
                            let uid = row.user_id.clone();
                            let mut am: media_requests::ActiveModel = row.into();
                            am.status = Set(RequestStatus::Archived.as_str().to_string());
                            am.updated_at = Set(now);
                            am.update(tx).await?;
                            media_request_seasons::Entity::update_many()
                                .col_expr(
                                    media_request_seasons::Column::Status,
                                    Expr::value(RequestStatus::Archived.as_str().to_string()),
                                )
                                .col_expr(media_request_seasons::Column::UpdatedAt, Expr::value(now))
                                .filter(media_request_seasons::Column::RequestId.eq(req_id))
                                .filter(media_request_seasons::Column::Status.is_in([
                                    RequestStatus::Available.as_str(),
                                    RequestStatus::PartiallyAvailable.as_str(),
                                ]))
                                .exec(tx)
                                .await?;
                            archived_events.push((
                                req_id,
                                uid,
                                RequestStatus::Archived.as_str().to_string(),
                            ));
                        }
                    }
                }
            }
        }
        let changed = reconcile_requests_for_target_tx(tx, version_target_id).await?;
        let mut out: Vec<DomainEvent> = changed
            .into_iter()
            .map(|(request_id, user_id, status)| DomainEvent::RequestUpdated {
                request_id,
                user_id,
                status,
            })
            .collect();
        out.extend(rows_to_request_events(archived_events));
        Ok(out)
    }

    async fn on_target_replaced_tx(
        &self,
        tx: &DatabaseTransaction,
        replaced_target_id: VersionTargetId,
        new_target_id: VersionTargetId,
        new_library_id: LibraryId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        // Lock requests for both targets in ascending `id` order before updating to avoid
        // PostgreSQL AB/BA deadlocks with ascending request lockers.
        let _locked = media_requests::Entity::find()
            .filter(
                media_requests::Column::VersionTargetId
                    .is_in([replaced_target_id.as_i64(), new_target_id.as_i64()]),
            )
            .order_by_asc(media_requests::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        media_requests::Entity::update_many()
            .col_expr(
                media_requests::Column::VersionTargetId,
                Expr::value(Some(new_target_id.as_i64())),
            )
            .col_expr(
                media_requests::Column::TargetLibraryId,
                Expr::value(Some(new_library_id.as_i64())),
            )
            .filter(media_requests::Column::VersionTargetId.eq(replaced_target_id.as_i64()))
            .exec(tx)
            .await?;
        Ok(Vec::new())
    }

    async fn before_target_deleted_tx(
        &self,
        tx: &DatabaseTransaction,
        version_target_id: VersionTargetId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let rows = media_requests::Entity::find()
            .filter(media_requests::Column::VersionTargetId.eq(version_target_id.as_i64()))
            .order_by_asc(media_requests::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let now = Utc::now().fixed_offset();
        let mut events_rows = Vec::with_capacity(rows.len());
        for row in rows {
            let status_out = if row.status == RequestStatus::Processing.as_str() {
                let req_id = row.id;
                let uid = row.user_id.clone();
                let mut am: media_requests::ActiveModel = row.into();
                am.version_target_id = Set(None);
                am.status = Set(RequestStatus::Failed.as_str().to_string());
                am.failure_reason = Set(Some("Linked media target was deleted".to_string()));
                am.updated_at = Set(now);
                am.update(tx).await?;
                media_request_seasons::Entity::update_many()
                    .col_expr(
                        media_request_seasons::Column::Status,
                        Expr::value(RequestStatus::Failed.as_str().to_string()),
                    )
                    .col_expr(media_request_seasons::Column::UpdatedAt, Expr::value(now))
                    .filter(media_request_seasons::Column::RequestId.eq(req_id))
                    .filter(
                        media_request_seasons::Column::Status
                            .eq(RequestStatus::Processing.as_str()),
                    )
                    .exec(tx)
                    .await?;
                (req_id, uid, RequestStatus::Failed.as_str().to_string())
            } else if row.status == RequestStatus::Available.as_str()
                || row.status == RequestStatus::PartiallyAvailable.as_str()
            {
                let sibling_opt = if let Some(mid) = row.media_item_id {
                    let exact = version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(mid))
                        .filter(version_targets::Column::Id.ne(version_target_id.as_i64()))
                        .filter(version_targets::Column::FileCount.gt(0))
                        .filter(
                            version_targets::Column::QualityProfileId.eq(row.quality_profile_id),
                        )
                        .order_by_asc(version_targets::Column::Id)
                        .one(tx)
                        .await?;
                    if exact.is_some() {
                        exact
                    } else {
                        // Fall back to any populated surviving sibling (e.g. after DowngradeToSibling).
                        version_targets::Entity::find()
                            .filter(version_targets::Column::MediaItemId.eq(mid))
                            .filter(version_targets::Column::Id.ne(version_target_id.as_i64()))
                            .filter(version_targets::Column::FileCount.gt(0))
                            .order_by_asc(version_targets::Column::Id)
                            .one(tx)
                            .await?
                    }
                } else {
                    None
                };
                if let Some(sib) = sibling_opt {
                    let req_id = row.id;
                    let uid = row.user_id.clone();
                    let status_kept = row.status.clone();
                    let mut am: media_requests::ActiveModel = row.into();
                    am.version_target_id = Set(Some(sib.id));
                    am.target_library_id = Set(Some(sib.library_id));
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    (req_id, uid, status_kept)
                } else {
                    let req_id = row.id;
                    let uid = row.user_id.clone();
                    let mut am: media_requests::ActiveModel = row.into();
                    am.version_target_id = Set(None);
                    am.status = Set(RequestStatus::Archived.as_str().to_string());
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    media_request_seasons::Entity::update_many()
                        .col_expr(
                            media_request_seasons::Column::Status,
                            Expr::value(RequestStatus::Archived.as_str().to_string()),
                        )
                        .col_expr(media_request_seasons::Column::UpdatedAt, Expr::value(now))
                        .filter(media_request_seasons::Column::RequestId.eq(req_id))
                        .filter(media_request_seasons::Column::Status.is_in([
                            RequestStatus::Available.as_str(),
                            RequestStatus::PartiallyAvailable.as_str(),
                        ]))
                        .exec(tx)
                        .await?;
                    (req_id, uid, RequestStatus::Archived.as_str().to_string())
                }
            } else {
                (row.id, row.user_id, row.status)
            };
            events_rows.push(status_out);
        }
        Ok(rows_to_request_events(events_rows))
    }

    async fn before_media_deleted_tx(
        &self,
        tx: &DatabaseTransaction,
        media_item_id: MediaItemId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let rows = media_requests::Entity::find()
            .filter(media_requests::Column::MediaItemId.eq(media_item_id.as_i64()))
            .order_by_asc(media_requests::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let now = Utc::now().fixed_offset();
        let mut events_rows = Vec::with_capacity(rows.len());
        for row in rows {
            let status_out = if row.status == RequestStatus::Processing.as_str() {
                let req_id = row.id;
                let uid = row.user_id.clone();
                let mut am: media_requests::ActiveModel = row.into();
                am.media_item_id = Set(None);
                am.version_target_id = Set(None);
                am.status = Set(RequestStatus::Failed.as_str().to_string());
                am.failure_reason = Set(Some("Linked media item was deleted".to_string()));
                am.updated_at = Set(now);
                am.update(tx).await?;
                media_request_seasons::Entity::update_many()
                    .col_expr(
                        media_request_seasons::Column::Status,
                        Expr::value(RequestStatus::Failed.as_str().to_string()),
                    )
                    .col_expr(media_request_seasons::Column::UpdatedAt, Expr::value(now))
                    .filter(media_request_seasons::Column::RequestId.eq(req_id))
                    .filter(
                        media_request_seasons::Column::Status
                            .eq(RequestStatus::Processing.as_str()),
                    )
                    .exec(tx)
                    .await?;
                (req_id, uid, RequestStatus::Failed.as_str().to_string())
            } else if row.status == RequestStatus::Available.as_str()
                || row.status == RequestStatus::PartiallyAvailable.as_str()
            {
                let req_id = row.id;
                let uid = row.user_id.clone();
                let mut am: media_requests::ActiveModel = row.into();
                am.media_item_id = Set(None);
                am.version_target_id = Set(None);
                am.status = Set(RequestStatus::Archived.as_str().to_string());
                am.updated_at = Set(now);
                am.update(tx).await?;
                media_request_seasons::Entity::update_many()
                    .col_expr(
                        media_request_seasons::Column::Status,
                        Expr::value(RequestStatus::Archived.as_str().to_string()),
                    )
                    .col_expr(media_request_seasons::Column::UpdatedAt, Expr::value(now))
                    .filter(media_request_seasons::Column::RequestId.eq(req_id))
                    .filter(media_request_seasons::Column::Status.is_in([
                        RequestStatus::Available.as_str(),
                        RequestStatus::PartiallyAvailable.as_str(),
                    ]))
                    .exec(tx)
                    .await?;
                (req_id, uid, RequestStatus::Archived.as_str().to_string())
            } else {
                (row.id, row.user_id, row.status)
            };
            events_rows.push(status_out);
        }
        Ok(rows_to_request_events(events_rows))
    }

    async fn on_media_merged_tx(
        &self,
        tx: &DatabaseTransaction,
        from_media_item_id: MediaItemId,
        to_media_item_id: MediaItemId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let locked_rows = media_requests::Entity::find()
            .filter(media_requests::Column::MediaItemId.eq(from_media_item_id.as_i64()))
            .order_by_asc(media_requests::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        if locked_rows.is_empty() {
            return Ok(Vec::new());
        }

        let dest_item = media_items::Entity::find_by_id(to_media_item_id.as_i64())
            .one(tx)
            .await?;
        let dest_ext = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(to_media_item_id.as_i64()))
            .all(tx)
            .await?;
        let dest_tmdb_provider = dest_item.as_ref().map(|d| {
            if d.media_type == MediaType::Movie.as_str() {
                "tmdb_movie"
            } else {
                "tmdb_tv"
            }
        });
        let dest_tmdb_id = dest_tmdb_provider.and_then(|prov| {
            dest_ext
                .iter()
                .find(|e| e.provider == prov)
                .and_then(|e| e.external_id.parse::<i32>().ok())
                .filter(|&v| v > 0)
        });
        let dest_tvdb_id = dest_ext
            .iter()
            .find(|e| e.provider == "tvdb")
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&v| v > 0);
        let dest_imdb_id = dest_ext
            .iter()
            .find(|e| e.provider == "imdb")
            .map(|e| e.external_id.clone());

        let now = Utc::now().fixed_offset();
        let mut events_rows = Vec::with_capacity(locked_rows.len());
        for row in locked_rows {
            let rid = row.id;
            let uid = row.user_id.clone();
            let status_str = row.status.clone();
            let mut active: media_requests::ActiveModel = row.into();
            active.media_item_id = Set(Some(to_media_item_id.as_i64()));
            if let Some(ref dest) = dest_item {
                if let Some(tid) = dest_tmdb_id {
                    active.tmdb_id = Set(tid);
                }
                active.tvdb_id = Set(dest_tvdb_id);
                active.imdb_id = Set(dest_imdb_id.clone());
                active.title = Set(dest.title.clone());
                active.year = Set(dest.year);
                active.poster_url = Set(dest.poster_url.clone());
            }
            active.updated_at = Set(now);
            active.update(tx).await?;
            events_rows.push((rid, uid, status_str));
        }
        Ok(rows_to_request_events(events_rows))
    }

    async fn on_media_rematched_tx(
        &self,
        tx: &DatabaseTransaction,
        media_item_id: MediaItemId,
        new_tmdb_id: Option<i32>,
        new_tvdb_id: Option<i32>,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let locked_rows = media_requests::Entity::find()
            .filter(media_requests::Column::MediaItemId.eq(media_item_id.as_i64()))
            .order_by_asc(media_requests::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        if locked_rows.is_empty() {
            return Ok(Vec::new());
        }

        let now = Utc::now().fixed_offset();
        let mut events_rows = Vec::new();
        for row in locked_rows {
            let identity_changed = match (new_tmdb_id, new_tvdb_id) {
                (Some(tid), _) => row.tmdb_id != tid,
                (None, Some(tvdb)) => row.tvdb_id != Some(tvdb),
                (None, None) => false,
            };
            if !identity_changed {
                continue;
            }
            let rid = row.id;
            let uid = row.user_id.clone();
            let status_str = row.status.clone();
            let was_processing = status_str == RequestStatus::Processing.as_str();
            let mut active: media_requests::ActiveModel = row.into();
            active.media_item_id = Set(None);
            active.version_target_id = Set(None);
            active.updated_at = Set(now);
            let status_out = if was_processing {
                active.status = Set(RequestStatus::Failed.as_str().to_string());
                active.failure_reason = Set(Some(
                    "Linked media item was rematched to a different title".to_string(),
                ));
                media_request_seasons::Entity::update_many()
                    .col_expr(
                        media_request_seasons::Column::Status,
                        Expr::value(RequestStatus::Failed.as_str()),
                    )
                    .col_expr(
                        media_request_seasons::Column::UpdatedAt,
                        Expr::value(now),
                    )
                    .filter(media_request_seasons::Column::RequestId.eq(rid))
                    .filter(
                        media_request_seasons::Column::Status
                            .eq(RequestStatus::Processing.as_str()),
                    )
                    .exec(tx)
                    .await?;
                (rid, uid, RequestStatus::Failed.as_str().to_string())
            } else {
                (rid, uid, status_str)
            };
            active.update(tx).await?;
            events_rows.push(status_out);
        }
        Ok(rows_to_request_events(events_rows))
    }
}

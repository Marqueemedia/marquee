use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, Utc};
use marquee_db::entities::{
    episodes, media_request_seasons, media_requests, version_target_episodes, version_targets,
};
use marquee_domain::{MediaRequestId, MediaType, RequestStatus, UserId, VersionTargetId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set,
};
use serde_json::json;

use crate::error::CoreError;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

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
    // Episodes without air dates are treated as aired/available for matching.
    true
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
                let season_rows = media_request_seasons::Entity::find()
                    .filter(media_request_seasons::Column::RequestId.eq(req.id))
                    .all(tx)
                    .await?;
                if season_rows.is_empty() {
                    if target.file_count > 0 || target.available_episode_count > 0 {
                        RequestStatus::Available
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
                            let aired: Vec<&episodes::Model> = eps
                                .iter()
                                .filter(|e| is_episode_aired(e, now_utc))
                                .collect();
                            let eligible: Vec<&episodes::Model> = if aired.is_empty() {
                                eps.iter().collect()
                            } else {
                                aired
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
            }

            if let Ok(uid) = req_user_id_str.parse::<UserId>() {
                changed.push((req_id, uid, new_status));
            }
        }
    }

    Ok(changed)
}

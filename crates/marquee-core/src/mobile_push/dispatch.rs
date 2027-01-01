//! Transactional mobile inbox + push outbox fan-out helpers for Core and sidecar mutations.
//!
//! Owns [`resolve_live_user_permissions_conn`], [`resolve_active_users_with_permission_tx`],
//! [`enqueue_mobile_notification_for_users_tx`], and
//! [`enqueue_mobile_notification_for_permission_tx`]. Does *not* own HTTP delivery (`outbox.rs`)
//! or sidecar domain logic.
//! Invariants: acquires zero advisory locks so helpers compose cleanly inside any caller's
//! `write_tx`; `outbox_events.payload_json` stores strictly opaque integer IDs (zero plaintext
//! titles, secrets, or tokens).

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set};
use serde_json::json;

use marquee_db::entities::{
    user_notifications, user_push_devices, user_push_preferences, users,
};
use marquee_domain::UserId;
use marquee_integrations::mobile_push::validate_mobile_deep_link;

use crate::auth::load_principal_conn;
use crate::error::CoreError;
use crate::outbox::{OUTBOX_TOPIC_MOBILE_PUSH, OutboxDispatcher, OutboxEventInput};

use super::preferences::merge_categories_json;
use super::{
    MAX_INBOX_BODY_CHARS, MAX_INBOX_TITLE_CHARS, MobileNotificationInput, truncate_utf8_chars,
};

/// Loads the live effective permission set for `user_id`, returning `None` if the user does not
/// exist or is currently disabled.
pub async fn resolve_live_user_permissions_conn<C: ConnectionTrait>(
    conn: &C,
    user_id: UserId,
) -> Result<Option<BTreeSet<String>>, CoreError> {
    let Some(user) = users::Entity::find_by_id(user_id.to_string())
        .one(conn)
        .await?
    else {
        return Ok(None);
    };
    if user.disabled {
        return Ok(None);
    }
    let principal = load_principal_conn(conn, &user).await?;
    Ok(Some(principal.permissions))
}

/// Returns sorted active (`!disabled`) user IDs that hold `permission` right now inside `tx`.
pub async fn resolve_active_users_with_permission_tx(
    tx: &DatabaseTransaction,
    permission: &str,
) -> Result<Vec<UserId>, CoreError> {
    let active_users = users::Entity::find()
        .filter(users::Column::Disabled.eq(false))
        .all(tx)
        .await?;
    let mut matched = Vec::new();
    for user in active_users {
        let principal = load_principal_conn(tx, &user).await?;
        if principal.has_permission(permission) {
            matched.push(principal.user_id);
        }
    }
    matched.sort_unstable();
    matched.dedup();
    Ok(matched)
}

/// Inserts `user_notifications` inbox rows and zero-secret `mobile.push_send` outbox events for
/// each eligible recipient inside the caller's existing `write_tx`.
pub async fn enqueue_mobile_notification_for_users_tx(
    tx: &DatabaseTransaction,
    user_ids: &[UserId],
    required_permission: Option<&str>,
    input: &MobileNotificationInput,
) -> Result<usize, CoreError> {
    if user_ids.is_empty() {
        return Ok(0);
    }
    let mut sorted_ids: Vec<UserId> = user_ids.to_vec();
    sorted_ids.sort_unstable();
    sorted_ids.dedup();

    let clean_title = truncate_utf8_chars(&input.title, MAX_INBOX_TITLE_CHARS);
    let clean_body = truncate_utf8_chars(&input.body, MAX_INBOX_BODY_CHARS);
    let clean_deep_link = input
        .deep_link
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && validate_mobile_deep_link(s).is_ok())
        .map(str::to_string);
    let metadata_json = {
        let is_empty = input.metadata.media_item_id.is_none()
            && input.metadata.request_id.is_none()
            && input.metadata.issue_id.is_none()
            && input.metadata.version_target_id.is_none()
            && input.metadata.artwork_path.is_none()
            && input.metadata.actions.is_empty()
            && input.metadata.stage.is_none()
            && input.metadata.progress_pct.is_none()
            && input.metadata.eta_secs.is_none();
        if is_empty {
            None
        } else {
            serde_json::to_string(&input.metadata).ok()
        }
    };

    let uid_strs: Vec<String> = sorted_ids.iter().map(ToString::to_string).collect();
    let user_rows = users::Entity::find()
        .filter(users::Column::Id.is_in(uid_strs.clone()))
        .filter(users::Column::Disabled.eq(false))
        .all(tx)
        .await?;
    if user_rows.is_empty() {
        return Ok(0);
    }

    let mut eligible_uids: Vec<String> = Vec::with_capacity(user_rows.len());
    for user in user_rows {
        if let Some(perm) = required_permission {
            let principal = load_principal_conn(tx, &user).await?;
            if !principal.has_permission(perm) {
                continue;
            }
        }
        eligible_uids.push(user.id);
    }
    if eligible_uids.is_empty() {
        return Ok(0);
    }
    eligible_uids.sort();

    let pref_rows = user_push_preferences::Entity::find()
        .filter(user_push_preferences::Column::UserId.is_in(eligible_uids.clone()))
        .all(tx)
        .await?;
    let prefs_map: HashMap<String, (bool, std::collections::BTreeMap<String, bool>)> = pref_rows
        .into_iter()
        .map(|p| (p.user_id, (p.enabled, merge_categories_json(&p.categories_json))))
        .collect();

    let device_rows = user_push_devices::Entity::find()
        .filter(user_push_devices::Column::UserId.is_in(eligible_uids.clone()))
        .filter(user_push_devices::Column::Transport.ne("direct_poll"))
        .all(tx)
        .await?;
    let mut devices_by_user: HashMap<String, Vec<i64>> = HashMap::new();
    for dev in device_rows {
        devices_by_user.entry(dev.user_id).or_default().push(dev.id);
    }

    let now = Utc::now().fixed_offset();
    let mut inbox_count = 0usize;
    for uid in eligible_uids {
        let notif = user_notifications::ActiveModel {
            user_id: Set(uid.clone()),
            category: Set(truncate_utf8_chars(&input.category, 48)),
            title: Set(clean_title.clone()),
            body: Set(clean_body.clone()),
            deep_link: Set(clean_deep_link.clone()),
            metadata_json: Set(metadata_json.clone()),
            read_at: Set(None),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;
        inbox_count += 1;

        let push_allowed = match prefs_map.get(&uid) {
            Some((enabled, cats)) => {
                *enabled && cats.get(&input.category).copied().unwrap_or(true)
            }
            None => true,
        };
        if !push_allowed {
            continue;
        }
        if let Some(dev_ids) = devices_by_user.get(&uid) {
            for &dev_id in dev_ids {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MOBILE_PUSH.to_string(),
                        dedup_key: Some(format!("mobile_push:{dev_id}:{}", notif.id)),
                        payload: json!({
                            "kind": "notification",
                            "notification_id": notif.id,
                            "device_id": dev_id,
                        }),
                    },
                )
                .await?;
            }
        }
    }

    Ok(inbox_count)
}

/// Fan-out helper targeting all active users currently holding `required_permission`.
pub async fn enqueue_mobile_notification_for_permission_tx(
    tx: &DatabaseTransaction,
    required_permission: &str,
    input: &MobileNotificationInput,
) -> Result<usize, CoreError> {
    let uids = resolve_active_users_with_permission_tx(tx, required_permission).await?;
    enqueue_mobile_notification_for_users_tx(tx, &uids, None, input).await
}

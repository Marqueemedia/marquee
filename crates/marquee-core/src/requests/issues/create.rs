//! Media issue reporting, duplicate-ticket watcher coalescing, watch toggling, and comments.
//!
//! Owns `RequestService::{report_issue, set_issue_watch, add_issue_comment}`.
//! Invariants: requires available files on the reported version target / episode; coalesces
//! duplicates by `(media_item_id, season_number, episode_id, category)` into
//! `media_issue_watchers`; serializes per-item creation with `lock_exclusive_pg` on `media_items`;
//! caps non-staff callers at `MAX_OPEN_ISSUES_PER_NON_STAFF_USER` active reports; rejects watching
//! or non-staff commenting on closed tickets; forces `is_staff_only = false` for non-staff.

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{
    episodes, media_file_episodes, media_files, media_issue_comments, media_issue_watchers,
    media_issues, media_items, seasons, version_targets,
};
use marquee_domain::MediaItemId;
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::json;

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::outbox::{OUTBOX_TOPIC_NOTIFICATION_DISPATCH, OutboxDispatcher, OutboxEventInput};
use crate::requests::RequestService;

use super::queries::hydrate_issue_views_conn;
use super::{
    CreateMediaIssueInput, MAX_ISSUE_COMMENT_CHARS, MAX_ISSUE_DESCRIPTION_CHARS,
    MAX_OPEN_ISSUES_PER_NON_STAFF_USER, MediaIssueCommentView, MediaIssueCreateResult,
    MediaIssueView,
};

impl RequestService {
    /// Opens a media issue against an available movie/version or episode, or coalesces onto an
    /// existing active issue matching `(media_item_id, season_number, episode_id, category)` as a
    /// watcher.
    pub async fn report_issue(
        &self,
        actor: &AuthPrincipal,
        input: CreateMediaIssueInput,
    ) -> Result<MediaIssueCreateResult, CoreError> {
        let description = input.description.trim().to_string();
        if description.chars().count() > MAX_ISSUE_DESCRIPTION_CHARS {
            return Err(CoreError::validation(
                format!("description must be {MAX_ISSUE_DESCRIPTION_CHARS} characters or fewer"),
                Some("description"),
            ));
        }
        if description
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
        {
            return Err(CoreError::validation(
                "description contains invalid control characters",
                Some("description"),
            ));
        }

        let is_staff = actor.has_permission("requests.manage");
        let actor_uid_str = actor.user_id.to_string();
        let actor_username = actor.username.clone();
        let category_str = input.category.as_str().to_string();
        let now = Utc::now().fixed_offset();

        let (issue_row, coalesced) = self
            .db
            .write_tx_retry(|tx| {
                let description = description.clone();
                let actor_uid_str = actor_uid_str.clone();
                let actor_username = actor_username.clone();
                let category_str = category_str.clone();
                Box::pin(async move {
                    // Canonical PG lock: serialize duplicate coalescing & non-staff cap checks per item.
                    let item = media_items::Entity::find_by_id(input.media_item_id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Media item {} not found",
                                input.media_item_id.as_i64()
                            ))
                        })?;

                    let is_movie = item.media_type == "movie";
                    if is_movie && (input.season_number.is_some() || input.episode_id.is_some()) {
                        return Err(CoreError::validation(
                            "season_number and episode_id are not valid for movies",
                            Some("season_number"),
                        ));
                    }

                    let targets = version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(item.id))
                        .order_by_asc(version_targets::Column::Id)
                        .all(tx)
                        .await?;
                    if !targets.iter().any(|t| t.file_count > 0) {
                        return Err(CoreError::validation(
                            "Issues can only be reported on available media with downloaded files",
                            Some("media_item_id"),
                        ));
                    }

                    let mut resolved_target_id: Option<i64> =
                        if let Some(vt) = input.version_target_id {
                            let found = targets.iter().find(|t| t.id == vt.as_i64()).ok_or_else(
                                || {
                                    CoreError::validation(
                                        "version_target_id does not belong to this media item",
                                        Some("version_target_id"),
                                    )
                                },
                            )?;
                            if found.file_count <= 0 {
                                return Err(CoreError::validation(
                                    "Issues can only be reported on a version target with downloaded files",
                                    Some("version_target_id"),
                                ));
                            }
                            Some(found.id)
                        } else if targets.len() == 1 {
                            Some(targets[0].id)
                        } else {
                            None
                        };

                    let mut resolved_season = input.season_number;
                    let resolved_episode_id = if let Some(eid) = input.episode_id {
                        let ep = episodes::Entity::find_by_id(eid.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::validation(
                                    "episode_id not found",
                                    Some("episode_id"),
                                )
                            })?;
                        if ep.media_item_id != item.id {
                            return Err(CoreError::validation(
                                "episode_id does not belong to this media item",
                                Some("episode_id"),
                            ));
                        }
                        if let Some(sn) = input.season_number
                            && sn != ep.season_number
                        {
                            return Err(CoreError::validation(
                                "season_number does not match episode_id",
                                Some("season_number"),
                            ));
                        }
                        resolved_season = Some(ep.season_number);
                        Some(ep.id)
                    } else {
                        if let Some(sn) = input.season_number {
                            let season_exists = seasons::Entity::find()
                                .filter(seasons::Column::MediaItemId.eq(item.id))
                                .filter(seasons::Column::SeasonNumber.eq(sn))
                                .one(tx)
                                .await?
                                .is_some();
                            if !season_exists {
                                return Err(CoreError::validation(
                                    "season_number does not exist for this media item",
                                    Some("season_number"),
                                ));
                            }
                        }
                        None
                    };

                    let candidate_target_ids: Vec<i64> = match resolved_target_id {
                        Some(tid) => vec![tid],
                        None => targets
                            .iter()
                            .filter(|t| t.file_count > 0)
                            .map(|t| t.id)
                            .collect(),
                    };

                    let resolved_file_id: Option<i64> = if let Some(fid) = input.media_file_id {
                        let mf = media_files::Entity::find_by_id(fid.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::validation(
                                    "media_file_id not found",
                                    Some("media_file_id"),
                                )
                            })?;
                        if !targets.iter().any(|t| t.id == mf.version_target_id) {
                            return Err(CoreError::validation(
                                "media_file_id does not belong to this media item",
                                Some("media_file_id"),
                            ));
                        }
                        if let Some(tid) = resolved_target_id {
                            if mf.version_target_id != tid {
                                return Err(CoreError::validation(
                                    "media_file_id does not belong to the specified version_target_id",
                                    Some("media_file_id"),
                                ));
                            }
                        } else {
                            resolved_target_id = Some(mf.version_target_id);
                        }
                        if let Some(ep_id) = resolved_episode_id {
                            let links_ep = media_file_episodes::Entity::find()
                                .filter(media_file_episodes::Column::MediaFileId.eq(mf.id))
                                .filter(media_file_episodes::Column::EpisodeId.eq(ep_id))
                                .one(tx)
                                .await?
                                .is_some();
                            if !links_ep {
                                return Err(CoreError::validation(
                                    "media_file_id does not contain the specified episode_id",
                                    Some("media_file_id"),
                                ));
                            }
                        }
                        Some(mf.id)
                    } else if let Some(ep_id) = resolved_episode_id {
                        let target_file_ids: Vec<i64> = media_files::Entity::find()
                            .filter(
                                media_files::Column::VersionTargetId
                                    .is_in(candidate_target_ids.clone()),
                            )
                            .order_by_asc(media_files::Column::Id)
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|f| f.id)
                            .collect();
                        if target_file_ids.is_empty() {
                            return Err(CoreError::validation(
                                "Issues can only be reported on episodes with downloaded files",
                                Some("episode_id"),
                            ));
                        }
                        let matched_join = media_file_episodes::Entity::find()
                            .filter(media_file_episodes::Column::EpisodeId.eq(ep_id))
                            .filter(
                                media_file_episodes::Column::MediaFileId.is_in(target_file_ids),
                            )
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::validation(
                                    "Issues can only be reported on episodes with downloaded files",
                                    Some("episode_id"),
                                )
                            })?;
                        Some(matched_join.media_file_id)
                    } else if let Some(tid) = resolved_target_id {
                        media_files::Entity::find()
                            .filter(media_files::Column::VersionTargetId.eq(tid))
                            .order_by_asc(media_files::Column::Id)
                            .one(tx)
                            .await?
                            .map(|f| f.id)
                    } else {
                        None
                    };

                    // Duplicate coalescing: attach reporter as watcher if active ticket matches.
                    let mut dup_query = media_issues::Entity::find()
                        .filter(media_issues::Column::MediaItemId.eq(item.id))
                        .filter(media_issues::Column::Category.eq(&category_str))
                        .filter(media_issues::Column::Status.is_in(["open", "remediating"]));
                    dup_query = match (resolved_episode_id, resolved_season) {
                        (Some(eid), _) => dup_query.filter(media_issues::Column::EpisodeId.eq(eid)),
                        (None, Some(sn)) => dup_query
                            .filter(media_issues::Column::EpisodeId.is_null())
                            .filter(media_issues::Column::SeasonNumber.eq(sn)),
                        (None, None) => dup_query
                            .filter(media_issues::Column::EpisodeId.is_null())
                            .filter(media_issues::Column::SeasonNumber.is_null()),
                    };
                    if let Some(existing) = dup_query.one(tx).await? {
                        let _ = media_issue_watchers::Entity::insert(
                            media_issue_watchers::ActiveModel {
                                issue_id: Set(existing.id),
                                user_id: Set(actor_uid_str),
                                created_at: Set(now),
                            },
                        )
                        .on_conflict(
                            OnConflict::columns([
                                media_issue_watchers::Column::IssueId,
                                media_issue_watchers::Column::UserId,
                            ])
                            .do_nothing()
                            .to_owned(),
                        )
                        .exec_without_returning(tx)
                        .await;
                        return Ok::<_, CoreError>((existing, true));
                    }

                    if !is_staff {
                        let active_count = media_issues::Entity::find()
                            .filter(media_issues::Column::ReportedByUserId.eq(&actor_uid_str))
                            .filter(media_issues::Column::Status.is_in(["open", "remediating"]))
                            .count(tx)
                            .await?;
                        if active_count >= MAX_OPEN_ISSUES_PER_NON_STAFF_USER {
                            return Err(CoreError::TooManyRequests(format!(
                                "You already have {MAX_OPEN_ISSUES_PER_NON_STAFF_USER} open issues; wait for staff triage before opening more"
                            )));
                        }
                    }

                    let created = media_issues::ActiveModel {
                        media_item_id: Set(item.id),
                        version_target_id: Set(resolved_target_id),
                        season_number: Set(resolved_season),
                        episode_id: Set(resolved_episode_id),
                        media_file_id: Set(resolved_file_id),
                        reported_by_user_id: Set(Some(actor_uid_str.clone())),
                        category: Set(category_str.clone()),
                        status: Set("open".to_string()),
                        remediation_kind: Set(None),
                        description: Set(description.clone()),
                        resolution_note: Set(None),
                        resolved_by_user_id: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        resolved_at: Set(None),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    media_issue_watchers::ActiveModel {
                        issue_id: Set(created.id),
                        user_id: Set(actor_uid_str),
                        created_at: Set(now),
                    }
                    .insert(tx)
                    .await?;

                    let summary_msg = if description.is_empty() {
                        format!(
                            "{actor_username} reported a {category_str} issue on '{}'",
                            item.title
                        )
                    } else {
                        format!(
                            "{actor_username} reported a {category_str} issue on '{}': {description}",
                            item.title
                        )
                    };
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: Some(format!("issue_created:{}", created.id)),
                            payload: json!({
                                "event": "issue_created",
                                "title": format!("Issue Reported: {}", item.title),
                                "message": summary_msg,
                                "issue_id": created.id,
                                "media_item_id": MediaItemId::new(item.id),
                                "category": category_str,
                            }),
                        },
                    )
                    .await?;
                    let _ = crate::mobile_push::enqueue_mobile_notification_for_permission_tx(
                        tx,
                        "requests.manage",
                        &crate::mobile_push::MobileNotificationInput {
                            category: "issue_created".to_string(),
                            title: format!("Issue Reported: {}", item.title),
                            body: summary_msg,
                            deep_link: Some(format!("marquee://issue/{}", created.id)),
                            metadata: crate::mobile_push::MobileNotificationMetadata {
                                issue_id: Some(created.id.to_string()),
                                media_item_id: Some(item.id.to_string()),
                                actions: vec![
                                    "replace_release".to_string(),
                                    "open_issue".to_string(),
                                ],
                                ..Default::default()
                            },
                        },
                    )
                    .await?;

                    Ok::<_, CoreError>((created, false))
                })
            })
            .await?;

        self.events.publish(DomainEvent::IssueUpdated {
            issue_id: issue_row.id,
            media_item_id: MediaItemId::new(issue_row.media_item_id),
        });

        let conn = self.db.read().conn();
        let views = hydrate_issue_views_conn(conn, actor, vec![issue_row]).await?;
        let issue = views
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Created issue vanished")))?;
        Ok(MediaIssueCreateResult { issue, coalesced })
    }

    /// Subscribes or unsubscribes `actor` as a watcher on an existing media issue.
    /// Rejects watching closed tickets and blocks non-staff IDOR probes via `watching: false`.
    pub async fn set_issue_watch(
        &self,
        actor: &AuthPrincipal,
        issue_id: i64,
        watching: bool,
    ) -> Result<MediaIssueView, CoreError> {
        let is_staff = actor.has_permission("requests.manage");
        let uid_str = actor.user_id.to_string();
        let now = Utc::now().fixed_offset();
        let issue = self
            .db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                Box::pin(async move {
                    let row = media_issues::Entity::find_by_id(issue_id)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Issue {issue_id} not found")))?;
                    let is_active = matches!(row.status.as_str(), "open" | "remediating");
                    if watching {
                        if !is_active {
                            return Err(CoreError::Conflict(
                                "Cannot watch a resolved or dismissed issue".into(),
                            ));
                        }
                        let _ = media_issue_watchers::Entity::insert(
                            media_issue_watchers::ActiveModel {
                                issue_id: Set(issue_id),
                                user_id: Set(uid_str),
                                created_at: Set(now),
                            },
                        )
                        .on_conflict(
                            OnConflict::columns([
                                media_issue_watchers::Column::IssueId,
                                media_issue_watchers::Column::UserId,
                            ])
                            .do_nothing()
                            .to_owned(),
                        )
                        .exec_without_returning(tx)
                        .await;
                    } else {
                        let res = media_issue_watchers::Entity::delete_many()
                            .filter(media_issue_watchers::Column::IssueId.eq(issue_id))
                            .filter(media_issue_watchers::Column::UserId.eq(&uid_str))
                            .exec(tx)
                            .await?;
                        let is_reporter = row.reported_by_user_id.as_deref() == Some(&uid_str);
                        if !is_staff && !is_reporter && res.rows_affected == 0 {
                            return Err(CoreError::NotFound(format!(
                                "Issue {issue_id} not found"
                            )));
                        }
                    }
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        let conn = self.db.read().conn();
        let views = hydrate_issue_views_conn(conn, actor, vec![issue]).await?;
        views
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::NotFound(format!("Issue {issue_id} not found")))
    }

    /// Appends a comment to an issue. Non-staff callers may only comment on active issues they
    /// reported or watch, and `is_staff_only` is forced to `false`.
    pub async fn add_issue_comment(
        &self,
        actor: &AuthPrincipal,
        issue_id: i64,
        raw_body: &str,
        requested_staff_only: bool,
    ) -> Result<MediaIssueCommentView, CoreError> {
        let body = raw_body.trim().to_string();
        if body.is_empty() || body.chars().count() > MAX_ISSUE_COMMENT_CHARS {
            return Err(CoreError::validation(
                format!("comment body must be between 1 and {MAX_ISSUE_COMMENT_CHARS} characters"),
                Some("body"),
            ));
        }
        let is_staff = actor.has_permission("requests.manage");
        let is_staff_only = is_staff && requested_staff_only;
        let uid_str = actor.user_id.to_string();
        let now = Utc::now().fixed_offset();

        let (comment, media_item_id) = self
            .db
            .write_tx_retry(|tx| {
                let body = body.clone();
                let uid_str = uid_str.clone();
                Box::pin(async move {
                    let row = media_issues::Entity::find_by_id(issue_id)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Issue {issue_id} not found")))?;
                    if !is_staff {
                        if !matches!(row.status.as_str(), "open" | "remediating") {
                            return Err(CoreError::Conflict(
                                "Cannot comment on a resolved or dismissed issue".into(),
                            ));
                        }
                        let is_reporter = row.reported_by_user_id.as_deref() == Some(&uid_str);
                        let is_watcher = media_issue_watchers::Entity::find()
                            .filter(media_issue_watchers::Column::IssueId.eq(issue_id))
                            .filter(media_issue_watchers::Column::UserId.eq(&uid_str))
                            .one(tx)
                            .await?
                            .is_some();
                        if !is_reporter && !is_watcher {
                            return Err(CoreError::Forbidden(
                                "You can only comment on issues you reported or watch".into(),
                            ));
                        }
                    }
                    let saved = media_issue_comments::ActiveModel {
                        issue_id: Set(issue_id),
                        author_user_id: Set(Some(uid_str)),
                        is_staff_only: Set(is_staff_only),
                        is_staff_author: Set(is_staff),
                        body: Set(body),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>((saved, row.media_item_id))
                })
            })
            .await?;

        self.events.publish(DomainEvent::IssueUpdated {
            issue_id,
            media_item_id: MediaItemId::new(media_item_id),
        });

        Ok(MediaIssueCommentView {
            id: comment.id,
            author_user_id: Some(actor.user_id),
            author_username: Some(actor.username.clone()),
            is_system: false,
            is_staff_only: comment.is_staff_only,
            body: comment.body,
            created_at: comment.created_at.to_utc(),
        })
    }
}

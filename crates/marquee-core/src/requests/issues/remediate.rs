//! Staff 1-click issue remediation (`replace_issue_release`, `resolve_issue`) and
//! `RequestFileLifecycleHook` auto-resolution on replacement file import.
//!
//! Invariants: reloads live actor permissions (`requests.manage` + `library.delete` + `queue.manage`)
//! inside `write_tx_retry` before replacing a release; never holds a DB write transaction open
//! across disk recycling or job enqueueing; keeps targets monitored when recycling immediately.

use std::collections::HashSet;

use async_trait::async_trait;
use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{
    activity_history, download_blocklist, download_blocklist_episodes, episodes,
    media_file_episodes, media_files, media_issue_comments, media_issue_watchers, media_issues,
    media_items, version_target_episodes, version_targets,
};
use marquee_domain::{MediaFileId, MediaIssueCategory, MediaItemId, QueueClass, VersionTargetId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::json;

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::hooks::{FileLifecycleHook, SubtitleIssueHook, SubtitleIssueTarget};
use crate::iam::IamService;
use crate::jobs::{EnqueueJobRequest, target_search_scoped_dedup_key};
use crate::outbox::{
    OUTBOX_TOPIC_EMAIL_SEND, OUTBOX_TOPIC_NOTIFICATION_DISPATCH, OutboxDispatcher, OutboxEventInput,
};
use crate::requests::RequestService;

use super::queries::hydrate_issue_views_conn;
use super::{
    MAX_ISSUE_DESCRIPTION_CHARS, MediaIssueReplaceResult, MediaIssueStatus, MediaIssueView,
    ReplaceIssueReleaseInput, ResolveMediaIssueInput,
};

async fn enqueue_issue_resolved_outbox_tx(
    tx: &DatabaseTransaction,
    issue_id: i64,
    media_item_id: i64,
    media_title: &str,
    resolution_note: Option<&str>,
) -> Result<(), CoreError> {
    let msg = match resolution_note.map(str::trim).filter(|s| !s.is_empty()) {
        Some(note) => format!("Issue #{issue_id} on '{media_title}' resolved: {note}"),
        None => format!("Issue #{issue_id} on '{media_title}' has been resolved."),
    };
    OutboxDispatcher::enqueue_in_tx(
        tx,
        OutboxEventInput {
            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
            dedup_key: Some(format!("issue_resolved:{issue_id}")),
            payload: json!({
                "event": "issue_resolved",
                "title": format!("Issue Resolved: {media_title}"),
                "message": msg,
                "issue_id": issue_id,
                "media_item_id": MediaItemId::new(media_item_id),
            }),
        },
    )
    .await?;

    // Notify individual watchers via email when SMTP / user email notifications are enabled.
    let watcher_ids: Vec<String> = media_issue_watchers::Entity::find()
        .filter(media_issue_watchers::Column::IssueId.eq(issue_id))
        .all(tx)
        .await?
        .into_iter()
        .map(|w| w.user_id)
        .collect();
    let mut watcher_uids: Vec<marquee_domain::UserId> = Vec::with_capacity(watcher_ids.len());
    for uid in watcher_ids {
        if let Ok(parsed) = uid.parse::<marquee_domain::UserId>() {
            watcher_uids.push(parsed);
        }
        OutboxDispatcher::enqueue_in_tx(
            tx,
            OutboxEventInput {
                topic: OUTBOX_TOPIC_EMAIL_SEND.to_string(),
                dedup_key: Some(format!("issue_resolved_email:{issue_id}:{uid}")),
                payload: json!({
                    "event": "issue_resolved",
                    "user_id": uid,
                    "title": format!("Issue Resolved: {media_title}"),
                    "message": msg,
                }),
            },
        )
        .await?;
    }
    if !watcher_uids.is_empty() {
        let _ = crate::mobile_push::enqueue_mobile_notification_for_users_tx(
            tx,
            &watcher_uids,
            None,
            &crate::mobile_push::MobileNotificationInput {
                category: "issue_resolved".to_string(),
                title: format!("Issue Resolved: {media_title}"),
                body: msg,
                deep_link: Some(format!("marquee://media/{media_item_id}")),
                metadata: crate::mobile_push::MobileNotificationMetadata {
                    issue_id: Some(issue_id),
                    media_item_id: Some(media_item_id),
                    actions: vec!["open_media".to_string()],
                    ..Default::default()
                },
            },
        )
        .await?;
    }
    Ok(())
}

/// Core-to-Sidecar `FileLifecycleHook` that automatically resolves `remediating` media issues
/// when a replacement file imports onto the matching version target / episode.
pub struct RequestFileLifecycleHook;

#[async_trait]
impl FileLifecycleHook for RequestFileLifecycleHook {
    async fn on_file_imported_tx(
        &self,
        tx: &DatabaseTransaction,
        version_target_id: VersionTargetId,
        media_file_id: MediaFileId,
        _is_upgrade: bool,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let candidates = media_issues::Entity::find()
            .filter(media_issues::Column::VersionTargetId.eq(version_target_id.as_i64()))
            .filter(media_issues::Column::Status.eq(MediaIssueStatus::Remediating.as_str()))
            .filter(media_issues::Column::Category.ne(MediaIssueCategory::Subtitle.as_str()))
            .all(tx)
            .await?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let imported_ep_ids: HashSet<i64> = media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.eq(media_file_id.as_i64()))
            .all(tx)
            .await?
            .into_iter()
            .map(|j| j.episode_id)
            .collect();

        let now = Utc::now().fixed_offset();
        let mut events = Vec::new();
        for issue in candidates {
            if let Some(ep_id) = issue.episode_id {
                if !imported_ep_ids.contains(&ep_id) {
                    continue;
                }
            } else if let Some(season_num) = issue.season_number {
                // Whole-season issue: only auto-resolve when the imported file covers that season
                // AND all monitored episodes in that season for this target now have files.
                let season_ep_ids: HashSet<i64> = episodes::Entity::find()
                    .filter(episodes::Column::MediaItemId.eq(issue.media_item_id))
                    .filter(episodes::Column::SeasonNumber.eq(season_num))
                    .all(tx)
                    .await?
                    .into_iter()
                    .map(|e| e.id)
                    .collect();
                if !imported_ep_ids.iter().any(|id| season_ep_ids.contains(id)) {
                    continue;
                }
                let monitored_rows = version_target_episodes::Entity::find()
                    .filter(
                        version_target_episodes::Column::VersionTargetId
                            .eq(version_target_id.as_i64()),
                    )
                    .filter(
                        version_target_episodes::Column::EpisodeId.is_in(
                            season_ep_ids.iter().copied().collect::<Vec<_>>(),
                        ),
                    )
                    .all(tx)
                    .await?;
                let all_present = monitored_rows.is_empty()
                    || monitored_rows
                        .iter()
                        .filter(|vte| vte.monitored)
                        .all(|vte| vte.has_file || imported_ep_ids.contains(&vte.episode_id));
                if !all_present {
                    continue;
                }
            }
            let title = media_items::Entity::find_by_id(issue.media_item_id)
                .one(tx)
                .await?
                .map(|m| m.title)
                .unwrap_or_else(|| format!("Media #{}", issue.media_item_id));
            let note = "Automatically resolved: replacement file imported";
            let mut am: media_issues::ActiveModel = issue.clone().into();
            am.status = Set(MediaIssueStatus::Resolved.as_str().to_string());
            am.resolution_note = Set(Some(note.to_string()));
            am.resolved_at = Set(Some(now));
            am.updated_at = Set(now);
            am.update(tx).await?;

            media_issue_comments::ActiveModel {
                issue_id: Set(issue.id),
                author_user_id: Set(None),
                is_staff_only: Set(false),
                is_staff_author: Set(true),
                body: Set(note.to_string()),
                created_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;

            enqueue_issue_resolved_outbox_tx(tx, issue.id, issue.media_item_id, &title, Some(note))
                .await?;
            events.push(DomainEvent::IssueUpdated {
                issue_id: issue.id,
                media_item_id: MediaItemId::new(issue.media_item_id),
            });
        }
        Ok(events)
    }
}

impl RequestService {
    /// 1-Click Replace Release remediation: verifies live `requests.manage` + `library.delete` +
    /// `queue.manage` inside `write_tx_retry`, blocklists the last imported/grabbed release when
    /// found, moves the issue to `remediating`, optionally recycles the broken file post-commit
    /// (preserving monitoring), and enqueues a scoped `target_search` job.
    pub async fn replace_issue_release(
        &self,
        actor: &AuthPrincipal,
        issue_id: i64,
        input: ReplaceIssueReleaseInput,
    ) -> Result<MediaIssueReplaceResult, CoreError> {
        if input.recycle_immediately {
            let mm_cfg = crate::media_fs::load_media_management_config(&self.config_store).await?;
            if mm_cfg.read_only_mode {
                return Err(CoreError::Forbidden(
                    "Read-Only Safe Mode is enabled; recycling broken files is blocked".into(),
                ));
            }
        }

        let actor_id = actor.user_id;
        let now = Utc::now().fixed_offset();

        let (updated_issue, target_id, season_num, ep_num, file_id_opt, blocklisted_title) =
            self.db
                .write_tx_retry(|tx| {
                    let req_vt = input.version_target_id;
                    let actor = actor.clone();
                    Box::pin(async move {
                        let live = IamService::resolve_live_principal_tx(tx, &actor).await?;
                        if !live.has_permission("requests.manage")
                            || !live.has_permission("library.delete")
                            || !live.has_permission("queue.manage")
                        {
                            return Err(CoreError::Forbidden(
                                "1-click release replacement requires requests.manage, library.delete, and queue.manage".into(),
                            ));
                        }

                        // Resolve target_id first so we lock parent `version_targets` before child
                        // `media_issues` (matching `ImportService::commit_import_tx` lock order).
                        let issue_peek = media_issues::Entity::find_by_id(issue_id)
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Issue {issue_id} not found"))
                            })?;
                        let target_id = if let Some(vt) = req_vt {
                            vt.as_i64()
                        } else if let Some(vt) = issue_peek.version_target_id {
                            vt
                        } else if let Some(fid) = issue_peek.media_file_id {
                            media_files::Entity::find_by_id(fid)
                                .one(tx)
                                .await?
                                .map(|f| f.version_target_id)
                                .ok_or_else(|| {
                                    CoreError::validation(
                                        "Could not resolve version target for issue",
                                        Some("version_target_id"),
                                    )
                                })?
                        } else {
                            return Err(CoreError::validation(
                                "Select a version target before replacing release",
                                Some("version_target_id"),
                            ));
                        };

                        let target = version_targets::Entity::find_by_id(target_id)
                            .lock_exclusive_pg(tx)
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Version target {target_id} not found"))
                            })?;
                        let issue = media_issues::Entity::find_by_id(issue_id)
                            .lock_exclusive_pg(tx)
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Issue {issue_id} not found"))
                            })?;
                        if target.media_item_id != issue.media_item_id {
                            return Err(CoreError::validation(
                                "version_target_id does not belong to this issue's media item",
                                Some("version_target_id"),
                            ));
                        }
                        if !matches!(issue.status.as_str(), "open" | "remediating") {
                            return Err(CoreError::Conflict(
                                "Only open or remediating issues can trigger replacement".into(),
                            ));
                        }

                        // Resolve the file to recycle strictly inside `target_id` (never delete a sibling target's file).
                        let mut resolved_file_id: Option<i64> = None;
                        if let Some(fid) = issue.media_file_id
                            && let Some(mf) = media_files::Entity::find_by_id(fid).one(tx).await?
                            && mf.version_target_id == target_id
                        {
                            resolved_file_id = Some(mf.id);
                        }
                        if resolved_file_id.is_none() {
                            let target_files = media_files::Entity::find()
                                .filter(media_files::Column::VersionTargetId.eq(target_id))
                                .order_by_asc(media_files::Column::Id)
                                .all(tx)
                                .await?;
                            if let Some(ep_id) = issue.episode_id {
                                let tf_ids: Vec<i64> = target_files.iter().map(|f| f.id).collect();
                                if !tf_ids.is_empty() {
                                    resolved_file_id = media_file_episodes::Entity::find()
                                        .filter(media_file_episodes::Column::EpisodeId.eq(ep_id))
                                        .filter(
                                            media_file_episodes::Column::MediaFileId.is_in(tf_ids),
                                        )
                                        .one(tx)
                                        .await?
                                        .map(|j| j.media_file_id);
                                }
                            } else {
                                resolved_file_id = target_files.into_iter().next().map(|f| f.id);
                            }
                        }

                        // Best-effort blocklist from most recent grabbed/imported activity_history row.
                        let mut hist_q = activity_history::Entity::find()
                            .filter(activity_history::Column::VersionTargetId.eq(target_id))
                            .filter(
                                activity_history::Column::EventType.is_in(["imported", "grabbed"]),
                            )
                            .order_by_desc(activity_history::Column::CreatedAt);
                        if let Some(eid) = issue.episode_id {
                            hist_q = hist_q.filter(activity_history::Column::EpisodeId.eq(eid));
                        }
                        let hist_opt = hist_q.one(tx).await?;
                        let mut blocklisted_title = None;
                        if let Some(hist) = hist_opt {
                            let release_title = hist.source_title.trim().to_string();
                            if !release_title.is_empty() {
                                let already = download_blocklist::Entity::find()
                                    .filter(
                                        download_blocklist::Column::MediaItemId
                                            .eq(issue.media_item_id),
                                    )
                                    .filter(
                                        download_blocklist::Column::ReleaseTitle.eq(&release_title),
                                    )
                                    .one(tx)
                                    .await?;
                                if already.is_none() {
                                    let bl = download_blocklist::ActiveModel {
                                        media_item_id: Set(Some(issue.media_item_id)),
                                        indexer_name: Set(hist.indexer_name),
                                        protocol: Set(hist
                                            .protocol
                                            .unwrap_or_else(|| "torrent".to_string())),
                                        release_title: Set(release_title.clone()),
                                        download_id: Set(None),
                                        reason: Set(format!(
                                            "Blocklisted via Issue #{issue_id} 1-click replace"
                                        )),
                                        created_at: Set(now),
                                        ..Default::default()
                                    }
                                    .insert(tx)
                                    .await?;
                                    if let Some(eid) = issue.episode_id {
                                        let _ = download_blocklist_episodes::ActiveModel {
                                            blocklist_id: Set(bl.id),
                                            episode_id: Set(eid),
                                        }
                                        .insert(tx)
                                        .await;
                                    }
                                }
                                blocklisted_title = Some(release_title);
                            }
                        }

                        // Ensure target (and episode) stay monitored for replacement search.
                        if !target.monitored {
                            let mut tm: version_targets::ActiveModel = target.into();
                            tm.monitored = Set(true);
                            tm.updated_at = Set(now);
                            tm.update(tx).await?;
                        }
                        let mut season_num = issue.season_number;
                        let mut ep_num = None;
                        if let Some(eid) = issue.episode_id {
                            if let Some(ep) = episodes::Entity::find_by_id(eid).one(tx).await? {
                                season_num = Some(ep.season_number);
                                ep_num = Some(ep.episode_number);
                            }
                            let _ = version_target_episodes::Entity::update_many()
                                .col_expr(
                                    version_target_episodes::Column::Monitored,
                                    sea_orm::sea_query::Expr::value(true),
                                )
                                .filter(
                                    version_target_episodes::Column::VersionTargetId.eq(target_id),
                                )
                                .filter(version_target_episodes::Column::EpisodeId.eq(eid))
                                .exec(tx)
                                .await?;
                        }

                        let mut am: media_issues::ActiveModel = issue.into();
                        am.version_target_id = Set(Some(target_id));
                        am.status = Set(MediaIssueStatus::Remediating.as_str().to_string());
                        am.remediation_kind = Set(Some("replace_release".to_string()));
                        am.updated_at = Set(now);
                        let saved = am.update(tx).await?;

                        let public_note = if input.recycle_immediately {
                            "Started release replacement: recycling broken file and queued replacement search."
                        } else {
                            "Started zero-gap release replacement and queued replacement search."
                        };
                        media_issue_comments::ActiveModel {
                            issue_id: Set(issue_id),
                            author_user_id: Set(None),
                            is_staff_only: Set(false),
                            is_staff_author: Set(true),
                            body: Set(public_note.to_string()),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        // Never expose raw release titles to non-staff household users.
                        if let Some(ref t) = blocklisted_title {
                            media_issue_comments::ActiveModel {
                                issue_id: Set(issue_id),
                                author_user_id: Set(None),
                                is_staff_only: Set(true),
                                is_staff_author: Set(true),
                                body: Set(format!("Blocklisted release: '{t}'")),
                                created_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                        }

                        Ok::<_, CoreError>((
                            saved,
                            target_id,
                            season_num,
                            ep_num,
                            resolved_file_id,
                            blocklisted_title,
                        ))
                    })
                })
                .await?;

        // Post-commit disk recycle (when explicitly requested); treat 404 as already removed.
        let mut recycled_file = false;
        if input.recycle_immediately
            && let Some(fid) = file_id_opt
        {
            match self.targets.remove_media_file(MediaFileId::new(fid)).await {
                Ok(_) => recycled_file = true,
                Err(CoreError::NotFound(_)) => recycled_file = false,
                Err(err) => return Err(err),
            }
        }

        let mut payload = json!({
            "version_target_id": target_id,
            "media_item_id": updated_issue.media_item_id,
            "force_replace": true,
        });
        if let Some(s) = season_num {
            payload["season"] = json!(s);
        }
        if let Some(e) = ep_num {
            payload["episode"] = json!(e);
        }
        let search_job_id = self
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: "target_search".to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_scoped_dedup_key(target_id, season_num, ep_num)),
                priority: 10,
                payload,
                max_attempts: 1,
                created_by_user_id: Some(actor_id),
            })
            .await
            .ok()
            .map(|r| r.job_id);

        self.events.publish(DomainEvent::IssueUpdated {
            issue_id: updated_issue.id,
            media_item_id: MediaItemId::new(updated_issue.media_item_id),
        });

        let conn = self.db.read().conn();
        let views = hydrate_issue_views_conn(conn, actor, vec![updated_issue]).await?;
        let issue = views
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Updated issue vanished")))?;
        Ok(MediaIssueReplaceResult {
            issue,
            blocklisted_title,
            recycled_file,
            search_job_id,
        })
    }

    /// Manually resolves or dismisses an issue with an optional public note and notifies watchers.
    pub async fn resolve_issue(
        &self,
        actor: &AuthPrincipal,
        issue_id: i64,
        input: ResolveMediaIssueInput,
    ) -> Result<MediaIssueView, CoreError> {
        if !matches!(
            input.status,
            MediaIssueStatus::Resolved | MediaIssueStatus::Dismissed
        ) {
            return Err(CoreError::validation(
                "status must be 'resolved' or 'dismissed'",
                Some("status"),
            ));
        }
        let note_clean = input
            .resolution_note
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if note_clean
            .as_deref()
            .is_some_and(|n| n.chars().count() > MAX_ISSUE_DESCRIPTION_CHARS)
        {
            return Err(CoreError::validation(
                format!("resolution_note must be {MAX_ISSUE_DESCRIPTION_CHARS} characters or fewer"),
                Some("resolution_note"),
            ));
        }
        let actor_uid_str = actor.user_id.to_string();
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx_retry(|tx| {
                let note_clean = note_clean.clone();
                let actor_uid_str = actor_uid_str.clone();
                let actor = actor.clone();
                Box::pin(async move {
                    let live = IamService::resolve_live_principal_tx(tx, &actor).await?;
                    if !live.has_permission("requests.manage") {
                        return Err(CoreError::Forbidden(
                            "Resolving issues requires requests.manage".into(),
                        ));
                    }
                    let issue = media_issues::Entity::find_by_id(issue_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Issue {issue_id} not found"))
                        })?;
                    let title = media_items::Entity::find_by_id(issue.media_item_id)
                        .one(tx)
                        .await?
                        .map(|m| m.title)
                        .unwrap_or_else(|| format!("Media #{}", issue.media_item_id));

                    let mut am: media_issues::ActiveModel = issue.into();
                    am.status = Set(input.status.as_str().to_string());
                    am.resolution_note = Set(note_clean.clone());
                    am.resolved_by_user_id = Set(Some(actor_uid_str));
                    am.resolved_at = Set(Some(now));
                    am.updated_at = Set(now);
                    let updated = am.update(tx).await?;

                    let comment_body = match (input.status, note_clean.as_deref()) {
                        (MediaIssueStatus::Resolved, Some(n)) => format!("Marked resolved: {n}"),
                        (MediaIssueStatus::Resolved, None) => "Marked resolved.".to_string(),
                        (_, Some(n)) => format!("Dismissed: {n}"),
                        (_, None) => "Dismissed.".to_string(),
                    };
                    media_issue_comments::ActiveModel {
                        issue_id: Set(issue_id),
                        author_user_id: Set(None),
                        is_staff_only: Set(false),
                        is_staff_author: Set(true),
                        body: Set(comment_body),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    if input.status == MediaIssueStatus::Resolved {
                        enqueue_issue_resolved_outbox_tx(
                            tx,
                            issue_id,
                            updated.media_item_id,
                            &title,
                            note_clean.as_deref(),
                        )
                        .await?;
                    }
                    Ok::<_, CoreError>(updated)
                })
            })
            .await?;

        self.events.publish(DomainEvent::IssueUpdated {
            issue_id: saved.id,
            media_item_id: MediaItemId::new(saved.media_item_id),
        });

        let conn = self.db.read().conn();
        let views = hydrate_issue_views_conn(conn, actor, vec![saved]).await?;
        views
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Resolved issue vanished")))
    }
}

#[async_trait]
impl SubtitleIssueHook for RequestService {
    async fn load_subtitle_issue_target(
        &self,
        issue_id: i64,
    ) -> Result<SubtitleIssueTarget, CoreError> {
        let conn = self.db.read().conn();
        let issue = media_issues::Entity::find_by_id(issue_id)
            .one(conn)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Issue {issue_id} not found")))?;
        if issue.category != "subtitle" {
            return Err(CoreError::validation(
                "Only subtitle-category issues support Fix Subtitles remediation",
                Some("issue_id"),
            ));
        }
        if !matches!(issue.status.as_str(), "open" | "remediating") {
            return Err(CoreError::Conflict(
                "Only open or remediating issues can be remediated".to_string(),
            ));
        }

        let target_id = if let Some(vt) = issue.version_target_id {
            vt
        } else if let Some(fid) = issue.media_file_id {
            media_files::Entity::find_by_id(fid)
                .one(conn)
                .await?
                .map(|f| f.version_target_id)
                .ok_or_else(|| {
                    CoreError::validation(
                        "Issue references a media file that no longer exists",
                        Some("media_file_id"),
                    )
                })?
        } else {
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(issue.media_item_id))
                .order_by_asc(version_targets::Column::Id)
                .all(conn)
                .await?;
            if targets.len() == 1 {
                targets[0].id
            } else {
                return Err(CoreError::validation(
                    "Issue has no version target or media file attached",
                    Some("version_target_id"),
                ));
            }
        };

        let media_file_id = if let Some(fid) = issue.media_file_id {
            if let Some(mf) = media_files::Entity::find_by_id(fid).one(conn).await? {
                if mf.version_target_id != target_id {
                    return Err(CoreError::validation(
                        "Issue media file does not belong to the resolved version target",
                        Some("media_file_id"),
                    ));
                }
                mf.id
            } else {
                return Err(CoreError::validation(
                    "No media file found on disk for this subtitle issue",
                    Some("media_file_id"),
                ));
            }
        } else {
            let target_files = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.eq(target_id))
                .order_by_asc(media_files::Column::Id)
                .all(conn)
                .await?;
            if let Some(ep_id) = issue.episode_id {
                let tf_ids: Vec<i64> = target_files.iter().map(|f| f.id).collect();
                if tf_ids.is_empty() {
                    return Err(CoreError::validation(
                        "No media file found on disk for this subtitle issue",
                        Some("media_file_id"),
                    ));
                }
                media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::EpisodeId.eq(ep_id))
                    .filter(media_file_episodes::Column::MediaFileId.is_in(tf_ids))
                    .one(conn)
                    .await?
                    .map(|j| j.media_file_id)
                    .ok_or_else(|| {
                        CoreError::validation(
                            "No media file found for the reported episode",
                            Some("media_file_id"),
                        )
                    })?
            } else if let Some(season_num) = issue.season_number {
                let tf_ids: Vec<i64> = target_files.iter().map(|f| f.id).collect();
                if tf_ids.is_empty() {
                    return Err(CoreError::validation(
                        "No media file found on disk for this subtitle issue",
                        Some("media_file_id"),
                    ));
                }
                let season_ep_ids: Vec<i64> = episodes::Entity::find()
                    .filter(episodes::Column::MediaItemId.eq(issue.media_item_id))
                    .filter(episodes::Column::SeasonNumber.eq(season_num))
                    .all(conn)
                    .await?
                    .into_iter()
                    .map(|e| e.id)
                    .collect();
                if season_ep_ids.is_empty() {
                    return Err(CoreError::validation(
                        "No media file found for the reported season",
                        Some("media_file_id"),
                    ));
                }
                media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::EpisodeId.is_in(season_ep_ids))
                    .filter(media_file_episodes::Column::MediaFileId.is_in(tf_ids))
                    .order_by_asc(media_file_episodes::Column::MediaFileId)
                    .one(conn)
                    .await?
                    .map(|j| j.media_file_id)
                    .ok_or_else(|| {
                        CoreError::validation(
                            "No media file found for the reported season",
                            Some("media_file_id"),
                        )
                    })?
            } else {
                target_files.into_iter().next().map(|f| f.id).ok_or_else(|| {
                    CoreError::validation(
                        "No media file found on disk for this subtitle issue",
                        Some("media_file_id"),
                    )
                })?
            }
        };

        Ok(SubtitleIssueTarget {
            issue_id: issue.id,
            media_item_id: MediaItemId::new(issue.media_item_id),
            version_target_id: VersionTargetId::new(target_id),
            episode_id: issue.episode_id,
            media_file_id: MediaFileId::new(media_file_id),
        })
    }

    async fn mark_subtitle_issue_remediating_tx(
        &self,
        tx: &DatabaseTransaction,
        target: &SubtitleIssueTarget,
        note: &str,
    ) -> Result<Option<DomainEvent>, CoreError> {
        let issue_id = target.issue_id;
        // Canonical parent -> child PG lock order matching `replace_issue_release`.
        let _ = version_targets::Entity::find_by_id(target.version_target_id.as_i64())
            .lock_exclusive_pg(tx)
            .one(tx)
            .await?;
        let issue = media_issues::Entity::find_by_id(issue_id)
            .lock_exclusive_pg(tx)
            .one(tx)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Issue {issue_id} not found")))?;
        if issue.category != "subtitle" {
            return Err(CoreError::validation(
                "Only subtitle-category issues support Fix Subtitles remediation",
                Some("issue_id"),
            ));
        }
        if !matches!(issue.status.as_str(), "open" | "remediating") {
            return Err(CoreError::Conflict(
                "Only open or remediating issues can be remediated".to_string(),
            ));
        }

        let now = Utc::now().fixed_offset();
        let media_item_id = issue.media_item_id;
        let fill_target = issue.version_target_id.is_none();
        let fill_file = issue.media_file_id.is_none();
        let mut am: media_issues::ActiveModel = issue.into();
        if fill_target {
            am.version_target_id = Set(Some(target.version_target_id.as_i64()));
        }
        if fill_file {
            am.media_file_id = Set(Some(target.media_file_id.as_i64()));
        }
        am.status = Set(MediaIssueStatus::Remediating.as_str().to_string());
        am.remediation_kind = Set(Some("fix_subtitles".to_string()));
        am.updated_at = Set(now);
        am.update(tx).await?;

        media_issue_comments::ActiveModel {
            issue_id: Set(issue_id),
            author_user_id: Set(None),
            is_staff_only: Set(false),
            is_staff_author: Set(true),
            body: Set(note.to_string()),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;

        Ok(Some(DomainEvent::IssueUpdated {
            issue_id,
            media_item_id: MediaItemId::new(media_item_id),
        }))
    }

    async fn auto_resolve_subtitle_issues_tx(
        &self,
        tx: &DatabaseTransaction,
        media_file_id: MediaFileId,
        version_target_id: VersionTargetId,
        resolution_note: &str,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let fid = media_file_id.as_i64();
        let vtid = version_target_id.as_i64();
        let target_row = version_targets::Entity::find_by_id(vtid).one(tx).await?;
        let mid_opt = target_row.as_ref().map(|t| t.media_item_id);
        let is_single_target = if let Some(mid) = mid_opt {
            version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(mid))
                .all(tx)
                .await?
                .len()
                == 1
        } else {
            false
        };

        let mut scope_cond = sea_orm::Condition::any()
            .add(media_issues::Column::MediaFileId.eq(fid))
            .add(media_issues::Column::VersionTargetId.eq(vtid));
        if is_single_target && let Some(mid) = mid_opt {
            scope_cond = scope_cond.add(
                sea_orm::Condition::all()
                    .add(media_issues::Column::MediaItemId.eq(mid))
                    .add(media_issues::Column::VersionTargetId.is_null())
                    .add(media_issues::Column::MediaFileId.is_null()),
            );
        }

        let candidates = media_issues::Entity::find()
            .filter(media_issues::Column::Category.eq("subtitle"))
            .filter(media_issues::Column::Status.is_in(["open", "remediating"]))
            .filter(scope_cond)
            .order_by_asc(media_issues::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let file_ep_ids: HashSet<i64> = media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.eq(fid))
            .all(tx)
            .await?
            .into_iter()
            .map(|j| j.episode_id)
            .collect();
        let file_season_numbers: HashSet<i32> = if file_ep_ids.is_empty() {
            HashSet::new()
        } else {
            episodes::Entity::find()
                .filter(episodes::Column::Id.is_in(file_ep_ids.iter().copied().collect::<Vec<_>>()))
                .all(tx)
                .await?
                .into_iter()
                .map(|e| e.season_number)
                .collect()
        };

        let now = Utc::now().fixed_offset();
        let mut events = Vec::new();
        for issue in candidates {
            let scope_matches = if let Some(ep_id) = issue.episode_id {
                file_ep_ids.contains(&ep_id)
            } else if let Some(sn) = issue.season_number {
                file_season_numbers.contains(&sn)
            } else {
                true
            };
            let matches_file = issue.media_file_id == Some(fid);
            let matches_target = issue.version_target_id == Some(vtid) && scope_matches;
            let matches_single_unscoped = is_single_target
                && issue.version_target_id.is_none()
                && issue.media_file_id.is_none()
                && scope_matches;
            if !matches_file && !matches_target && !matches_single_unscoped {
                continue;
            }
            let title = media_items::Entity::find_by_id(issue.media_item_id)
                .one(tx)
                .await?
                .map(|m| m.title)
                .unwrap_or_else(|| format!("Media #{}", issue.media_item_id));
            let mut am: media_issues::ActiveModel = issue.clone().into();
            am.status = Set(MediaIssueStatus::Resolved.as_str().to_string());
            am.resolution_note = Set(Some(resolution_note.to_string()));
            am.resolved_at = Set(Some(now));
            am.updated_at = Set(now);
            am.update(tx).await?;

            media_issue_comments::ActiveModel {
                issue_id: Set(issue.id),
                author_user_id: Set(None),
                is_staff_only: Set(false),
                is_staff_author: Set(true),
                body: Set(resolution_note.to_string()),
                created_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;

            enqueue_issue_resolved_outbox_tx(
                tx,
                issue.id,
                issue.media_item_id,
                &title,
                Some(resolution_note),
            )
            .await?;
            events.push(DomainEvent::IssueUpdated {
                issue_id: issue.id,
                media_item_id: MediaItemId::new(issue.media_item_id),
            });
        }
        Ok(events)
    }
}

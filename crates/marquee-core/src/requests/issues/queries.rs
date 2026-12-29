//! Strictly read-only (`ReadDb`) query and hydration helpers for `media_issues`.
//!
//! Owns `list_issues`, `list_active_issues_for_media`, `get_issue_summary`, and privacy-safe
//! view hydration via `IamService::batch_usernames_conn`.
//! Invariants: non-`requests.manage` callers never see `is_staff_only` comments or other users'
//! reporter/commenter identities.

use std::collections::{HashMap, HashSet};

use marquee_db::entities::{
    episodes, media_issue_comments, media_issue_watchers, media_issues, media_items,
    version_targets,
};
use marquee_domain::{EpisodeId, MediaFileId, MediaItemId, VersionTargetId};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
};

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::iam::IamService;
use crate::requests::RequestService;

use super::{
    MediaIssueCategory, MediaIssueCommentView, MediaIssueListFilter, MediaIssueStatus,
    MediaIssueSummaryView, MediaIssueView,
};

const DEFAULT_LIST_LIMIT: u64 = 100;
const MAX_LIST_LIMIT: u64 = 250;

pub(super) async fn hydrate_issue_views_conn<C: ConnectionTrait>(
    conn: &C,
    actor: &AuthPrincipal,
    rows: Vec<media_issues::Model>,
) -> Result<Vec<MediaIssueView>, CoreError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let is_staff = actor.has_permission("requests.manage");
    let actor_uid = actor.user_id.to_string();

    let issue_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let media_ids: Vec<i64> = rows
        .iter()
        .map(|r| r.media_item_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let target_ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| r.version_target_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let ep_ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| r.episode_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let items_by_id: HashMap<i64, media_items::Model> = media_items::Entity::find()
        .filter(media_items::Column::Id.is_in(media_ids))
        .all(conn)
        .await?
        .into_iter()
        .map(|m| (m.id, m))
        .collect();
    let targets_by_id: HashMap<i64, version_targets::Model> = if target_ids.is_empty() {
        HashMap::new()
    } else {
        version_targets::Entity::find()
            .filter(version_targets::Column::Id.is_in(target_ids))
            .all(conn)
            .await?
            .into_iter()
            .map(|t| (t.id, t))
            .collect()
    };
    let eps_by_id: HashMap<i64, episodes::Model> = if ep_ids.is_empty() {
        HashMap::new()
    } else {
        episodes::Entity::find()
            .filter(episodes::Column::Id.is_in(ep_ids))
            .all(conn)
            .await?
            .into_iter()
            .map(|e| (e.id, e))
            .collect()
    };

    let watcher_rows = media_issue_watchers::Entity::find()
        .filter(media_issue_watchers::Column::IssueId.is_in(issue_ids.clone()))
        .all(conn)
        .await?;
    let mut watcher_counts: HashMap<i64, u64> = HashMap::new();
    let mut actor_watching: HashSet<i64> = HashSet::new();
    for w in watcher_rows {
        *watcher_counts.entry(w.issue_id).or_insert(0) += 1;
        if w.user_id == actor_uid {
            actor_watching.insert(w.issue_id);
        }
    }

    let mut comment_query = media_issue_comments::Entity::find()
        .filter(media_issue_comments::Column::IssueId.is_in(issue_ids))
        .order_by_asc(media_issue_comments::Column::CreatedAt)
        .order_by_asc(media_issue_comments::Column::Id);
    if !is_staff {
        comment_query = comment_query.filter(media_issue_comments::Column::IsStaffOnly.eq(false));
    }
    let comment_rows = comment_query.all(conn).await?;
    let mut comments_by_issue: HashMap<i64, Vec<media_issue_comments::Model>> = HashMap::new();
    let mut user_ids: HashSet<String> = HashSet::new();
    for r in &rows {
        if let Some(ref uid) = r.reported_by_user_id {
            user_ids.insert(uid.clone());
        }
        if let Some(ref uid) = r.resolved_by_user_id {
            user_ids.insert(uid.clone());
        }
    }
    for c in comment_rows {
        if let Some(ref uid) = c.author_user_id {
            user_ids.insert(uid.clone());
        }
        comments_by_issue.entry(c.issue_id).or_default().push(c);
    }

    let usernames: HashMap<String, String> = if user_ids.is_empty() || !is_staff {
        HashMap::new()
    } else {
        let ids: Vec<String> = user_ids.into_iter().collect();
        IamService::batch_usernames_conn(conn, &ids).await?
    };

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let item = items_by_id.get(&r.media_item_id);
        let tgt = r.version_target_id.and_then(|id| targets_by_id.get(&id));
        let ep = r.episode_id.and_then(|id| eps_by_id.get(&id));
        let is_reporter = r
            .reported_by_user_id
            .as_deref()
            .is_some_and(|u| u == actor_uid);

        let comments = comments_by_issue
            .remove(&r.id)
            .unwrap_or_default()
            .into_iter()
            .filter(|c| {
                if is_staff {
                    return true;
                }
                let is_system = c.author_user_id.is_none();
                let is_self_author = c.author_user_id.as_deref() == Some(actor_uid.as_str());
                // Non-staff callers see only system events, staff public updates, and their own comments.
                is_system || c.is_staff_author || is_self_author
            })
            .map(|c| {
                let is_system = c.author_user_id.is_none();
                let is_self_author = c.author_user_id.as_deref() == Some(actor_uid.as_str());
                let (author_user_id, author_username) = if is_system {
                    (None, Some("System".to_string()))
                } else if is_staff {
                    let uid = c.author_user_id.as_deref().and_then(|s| s.parse().ok());
                    let uname = c
                        .author_user_id
                        .as_deref()
                        .and_then(|s| usernames.get(s).cloned());
                    (uid, uname)
                } else if is_self_author {
                    (Some(actor.user_id), Some(actor.username.clone()))
                } else {
                    (None, Some("Staff".to_string()))
                };
                MediaIssueCommentView {
                    id: c.id,
                    author_user_id,
                    author_username,
                    is_system,
                    is_staff_only: c.is_staff_only,
                    body: c.body,
                    created_at: c.created_at.to_utc(),
                }
            })
            .collect();

        let (reported_by_user_id, reported_by_username) = if is_staff {
            let uid = r.reported_by_user_id.as_deref().and_then(|s| s.parse().ok());
            let uname = r
                .reported_by_user_id
                .as_deref()
                .and_then(|s| usernames.get(s).cloned());
            (uid, uname)
        } else if is_reporter {
            (Some(actor.user_id), Some(actor.username.clone()))
        } else {
            (None, None)
        };

        let resolved_by_username = if is_staff {
            r.resolved_by_user_id
                .as_deref()
                .and_then(|s| usernames.get(s).cloned())
        } else {
            None
        };

        out.push(MediaIssueView {
            id: r.id,
            media_item_id: MediaItemId::new(r.media_item_id),
            media_title: item
                .map(|m| m.title.clone())
                .unwrap_or_else(|| format!("Media #{}", r.media_item_id)),
            media_type: item
                .map(|m| m.media_type.clone())
                .unwrap_or_else(|| "movie".to_string()),
            media_year: item.and_then(|m| m.year),
            poster_url: item.and_then(|m| m.poster_url.clone()),
            version_target_id: r.version_target_id.map(VersionTargetId::new),
            target_label: tgt.map(|t| t.label.clone()),
            season_number: r.season_number.or_else(|| ep.map(|e| e.season_number)),
            episode_id: r.episode_id.map(EpisodeId::new),
            episode_number: ep.map(|e| e.episode_number),
            media_file_id: r.media_file_id.map(MediaFileId::new),
            reported_by_user_id,
            reported_by_username,
            category: MediaIssueCategory::parse(&r.category).unwrap_or(MediaIssueCategory::Other),
            status: MediaIssueStatus::parse(&r.status).unwrap_or(MediaIssueStatus::Open),
            remediation_kind: r.remediation_kind,
            // Never expose another household user's free-text description to non-staff callers.
            description: if is_staff || is_reporter {
                r.description
            } else {
                String::new()
            },
            resolution_note: r.resolution_note,
            resolved_by_username,
            watcher_count: watcher_counts.get(&r.id).copied().unwrap_or(0),
            is_watching: actor_watching.contains(&r.id),
            is_reporter,
            comments,
            created_at: r.created_at.to_utc(),
            updated_at: r.updated_at.to_utc(),
            resolved_at: r.resolved_at.map(|d| d.to_utc()),
        });
    }
    Ok(out)
}

impl RequestService {
    /// Lists media issues visible to `actor` (all issues for `requests.manage`; own reported
    /// or watched issues for non-staff callers). Strictly `ReadDb`.
    pub async fn list_issues(
        &self,
        actor: &AuthPrincipal,
        filter: MediaIssueListFilter,
    ) -> Result<Vec<MediaIssueView>, CoreError> {
        let conn = self.db.read().conn();
        let is_staff = actor.has_permission("requests.manage");
        let limit = filter
            .limit
            .unwrap_or(DEFAULT_LIST_LIMIT)
            .clamp(1, MAX_LIST_LIMIT);

        let mut cond = Condition::all();
        if let Some(status) = filter.status {
            cond = cond.add(media_issues::Column::Status.eq(status.as_str()));
        } else if filter.active_only {
            cond = cond.add(media_issues::Column::Status.is_in(["open", "remediating"]));
        }
        if let Some(cat) = filter.category {
            cond = cond.add(media_issues::Column::Category.eq(cat.as_str()));
        }
        if let Some(mid) = filter.media_item_id {
            cond = cond.add(media_issues::Column::MediaItemId.eq(mid.as_i64()));
        }

        if !is_staff {
            let uid_str = actor.user_id.to_string();
            let watched_ids: Vec<i64> = media_issue_watchers::Entity::find()
                .select_only()
                .column(media_issue_watchers::Column::IssueId)
                .filter(media_issue_watchers::Column::UserId.eq(&uid_str))
                .into_tuple()
                .all(conn)
                .await?;
            let mut vis = Condition::any().add(media_issues::Column::ReportedByUserId.eq(&uid_str));
            if !watched_ids.is_empty() {
                vis = vis.add(media_issues::Column::Id.is_in(watched_ids));
            }
            cond = cond.add(vis);
        }

        let rows = media_issues::Entity::find()
            .filter(cond)
            .order_by_desc(media_issues::Column::CreatedAt)
            .order_by_desc(media_issues::Column::Id)
            .limit(limit)
            .all(conn)
            .await?;

        hydrate_issue_views_conn(conn, actor, rows).await
    }

    /// Returns active (`open` / `remediating`) issues for a media item so Media Detail can
    /// render duplicate-coalescing banners and **"Notify me when fixed"** toggles. Strictly `ReadDb`.
    pub async fn list_active_issues_for_media(
        &self,
        actor: &AuthPrincipal,
        media_item_id: MediaItemId,
    ) -> Result<Vec<MediaIssueView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = media_issues::Entity::find()
            .filter(media_issues::Column::MediaItemId.eq(media_item_id.as_i64()))
            .filter(media_issues::Column::Status.is_in(["open", "remediating"]))
            .order_by_desc(media_issues::Column::CreatedAt)
            .order_by_desc(media_issues::Column::Id)
            .all(conn)
            .await?;
        hydrate_issue_views_conn(conn, actor, rows).await
    }

    /// Returns aggregate counts by status for the Issues tab badge. Strictly `ReadDb`.
    pub async fn get_issue_summary(
        &self,
        actor: &AuthPrincipal,
    ) -> Result<MediaIssueSummaryView, CoreError> {
        let conn = self.db.read().conn();
        let is_staff = actor.has_permission("requests.manage");
        let mut query = media_issues::Entity::find()
            .select_only()
            .column(media_issues::Column::Status);
        if !is_staff {
            let uid_str = actor.user_id.to_string();
            let watched_ids: Vec<i64> = media_issue_watchers::Entity::find()
                .select_only()
                .column(media_issue_watchers::Column::IssueId)
                .filter(media_issue_watchers::Column::UserId.eq(&uid_str))
                .into_tuple()
                .all(conn)
                .await?;
            let mut vis = Condition::any().add(media_issues::Column::ReportedByUserId.eq(&uid_str));
            if !watched_ids.is_empty() {
                vis = vis.add(media_issues::Column::Id.is_in(watched_ids));
            }
            query = query.filter(vis);
        }
        let statuses: Vec<String> = query.into_tuple().all(conn).await?;
        let mut out = MediaIssueSummaryView {
            open: 0,
            remediating: 0,
            resolved: 0,
            dismissed: 0,
        };
        for s in statuses {
            match s.as_str() {
                "open" => out.open += 1,
                "remediating" => out.remediating += 1,
                "resolved" => out.resolved += 1,
                "dismissed" => out.dismissed += 1,
                _ => {}
            }
        }
        Ok(out)
    }
}

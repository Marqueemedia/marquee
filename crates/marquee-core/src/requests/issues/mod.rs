//! Media Issue Reporting, watcher coalescing, 1-click remediation, and auto-resolution.
//!
//! Owns `requests::issues` DTOs, `RequestFileLifecycleHook`, and `RequestService` issue entry points
//! (`report_issue`, `list_issues`, `list_active_issues_for_media`, `set_issue_watch`,
//! `add_issue_comment`, `replace_issue_release`, `resolve_issue`).
//! Does *not* own Core media file deletion (`targets`), blocklist HTTP APIs (`acquisition`), or
//! Core IAM tables (`iam` — uses `IamService::resolve_live_principal_tx` & `batch_usernames_conn`).
//! Invariants: strictly 1-way sidecar; enforces live `requests.manage + library.delete + queue.manage`
//! inside `write_tx_retry` before 1-click release replacement; strips `is_staff_only` comments and
//! peer reporter identities from non-staff responses.

mod create;
mod queries;
mod remediate;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use marquee_domain::{MediaIssueCategory, MediaIssueStatus};
use marquee_domain::{EpisodeId, MediaFileId, MediaItemId, UserId, VersionTargetId};

pub use remediate::RequestFileLifecycleHook;

pub const MAX_OPEN_ISSUES_PER_NON_STAFF_USER: u64 = 20;
pub const MAX_ISSUE_DESCRIPTION_CHARS: usize = 1000;
pub const MAX_ISSUE_COMMENT_CHARS: usize = 1000;

#[derive(Debug, Clone)]
pub struct CreateMediaIssueInput {
    pub media_item_id: MediaItemId,
    pub version_target_id: Option<VersionTargetId>,
    pub season_number: Option<i32>,
    pub episode_id: Option<EpisodeId>,
    pub media_file_id: Option<MediaFileId>,
    pub category: MediaIssueCategory,
    pub description: String,
}

#[derive(Debug, Clone)]
pub struct ResolveMediaIssueInput {
    pub status: MediaIssueStatus,
    pub resolution_note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ReplaceIssueReleaseInput {
    pub version_target_id: Option<VersionTargetId>,
    pub recycle_immediately: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MediaIssueListFilter {
    pub status: Option<MediaIssueStatus>,
    pub active_only: bool,
    pub category: Option<MediaIssueCategory>,
    pub media_item_id: Option<MediaItemId>,
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaIssueCommentView {
    pub id: i64,
    pub author_user_id: Option<UserId>,
    pub author_username: Option<String>,
    pub is_system: bool,
    pub is_staff_only: bool,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaIssueView {
    pub id: i64,
    pub media_item_id: MediaItemId,
    pub media_title: String,
    pub media_type: String,
    pub media_year: Option<i32>,
    pub poster_url: Option<String>,
    pub version_target_id: Option<VersionTargetId>,
    pub target_label: Option<String>,
    pub season_number: Option<i32>,
    pub episode_id: Option<EpisodeId>,
    pub episode_number: Option<i32>,
    pub media_file_id: Option<MediaFileId>,
    pub reported_by_user_id: Option<UserId>,
    pub reported_by_username: Option<String>,
    pub category: MediaIssueCategory,
    pub status: MediaIssueStatus,
    pub remediation_kind: Option<String>,
    pub description: String,
    pub resolution_note: Option<String>,
    pub resolved_by_username: Option<String>,
    pub watcher_count: u64,
    pub is_watching: bool,
    pub is_reporter: bool,
    pub comments: Vec<MediaIssueCommentView>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaIssueCreateResult {
    pub issue: MediaIssueView,
    pub coalesced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaIssueReplaceResult {
    pub issue: MediaIssueView,
    pub blocklisted_title: Option<String>,
    pub recycled_file: bool,
    pub search_job_id: Option<marquee_domain::JobId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaIssueSummaryView {
    pub open: u64,
    pub remediating: u64,
    pub resolved: u64,
    pub dismissed: u64,
}

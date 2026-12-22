//! GitHub branch update checking and instance-scoped ETag caching for `SystemService`.
//!
//! Owns `UpdateCheckView`, `CachedUpdateCheck`, and `SystemService::check_for_updates*`.
//! Does *not* own HTTP transport (`marquee-integrations::update_check`) or HTTP routes
//! (`marquee-server/src/routes/system/updates.rs`).
//! Invariants: never performs DB writes, caches per-branch ETags in a bounded instance map (max 16).

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{ChangelogEntry, SystemService};
use crate::error::CoreError;

const UPDATE_CHECK_CACHE_TTL: Duration = Duration::from_secs(300);
const MAX_UPDATE_CACHE_ENTRIES: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckView {
    pub branch: String,
    pub current_version: String,
    pub current_sha: Option<String>,
    pub latest_version: Option<String>,
    pub latest_sha: Option<String>,
    pub latest_commit_message: Option<String>,
    pub latest_commit_date: Option<DateTime<Utc>>,
    pub commit_url: Option<String>,
    pub latest_changelog: Option<ChangelogEntry>,
    pub update_available: bool,
    pub checked_at: DateTime<Utc>,
    pub error: Option<String>,
}

#[derive(Clone)]
pub(super) struct CachedUpdateCheck {
    pub(super) view: UpdateCheckView,
    pub(super) etag: Option<String>,
    pub(super) checked_at: Instant,
}

impl SystemService {
    /// Checks whether a newer commit/version is available on the configured (or overridden)
    /// GitHub branch of `Marqueemedia/marquee`. Results are cached per branch for 5 minutes
    /// unless `force_refresh` is true. Never performs DB writes.
    pub async fn check_for_updates(
        &self,
        branch_override: Option<&str>,
        force_refresh: bool,
    ) -> Result<UpdateCheckView, CoreError> {
        self.check_for_updates_against(
            marquee_integrations::DEFAULT_GITHUB_API_BASE,
            marquee_integrations::DEFAULT_GITHUB_RAW_BASE,
            branch_override,
            force_refresh,
        )
        .await
    }

    /// Checks for updates against custom GitHub API/raw base URLs (used by integration tests).
    pub async fn check_for_updates_against(
        &self,
        api_base: &str,
        raw_base: &str,
        branch_override: Option<&str>,
        force_refresh: bool,
    ) -> Result<UpdateCheckView, CoreError> {
        let branch = match branch_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => marquee_integrations::validate_update_branch(raw)
                .map_err(|msg| CoreError::validation(msg, Some("branch")))?,
            None => self.settings.get_general().await?.update_branch,
        };

        let cached_entry = {
            let guard = self.update_cache.read().await;
            guard.get(&branch).cloned()
        };

        if !force_refresh
            && let Some(ref cached) = cached_entry
            && cached.checked_at.elapsed() < UPDATE_CHECK_CACHE_TTL
        {
            return Ok(cached.view.clone());
        }

        let current_version = env!("CARGO_PKG_VERSION").to_string();
        let current_sha = option_env!("MARQUEE_BUILD_GIT_SHA").map(str::to_string);
        let now = Utc::now();
        let if_none_match = cached_entry.as_ref().and_then(|c| c.etag.as_deref());

        let (view, new_etag) = match marquee_integrations::check_github_branch_update(
            &self.http_factory,
            api_base,
            raw_base,
            marquee_integrations::DEFAULT_UPDATE_REPO_OWNER,
            marquee_integrations::DEFAULT_UPDATE_REPO_NAME,
            &branch,
            if_none_match,
        )
        .await
        {
            Ok(marquee_integrations::BranchUpdateFetchResult::NotModified { etag }) => {
                if let Some(mut cached) = cached_entry {
                    cached.view.checked_at = now;
                    (cached.view, etag.or(cached.etag))
                } else {
                    (
                        UpdateCheckView {
                            branch: branch.clone(),
                            current_version,
                            current_sha,
                            latest_version: None,
                            latest_sha: None,
                            latest_commit_message: None,
                            latest_commit_date: None,
                            commit_url: None,
                            latest_changelog: None,
                            update_available: false,
                            checked_at: now,
                            error: Some(
                                "GitHub returned 304 Not Modified without cached state".to_string(),
                            ),
                        },
                        None,
                    )
                }
            }
            Ok(marquee_integrations::BranchUpdateFetchResult::Updated(info)) => {
                let info = *info;
                let update_available = match (&current_sha, info.latest_version.as_deref()) {
                    (Some(local_sha), _) => {
                        let a = local_sha.to_ascii_lowercase();
                        let b = info.latest_sha.to_ascii_lowercase();
                        !a.starts_with(&b) && !b.starts_with(&a)
                    }
                    (None, Some(remote_ver)) => remote_ver.trim() != current_version.trim(),
                    (None, None) => false,
                };
                (
                    UpdateCheckView {
                        branch: info.branch,
                        current_version,
                        current_sha,
                        latest_version: info.latest_version,
                        latest_sha: Some(info.latest_sha),
                        latest_commit_message: info.latest_commit_message,
                        latest_commit_date: info.latest_commit_date,
                        commit_url: info.commit_url,
                        latest_changelog: info.latest_changelog.map(Into::into),
                        update_available,
                        checked_at: now,
                        error: None,
                    },
                    info.etag,
                )
            }
            Err(err) => (
                UpdateCheckView {
                    branch: branch.clone(),
                    current_version,
                    current_sha,
                    latest_version: None,
                    latest_sha: None,
                    latest_commit_message: None,
                    latest_commit_date: None,
                    commit_url: None,
                    latest_changelog: None,
                    update_available: false,
                    checked_at: now,
                    error: Some(err),
                },
                None,
            ),
        };

        if view.error.is_none() {
            let mut guard = self.update_cache.write().await;
            if guard.len() >= MAX_UPDATE_CACHE_ENTRIES
                && !guard.contains_key(&branch)
                && let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, entry)| entry.checked_at)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
            guard.insert(
                branch,
                CachedUpdateCheck {
                    view: view.clone(),
                    etag: new_etag,
                    checked_at: Instant::now(),
                },
            );
        }

        Ok(view)
    }
}

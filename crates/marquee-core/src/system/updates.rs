//! GitHub branch update checking and instance-scoped ETag caching for `SystemService`.
//!
//! Owns `UpdateCheckView`, `CachedUpdateCheck`, `compare_update_available`, and
//! `SystemService::check_for_updates*`. Does *not* own HTTP transport
//! (`marquee-integrations::update_check`) or HTTP routes (`routes/system/updates.rs`).
//! Invariants: never performs DB writes; caches ETags and transient errors (60s negative TTL)
//! in a bounded instance map (max 16) with singleflight coalescing and strict SemVer ordering.

use std::cmp::Ordering;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::changelog::SemVer;
use super::{ChangelogEntry, SystemService, non_empty_build_env};
use crate::error::CoreError;

const UPDATE_CHECK_CACHE_TTL: Duration = Duration::from_secs(300);
const UPDATE_ERROR_CACHE_TTL: Duration = Duration::from_secs(60);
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
    pub(super) ttl: Duration,
}

fn is_valid_non_empty_hex_sha(raw: &str) -> bool {
    !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Computes whether a remote branch release/commit represents an update using strict SemVer 2.0
/// ordering first, falling back to non-empty hex SHA prefix comparison only when versions match
/// or remote version is unavailable.
pub(super) fn compare_update_available(
    current_version: &str,
    current_sha: Option<&str>,
    latest_version: Option<&str>,
    latest_sha: &str,
) -> bool {
    let sha_differs = || {
        let Some(local_raw) = current_sha.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let remote_raw = latest_sha.trim();
        if !is_valid_non_empty_hex_sha(local_raw) || !is_valid_non_empty_hex_sha(remote_raw) {
            return false;
        }
        let a = local_raw.to_ascii_lowercase();
        let b = remote_raw.to_ascii_lowercase();
        !a.starts_with(&b) && !b.starts_with(&a)
    };

    match (
        SemVer::parse(current_version),
        latest_version.and_then(SemVer::parse),
    ) {
        (Some(cur), Some(rem)) => match rem.cmp(&cur) {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal => sha_differs(),
        },
        _ => match latest_version.map(str::trim).filter(|s| !s.is_empty()) {
            Some(rem_raw) if rem_raw != current_version.trim() => {
                // If either version is unparseable, only report update if SHA differs or no SHA exists.
                current_sha.is_none_or(|s| s.trim().is_empty()) || sha_differs()
            }
            Some(_) => sha_differs(),
            None => sha_differs(),
        },
    }
}

impl SystemService {
    /// Checks whether a newer commit/version is available on the configured (or overridden)
    /// GitHub branch of `Marqueemedia/marquee`. Results are cached per branch for 5 minutes
    /// (errors for 60 seconds) unless `force_refresh` is true. Never performs DB writes.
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

        if !force_refresh {
            let guard = self.update_cache.read().await;
            if let Some(cached) = guard.get(&branch)
                && cached.checked_at.elapsed() < cached.ttl
            {
                return Ok(cached.view.clone());
            }
        }

        // Singleflight coalescing prevents concurrent refreshes from exhausting GitHub rate limits.
        let _flight = self.update_flight.lock().await;
        let cached_entry = {
            let guard = self.update_cache.read().await;
            guard.get(&branch).cloned()
        };
        if !force_refresh
            && let Some(ref cached) = cached_entry
            && cached.checked_at.elapsed() < cached.ttl
        {
            return Ok(cached.view.clone());
        }

        let current_version = env!("CARGO_PKG_VERSION").to_string();
        let current_sha = non_empty_build_env(option_env!("MARQUEE_BUILD_GIT_SHA"));
        let now = Utc::now();
        let if_none_match = cached_entry.as_ref().and_then(|c| c.etag.as_deref());

        let (view, new_etag, ttl) = match marquee_integrations::check_github_branch_update(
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
                    cached.view.error = None;
                    (cached.view, etag.or(cached.etag), UPDATE_CHECK_CACHE_TTL)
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
                        UPDATE_ERROR_CACHE_TTL,
                    )
                }
            }
            Ok(marquee_integrations::BranchUpdateFetchResult::Updated(info)) => {
                let info = *info;
                let update_available = compare_update_available(
                    &current_version,
                    current_sha.as_deref(),
                    info.latest_version.as_deref(),
                    &info.latest_sha,
                );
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
                    UPDATE_CHECK_CACHE_TTL,
                )
            }
            Err(err) => {
                let preserved_etag = cached_entry.and_then(|c| c.etag);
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
                        error: Some(err),
                    },
                    preserved_etag,
                    UPDATE_ERROR_CACHE_TTL,
                )
            }
        };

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
                ttl,
            },
        );

        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_update_available_respects_semver_and_empty_sha() {
        // Downgrade must not report update available even when SHA differs.
        assert!(!compare_update_available(
            "2.0.0-rc.15",
            Some("aaaaaaaaaaaa"),
            Some("2.0.0-rc.14"),
            "bbbbbbbbbbbb"
        ));
        assert!(!compare_update_available(
            "2.0.0-rc.15",
            None,
            Some("2.0.0-rc.14"),
            "bbbbbbbbbbbb"
        ));
        // Upgrade reports update available.
        assert!(compare_update_available(
            "2.0.0-rc.15",
            Some("aaaaaaaaaaaa"),
            Some("2.0.0"),
            "bbbbbbbbbbbb"
        ));
        // Empty local SHA must not disable version-based update detection.
        assert!(compare_update_available(
            "2.0.0-rc.15",
            Some(""),
            Some("2.0.0"),
            "bbbbbbbbbbbb"
        ));
        // Same version falls back to hex SHA comparison.
        assert!(compare_update_available(
            "2.0.0-rc.15",
            Some("aaaaaaaaaaaa"),
            Some("2.0.0-rc.15"),
            "bbbbbbbbbbbb"
        ));
        assert!(!compare_update_available(
            "2.0.0-rc.15",
            Some("abcdef123456"),
            Some("2.0.0-rc.15"),
            "abcdef123456"
        ));
        assert!(!compare_update_available(
            "2.0.0-rc.15",
            Some(""),
            Some("2.0.0-rc.15"),
            "abcdef123456"
        ));
    }
}

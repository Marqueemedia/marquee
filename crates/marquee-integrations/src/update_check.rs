//! GitHub branch version/update checker for Marquee v2 System Health.
//!
//! Fetches the latest commit metadata and workspace `Cargo.toml` version for a configured branch
//! on `Marqueemedia/marquee` via the GitHub REST API and raw content host. Does *not* persist
//! settings or perform self-updates (`marquee-core::system` orchestrates caching and status comparison).
//! Invariants: uses `HttpClientFactory` with bounded response reads and strict branch validation.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::http::{HttpClientFactory, read_limited_json, read_limited_text};

pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
pub const DEFAULT_GITHUB_RAW_BASE: &str = "https://raw.githubusercontent.com";
pub const DEFAULT_UPDATE_REPO_OWNER: &str = "Marqueemedia";
pub const DEFAULT_UPDATE_REPO_NAME: &str = "marquee";

const MAX_BRANCH_LEN: usize = 64;
const MAX_GITHUB_JSON_BYTES: usize = 512 * 1024;
const MAX_CARGO_TOML_BYTES: usize = 256 * 1024;
const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteChangelogEntry {
    pub version: String,
    pub date: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub new: Vec<String>,
    #[serde(default)]
    pub improved: Vec<String>,
    #[serde(default)]
    pub fixed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchUpdateInfo {
    pub branch: String,
    pub latest_version: Option<String>,
    pub latest_sha: String,
    pub latest_commit_message: Option<String>,
    pub latest_commit_date: Option<DateTime<Utc>>,
    pub commit_url: Option<String>,
    pub latest_changelog: Option<RemoteChangelogEntry>,
    pub etag: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchUpdateFetchResult {
    NotModified { etag: Option<String> },
    Updated(Box<BranchUpdateInfo>),
}

#[derive(Debug, Deserialize)]
struct GitHubCommitResponse {
    sha: String,
    html_url: Option<String>,
    commit: Option<GitHubCommitDetail>,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitDetail {
    message: Option<String>,
    committer: Option<GitHubCommitAuthor>,
    author: Option<GitHubCommitAuthor>,
}

#[derive(Debug, Deserialize)]
struct GitHubCommitAuthor {
    date: Option<DateTime<Utc>>,
}

/// Validates and normalizes a Git branch name for update checking.
pub fn validate_update_branch(raw: &str) -> Result<String, String> {
    let branch = raw.trim();
    if branch.is_empty() {
        return Err("Branch name must not be empty".to_string());
    }
    if branch.len() > MAX_BRANCH_LEN {
        return Err(format!(
            "Branch name must be at most {MAX_BRANCH_LEN} characters"
        ));
    }
    if branch.starts_with('/')
        || branch.ends_with('/')
        || branch.starts_with('.')
        || branch.ends_with('.')
        || branch.contains("..")
        || branch.contains("//")
    {
        return Err("Branch name contains invalid path sequence".to_string());
    }
    if !branch
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
    {
        return Err(
            "Branch name may only contain letters, numbers, '.', '_', '-', and '/'".to_string(),
        );
    }
    for seg in branch.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.starts_with('.')
            || seg.ends_with('.')
            || seg.to_ascii_lowercase().ends_with(".lock")
        {
            return Err("Branch name contains invalid path segment".to_string());
        }
    }
    Ok(branch.to_string())
}

fn validate_repo_segment(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(format!("Invalid GitHub {label}"));
    }
    if trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!("Invalid GitHub {label} characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_clean_base_url(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = url::Url::parse(trimmed).map_err(|_| format!("Invalid {label} URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("{label} must use http:// or https://"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!("{label} must not contain embedded credentials"));
    }
    if parsed.origin().ascii_serialization() == "null" {
        return Err(format!("{label} must have a valid host"));
    }
    Ok(trimmed.to_string())
}

/// Extracts `version = "..."` from `[workspace.package]` (or `[package]`) in a `Cargo.toml`.
pub fn parse_workspace_cargo_version(toml_text: &str) -> Option<String> {
    let mut in_pkg_section = false;
    for raw_line in toml_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_pkg_section = line == "[workspace.package]" || line == "[package]";
            continue;
        }
        if !in_pkg_section {
            continue;
        }
        if let Some(rest) = line.strip_prefix("version") {
            let rest = rest.trim_start();
            if let Some(val) = rest.strip_prefix('=') {
                let val = val.trim_start();
                let parsed = if let Some(after_q) = val.strip_prefix('"') {
                    after_q.split_once('"').map(|(v, _)| v)
                } else if let Some(after_q) = val.strip_prefix('\'') {
                    after_q.split_once('\'').map(|(v, _)| v)
                } else {
                    Some(val.split('#').next().unwrap_or("").trim())
                };
                if let Some(v) = parsed.map(str::trim).filter(|s| !s.is_empty()) {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn encode_branch_segments(branch: &str) -> String {
    branch
        .split('/')
        .map(|seg| url::form_urlencoded::byte_serialize(seg.as_bytes()).collect::<String>())
        .collect::<Vec<_>>()
        .join("/")
}

fn sanitize_commit_url(raw: Option<String>) -> Option<String> {
    let candidate = raw?.trim().to_string();
    let parsed = url::Url::parse(&candidate).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    match parsed.scheme() {
        "https" | "http" => Some(candidate),
        _ => None,
    }
}

/// Fetches the latest commit metadata and Cargo workspace version for `branch` from GitHub.
///
/// When `if_none_match` is provided, sends `If-None-Match` so GitHub `304 Not Modified`
/// responses do not consume the unauthenticated 60 req/hr rate limit.
pub async fn check_github_branch_update(
    http: &HttpClientFactory,
    api_base: &str,
    raw_base: &str,
    owner: &str,
    repo: &str,
    branch: &str,
    if_none_match: Option<&str>,
) -> Result<BranchUpdateFetchResult, String> {
    let branch = validate_update_branch(branch)?;
    let api_base = validate_clean_base_url(api_base, "api_base")?;
    let raw_base = validate_clean_base_url(raw_base, "raw_base")?;
    let owner = validate_repo_segment(owner, "owner")?;
    let repo = validate_repo_segment(repo, "repo")?;
    let encoded_branch = encode_branch_segments(&branch);
    let client = http
        .default_client()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

    let commit_url = format!("{api_base}/repos/{owner}/{repo}/commits/{encoded_branch}");
    let mut req = client
        .get(&commit_url)
        .timeout(UPDATE_CHECK_TIMEOUT)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(etag) = if_none_match.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("GitHub request failed: {}", e.without_url()))?;

    let response_etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let status = resp.status();
    if status == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(BranchUpdateFetchResult::NotModified {
            etag: response_etag.or_else(|| if_none_match.map(str::to_string)),
        });
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(format!("Branch '{branch}' was not found on {owner}/{repo}"));
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return Err("GitHub API rate limit reached; try again later".to_string());
    }
    if !status.is_success() {
        return Err(format!("GitHub returned HTTP {}", status.as_u16()));
    }

    let commit_data: GitHubCommitResponse = read_limited_json(resp, MAX_GITHUB_JSON_BYTES)
        .await
        .map_err(|e| format!("Failed to parse GitHub commit response: {e}"))?;

    let short_sha: String = commit_data.sha.chars().take(12).collect();
    let latest_commit_message = commit_data
        .commit
        .as_ref()
        .and_then(|c| c.message.as_deref())
        .and_then(|m| m.lines().next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let latest_commit_date = commit_data.commit.as_ref().and_then(|c| {
        c.committer
            .as_ref()
            .and_then(|a| a.date)
            .or_else(|| c.author.as_ref().and_then(|a| a.date))
    });

    // Best-effort concurrent fetch of Cargo.toml (workspace version) and changelog.json (notes).
    // Pin to the exact commit SHA when valid hex to avoid Fastly CDN 5-minute branch skew.
    let raw_ref = if commit_data.sha.len() == 40
        && commit_data.sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        commit_data.sha.as_str()
    } else {
        encoded_branch.as_str()
    };
    let raw_url = format!("{raw_base}/{owner}/{repo}/{raw_ref}/Cargo.toml");
    let changelog_url = format!("{raw_base}/{owner}/{repo}/{raw_ref}/changelog.json");
    let cargo_fut = async {
        match client.get(&raw_url).timeout(UPDATE_CHECK_TIMEOUT).send().await {
            Ok(r) if r.status().is_success() => read_limited_text(r, MAX_CARGO_TOML_BYTES)
                .await
                .ok()
                .and_then(|txt| parse_workspace_cargo_version(&txt)),
            _ => None,
        }
    };
    let changelog_fut = async {
        match client
            .get(&changelog_url)
            .timeout(UPDATE_CHECK_TIMEOUT)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                read_limited_json::<Vec<RemoteChangelogEntry>>(r, MAX_CARGO_TOML_BYTES)
                    .await
                    .ok()
                    .and_then(|mut entries| entries.drain(..).next())
            }
            _ => None,
        }
    };
    let (latest_version, latest_changelog) = tokio::join!(cargo_fut, changelog_fut);

    Ok(BranchUpdateFetchResult::Updated(Box::new(
        BranchUpdateInfo {
            branch,
            latest_version,
            latest_sha: short_sha,
            latest_commit_message,
            latest_commit_date,
            commit_url: sanitize_commit_url(commit_data.html_url),
            latest_changelog,
            etag: response_etag,
        },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_branch_names() {
        assert_eq!(validate_update_branch("develop").unwrap(), "develop");
        assert_eq!(validate_update_branch("main").unwrap(), "main");
        assert_eq!(
            validate_update_branch("release/2.0").unwrap(),
            "release/2.0"
        );
        assert!(validate_update_branch("").is_err());
        assert!(validate_update_branch("../evil").is_err());
        assert!(validate_update_branch("foo/./bar").is_err());
        assert!(validate_update_branch("foo/bar.lock").is_err());
        assert!(validate_update_branch("foo/.hidden").is_err());
        assert!(validate_update_branch("branch with spaces").is_err());
        assert!(validate_update_branch("/leading").is_err());
    }

    #[test]
    fn parses_workspace_cargo_version() {
        let sample = r#"
[workspace]
members = ["crates/*"]

[workspace.package]
version = "2.1.0-rc.2" # inline comment
edition = "2024"
"#;
        assert_eq!(
            parse_workspace_cargo_version(sample).as_deref(),
            Some("2.1.0-rc.2")
        );
        let hash_in_val = r#"
[workspace.package]
version = "2.1.0+build#1" # trailing
"#;
        assert_eq!(
            parse_workspace_cargo_version(hash_in_val).as_deref(),
            Some("2.1.0+build#1")
        );
    }

    #[test]
    fn sanitizes_commit_url_scheme() {
        assert_eq!(
            sanitize_commit_url(Some(
                "https://github.com/Marqueemedia/marquee/commit/abc".into()
            ))
            .as_deref(),
            Some("https://github.com/Marqueemedia/marquee/commit/abc")
        );
        assert_eq!(
            sanitize_commit_url(Some("http://127.0.0.1:8080/commit/abc".into())).as_deref(),
            Some("http://127.0.0.1:8080/commit/abc")
        );
        assert_eq!(
            sanitize_commit_url(Some("https://user:pass@github.com/commit/abc".into())),
            None
        );
        assert_eq!(
            sanitize_commit_url(Some("javascript:alert(1)".into())),
            None
        );
        assert_eq!(
            sanitize_commit_url(Some("data:text/html,hi".into())),
            None
        );
        assert_eq!(sanitize_commit_url(Some("not-a-url".into())), None);
    }
}

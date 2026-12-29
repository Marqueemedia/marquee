//! Remote HTTP, GitHub Contents API, and custom-mirror `manifest.json` fetching for quality sync.
//!
//! Owns `fetch_text`, `check_or_fetch_github_head_etag`, `list_github_dir`, `resolve_source_files`,
//! `fetch_stream`, and URL/segment/host security validators. Does *not* own YAML/JSON schema
//! conversion (`sync::mapper`) or bundle orchestration (`sync::mod`).
//! Invariants: blocks all HTTP redirects, enforces `reject_cloud_metadata_url` and same-origin
//! manifest path confinement, and restricts GitHub bearer tokens strictly to HTTPS GitHub hosts.

use anyhow::{Context, Result, bail};
use futures::stream::{self, StreamExt};
use reqwest::StatusCode;
use reqwest::header::IF_NONE_MATCH;
use secrecy::ExposeSecret;
use url::Url;

use crate::http::{
    SMALL_MAX_RESPONSE_BYTES, read_limited_bytes, read_limited_text, redact_url_secrets,
    reject_cloud_metadata_url, same_url_origin, validate_base_url,
};

use super::dto::{GitHubCommitHead, GitHubContentEntry, ManifestIndex, SourceListing};
use super::mapper::decode_percent;
use super::{
    FETCH_CONCURRENCY, MAX_CUSTOM_FORMAT_URLS, MAX_PROFILE_URLS, QualitySyncClient, SYNC_TIMEOUT,
};

fn check_github_rate_limit(res: &reqwest::Response) -> Result<()> {
    if res.status() == StatusCode::TOO_MANY_REQUESTS
        || (res.status() == StatusCode::FORBIDDEN
            && res
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                == Some("0"))
    {
        let reset_hint = res
            .headers()
            .get("x-ratelimit-reset")
            .and_then(|v| v.to_str().ok())
            .map(|ts| format!(" (resets at unix {ts})"))
            .unwrap_or_default();
        bail!(
            "GitHub API rate limit exceeded (HTTP {}){reset_hint}; configure a GitHub Personal Access Token in Quality Sync Settings",
            res.status().as_u16()
        );
    }
    Ok(())
}

impl QualitySyncClient {
    fn apply_github_auth(
        &self,
        req: reqwest::RequestBuilder,
        target_url: &str,
        allow_github_auth: bool,
    ) -> reqwest::RequestBuilder {
        if allow_github_auth
            && is_github_host(target_url)
            && let Some(token) = &self.github_token
        {
            return req.bearer_auth(token.expose_secret().trim());
        }
        req
    }

    pub(super) async fn fetch_text(&self, url: &str, allow_github_auth: bool) -> Result<String> {
        reject_cloud_metadata_url(url)?;
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let safe_url = redact_url_secrets(url);
        let res = self
            .resilience
            .send_with_retry("quality_sync", || {
                self.apply_github_auth(
                    client.get(url).timeout(SYNC_TIMEOUT),
                    url,
                    allow_github_auth,
                )
            })
            .await
            .with_context(|| format!("Failed to fetch {safe_url}"))?;

        if is_http_redirect(res.status()) {
            bail!("Blocked HTTP redirect from {safe_url}");
        }
        if !res.status().is_success() {
            bail!("HTTP {} fetching {safe_url}", res.status());
        }
        read_limited_text(res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .with_context(|| format!("Failed reading response body from {safe_url}"))
    }

    /// Checks or fetches the GitHub branch HEAD ETag (falling back to commit SHA) with optional
    /// `If-None-Match` revalidation. Returns `(not_modified, Option<etag>)`.
    async fn check_or_fetch_github_head_etag(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        if_none_match: Option<&str>,
    ) -> Result<(bool, Option<String>)> {
        let prev = if_none_match.map(str::trim).filter(|s| !s.is_empty());
        let url = format!("https://api.github.com/repos/{owner}/{repo}/commits/{branch}");
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let res = self
            .resilience
            .send_with_retry("quality_sync", || {
                let mut req = client
                    .get(&url)
                    .timeout(SYNC_TIMEOUT)
                    .header("Accept", "application/vnd.github+json");
                if let Some(tag) = prev {
                    req = req.header(IF_NONE_MATCH, tag);
                }
                self.apply_github_auth(req, &url, true)
            })
            .await;

        let res = match res {
            Ok(r) => r,
            // When doing an unconditioned ETag probe, treat transient errors as best-effort None.
            Err(_) if prev.is_none() => return Ok((false, None)),
            Err(e) => return Err(e),
        };

        if let Some(tag) = prev
            && res.status() == StatusCode::NOT_MODIFIED
        {
            return Ok((true, Some(tag.to_string())));
        }
        check_github_rate_limit(&res)?;
        if matches!(res.status(), StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY) {
            bail!(
                "GitHub repository or branch '{owner}/{repo}@{branch}' not found (HTTP {})",
                res.status().as_u16()
            );
        }
        if !res.status().is_success() {
            return Ok((false, None));
        }

        let etag_hdr = res
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if etag_hdr.is_some() {
            return Ok((false, etag_hdr));
        }
        let Ok(bytes) = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await else {
            return Ok((false, None));
        };
        let sha_etag = serde_json::from_slice::<GitHubCommitHead>(&bytes)
            .ok()
            .and_then(|h| h.sha)
            .filter(|s| !s.is_empty())
            .map(|s| format!("\"{s}\""));
        Ok((false, sha_etag))
    }

    async fn list_github_dir(
        &self,
        owner: &str,
        repo: &str,
        dir: &str,
        branch: &str,
        extensions: &[&str],
        required: bool,
    ) -> Result<Vec<String>> {
        if !valid_github_seg(owner) || !valid_github_seg(repo) {
            bail!("Invalid GitHub owner or repository name");
        }
        if !valid_github_ref(branch) {
            bail!("Invalid GitHub branch reference");
        }
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("https://api.github.com/repos/{owner}/{repo}/contents/{dir}");
        let res = self
            .resilience
            .send_with_retry("quality_sync", || {
                self.apply_github_auth(
                    client
                        .get(&url)
                        .timeout(SYNC_TIMEOUT)
                        .query(&[("ref", branch)])
                        .header("Accept", "application/vnd.github+json"),
                    &url,
                    true,
                )
            })
            .await
            .with_context(|| format!("GitHub API request failed for {owner}/{repo}/{dir}"))?;

        check_github_rate_limit(&res)?;
        if res.status() == StatusCode::NOT_FOUND {
            if required {
                bail!("GitHub directory '{owner}/{repo}/{dir}' (branch '{branch}') not found (HTTP 404)");
            }
            return Ok(Vec::new());
        }
        if !res.status().is_success() {
            bail!(
                "GitHub API {} returned HTTP {}",
                redact_url_secrets(&url),
                res.status()
            );
        }

        let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
        let entries: Vec<GitHubContentEntry> =
            serde_json::from_slice(&bytes).context("Invalid GitHub listing JSON")?;

        let mut urls = Vec::new();
        for entry in entries {
            if entry.entry_type != "file"
                || !extensions
                    .iter()
                    .any(|ext| entry.name.to_ascii_lowercase().ends_with(ext))
            {
                continue;
            }
            if let Some(dl) = entry.download_url {
                reject_cloud_metadata_url(&dl)?;
                if !is_github_host(&dl) {
                    bail!(
                        "GitHub directory listing returned unexpected download URL host: {}",
                        redact_url_secrets(&dl)
                    );
                }
                urls.push(dl);
            }
        }
        Ok(urls)
    }

    pub(super) async fn resolve_source_files(
        &self,
        repo_url: &str,
        branch: &str,
        cf_dir: Option<&str>,
        profiles_dir: &str,
        extensions: &[&str],
        if_none_match: Option<&str>,
    ) -> Result<SourceListing> {
        let trimmed_repo = repo_url.trim();
        if trimmed_repo.is_empty() {
            bail!("Repository URL is required");
        }
        let clean_base = validate_base_url(trimmed_repo, trimmed_repo)?;
        let base = clean_base.as_str();
        let base_parsed = Url::parse(base).context("Invalid repository base URL")?;

        // GitHub HTTPS repo URL -> GitHub Contents API (with optional commit ETag check)
        if base_parsed.scheme() == "https"
            && base_parsed
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("github.com"))
        {
            let mut segs = base_parsed
                .path_segments()
                .map(|it| it.filter(|s| !s.is_empty()).collect::<Vec<_>>())
                .unwrap_or_default();
            if segs.len() >= 2 {
                let owner = segs.remove(0);
                let repo_raw = segs.remove(0);
                let repo = repo_raw.strip_suffix(".git").unwrap_or(repo_raw);
                if !valid_github_seg(owner) || !valid_github_seg(repo) {
                    bail!("Invalid GitHub owner or repository name");
                }
                if !valid_github_ref(branch) {
                    bail!("Invalid GitHub branch reference");
                }
                let branch = branch.trim();
                let (not_mod, etag) = self
                    .check_or_fetch_github_head_etag(owner, repo, branch, if_none_match)
                    .await?;
                if not_mod {
                    return Ok(SourceListing::NotModified);
                }

                let profile_urls = self
                    .list_github_dir(owner, repo, profiles_dir, branch, extensions, true)
                    .await?;
                let cf_urls = if let Some(dir) = cf_dir {
                    self.list_github_dir(owner, repo, dir, branch, extensions, false)
                        .await?
                } else {
                    Vec::new()
                };
                let regex_pattern_urls = if cf_dir == Some("custom_formats") {
                    self.list_github_dir(owner, repo, "regex_patterns", branch, extensions, false)
                        .await?
                } else {
                    Vec::new()
                };
                return Ok(SourceListing::Files {
                    allow_github_auth: true,
                    etag,
                    cf_urls,
                    profile_urls,
                    regex_pattern_urls,
                    warnings: Vec::new(),
                });
            }
        }

        // Custom HTTP mirror / local test server: fetch `{base}/manifest.json` (no GitHub token)
        let manifest_url = format!("{base}/manifest.json");
        reject_cloud_metadata_url(&manifest_url)?;
        let safe_manifest_url = redact_url_secrets(&manifest_url);

        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let res = self
            .resilience
            .send_with_retry("quality_sync", || {
                let mut req = client.get(&manifest_url).timeout(SYNC_TIMEOUT);
                if let Some(etag) = if_none_match.map(str::trim).filter(|s| !s.is_empty()) {
                    req = req.header(IF_NONE_MATCH, etag);
                }
                req
            })
            .await
            .with_context(|| format!("Failed to fetch manifest from {safe_manifest_url}"))?;

        if res.status() == StatusCode::NOT_MODIFIED {
            return Ok(SourceListing::NotModified);
        }
        if is_http_redirect(res.status()) {
            bail!("Manifest endpoint {safe_manifest_url} attempted a disallowed redirect");
        }
        if !res.status().is_success() {
            bail!(
                "Manifest endpoint {safe_manifest_url} returned HTTP {}",
                res.status()
            );
        }

        let new_etag = res
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
        let manifest: ManifestIndex =
            serde_json::from_slice(&bytes).context("Invalid manifest.json payload")?;

        let mut base_dir = base_parsed;
        if !base_dir.path().ends_with('/') {
            let p = base_dir.path().to_string();
            base_dir.set_path(&format!("{p}/"));
        }
        let base_path_prefix = base_dir.path().to_string();

        let mut warnings = Vec::new();
        let resolve_entries = |entries: Vec<String>,
                               cap: usize,
                               label: &str,
                               warnings: &mut Vec<String>|
         -> Result<Vec<String>> {
            let total = entries.len();
            let mut out = Vec::with_capacity(total.min(cap));
            for entry in entries.into_iter().take(cap) {
                let trimmed = entry.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let decoded_raw = decode_percent(trimmed);
                if trimmed.contains('\\')
                    || trimmed.contains('\0')
                    || decoded_raw.contains('\\')
                    || decoded_raw.contains('\0')
                {
                    bail!(
                        "Manifest entry '{}' contains disallowed path characters",
                        redact_url_secrets(trimmed)
                    );
                }
                let lower = trimmed.to_ascii_lowercase();
                let resolved_url = if lower.starts_with("http://") || lower.starts_with("https://")
                {
                    Url::parse(trimmed).context("Invalid absolute manifest entry URL")?
                } else {
                    let rel_path = trimmed.trim_start_matches('/');
                    if rel_path
                        .split('/')
                        .any(|seg| !is_safe_manifest_segment(seg))
                    {
                        bail!(
                            "Manifest entry '{}' contains disallowed path traversal",
                            redact_url_secrets(trimmed)
                        );
                    }
                    base_dir
                        .join(rel_path)
                        .context("Invalid relative manifest entry path")?
                };
                if resolved_url
                    .path()
                    .trim_start_matches('/')
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .any(|seg| !is_safe_manifest_segment(seg))
                {
                    bail!(
                        "Manifest entry URL '{}' contains disallowed path segments",
                        redact_url_secrets(resolved_url.as_str())
                    );
                }
                let resolved_str = resolved_url.as_str();
                reject_cloud_metadata_url(resolved_str)?;
                if !same_url_origin(resolved_str, base) {
                    bail!(
                        "Manifest entry URL '{}' violates same-origin policy for '{safe_manifest_url}'",
                        redact_url_secrets(resolved_str)
                    );
                }
                if !resolved_url.path().starts_with(&base_path_prefix) {
                    bail!(
                        "Manifest entry URL '{}' escapes repository base path '{safe_manifest_url}'",
                        redact_url_secrets(resolved_str)
                    );
                }
                out.push(resolved_str.to_string());
            }
            if total > cap {
                warnings.push(format!("Truncated {label} list from {total} to {cap}"));
            }
            Ok(out)
        };

        let cf_urls = if cf_dir.is_some() {
            resolve_entries(
                manifest.custom_formats,
                MAX_CUSTOM_FORMAT_URLS,
                "custom formats",
                &mut warnings,
            )?
        } else {
            Vec::new()
        };
        let profile_urls = resolve_entries(
            manifest.profiles,
            MAX_PROFILE_URLS,
            "profiles",
            &mut warnings,
        )?;
        let regex_pattern_urls = if cf_dir == Some("custom_formats") {
            resolve_entries(
                manifest.regex_patterns,
                MAX_CUSTOM_FORMAT_URLS,
                "regex patterns",
                &mut warnings,
            )?
        } else {
            Vec::new()
        };

        Ok(SourceListing::Files {
            allow_github_auth: false,
            etag: new_etag,
            cf_urls,
            profile_urls,
            regex_pattern_urls,
            warnings,
        })
    }

    pub(super) fn fetch_stream(
        &self,
        urls: Vec<String>,
        allow_github_auth: bool,
    ) -> impl futures::Stream<Item = (String, Result<String>)> + '_ {
        stream::iter(urls)
            .map(move |url| async move {
                let res = self.fetch_text(&url, allow_github_auth).await;
                (url, res)
            })
            .buffered(FETCH_CONCURRENCY)
    }
}

fn is_http_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

pub(super) fn is_github_host(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
    else {
        return false;
    };
    matches!(
        host.as_str(),
        "github.com" | "api.github.com" | "raw.githubusercontent.com"
    )
}

fn valid_github_seg(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn valid_github_ref(branch: &str) -> bool {
    let trimmed = branch.trim();
    !trimmed.is_empty()
        && !trimmed.contains('\\')
        && !trimmed.contains('?')
        && !trimmed.contains('#')
        && !trimmed.contains("..")
        && !trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        && trimmed
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

pub(super) fn is_safe_manifest_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." || seg.chars().any(char::is_control) {
        return false;
    }
    let decoded = decode_percent(seg);
    decoded != "."
        && decoded != ".."
        && !decoded.contains('/')
        && !decoded.contains('\\')
        && !decoded.chars().any(char::is_control)
}

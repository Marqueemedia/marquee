use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures::stream::{self, StreamExt};
use reqwest::StatusCode;
use reqwest::header::IF_NONE_MATCH;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::Url;

use marquee_domain::quality::{
    CANONICAL_QUALITIES, FormatCondition, QualityTierConfig, normalize_external_quality,
};

use crate::http::{
    HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, deserialize_null_default, read_limited_bytes,
    read_limited_text, redact_url_secrets, reject_cloud_metadata_url, same_url_origin,
    validate_base_url,
};
use crate::resilience::HttpResilience;

const SYNC_TIMEOUT: Duration = Duration::from_secs(15);
const FETCH_CONCURRENCY: usize = 8;
const MAX_CUSTOM_FORMAT_URLS: usize = 500;
const MAX_PROFILE_URLS: usize = 200;
const MAX_QUALITY_NESTING_DEPTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogKind {
    Trash,
    Profilarr,
}

impl CatalogKind {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "trash" => Ok(Self::Trash),
            "profilarr" => Ok(Self::Profilarr),
            other => bail!("Unsupported catalog kind '{other}'; expected 'trash' or 'profilarr'"),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trash => "trash",
            Self::Profilarr => "profilarr",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogProfileEntry {
    pub name: String,
    pub slug: String,
    pub download_url: String,
    pub kind: String,
    pub media_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncedCustomFormat {
    pub external_id: String,
    pub name: String,
    pub description: Option<String>,
    pub include_when_renaming: bool,
    pub conditions: Vec<FormatCondition>,
    pub source: String,
    /// Optional TRaSH Guides score-set map (`"default"` / `"sqp-1"` -> score) persisted for
    /// direct-paste profile `formatItems` resolution.
    #[serde(default)]
    pub trash_scores: BTreeMap<String, i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncedQualityProfile {
    pub external_id: String,
    #[serde(default)]
    pub external_slug: Option<String>,
    pub name: String,
    pub media_type: String,
    pub upgrade_allowed: bool,
    pub cutoff_quality: String,
    pub min_format_score: i32,
    pub cutoff_format_score: i32,
    pub min_upgrade_increment: i32,
    pub qualities: Vec<QualityTierConfig>,
    /// Maps `SyncedCustomFormat.external_id -> score` (decoupled from DB primary keys).
    pub format_scores: BTreeMap<String, i32>,
    pub source: String,
    /// Optional TRaSH score set (e.g. `"default"`, `"sqp-1"`) for direct-paste resolution.
    #[serde(default)]
    pub trash_score_set: Option<String>,
    /// Optional TRaSH `formatItems` map (`CF Display Name -> trash_id`) preserved for direct-paste
    /// score resolution against locally synced Custom Formats.
    #[serde(default)]
    pub format_items: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QualitySyncResult {
    pub kind: String,
    pub skipped_not_modified: bool,
    pub etag: Option<String>,
    pub custom_formats: Vec<SyncedCustomFormat>,
    pub profiles: Vec<SyncedQualityProfile>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedRawPayload {
    CustomFormat(SyncedCustomFormat),
    QualityProfile(SyncedQualityProfile),
}

#[derive(Deserialize)]
struct ManifestIndex {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    custom_formats: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    profiles: Vec<String>,
}

#[derive(Deserialize)]
struct GitHubContentEntry {
    name: String,
    download_url: Option<String>,
    #[serde(rename = "type")]
    entry_type: String,
}

#[derive(Deserialize)]
struct GitHubCommitHead {
    sha: Option<String>,
}

// ============================================================================
// Profilarr / Dictionarry YAML Models (deserialized via serde-saphyr)
// ============================================================================

#[derive(Debug, Deserialize)]
struct ProfilarrCustomFormat {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    include_when_renaming: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    conditions: Vec<ProfilarrCondition>,
}

#[derive(Debug, Deserialize)]
struct ProfilarrCondition {
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default = "default_release_title")]
    cond_type: String,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default)]
    regex: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default, alias = "qualityModifier")]
    quality_modifier: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default, alias = "exceptLanguage")]
    except_language: bool,
    #[serde(default, alias = "indexer_flag", alias = "indexerFlag")]
    flag: Option<String>,
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    negate: bool,
    #[serde(default = "default_true")]
    required: bool,
}

fn default_release_title() -> String {
    "release_title".to_string()
}

fn default_true() -> bool {
    true
}

fn default_one() -> i32 {
    1
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ProfilarrCutoff {
    Name(String),
    Obj {
        #[serde(default)]
        name: Option<String>,
        #[serde(default, rename = "id")]
        _id: Option<serde_json::Value>,
    },
}

impl ProfilarrCutoff {
    fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(s) => Some(s.as_str()),
            Self::Obj { name, .. } => name.as_deref(),
        }
        .map(str::trim)
        .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Deserialize)]
struct ProfilarrQualityProfile {
    name: String,
    #[serde(
        alias = "upgradesAllowed",
        alias = "upgrades_allowed",
        default = "default_true"
    )]
    upgrade_allowed: bool,
    #[serde(
        alias = "cutoff",
        alias = "upgrade_until",
        alias = "upgradeUntil",
        default
    )]
    cutoff_quality: Option<ProfilarrCutoff>,
    #[serde(
        alias = "minCustomFormatScore",
        alias = "min_custom_format_score",
        default
    )]
    min_format_score: i32,
    #[serde(
        alias = "upgradeUntilScore",
        alias = "upgrade_until_score",
        default
    )]
    cutoff_format_score: i32,
    #[serde(
        alias = "minScoreIncrement",
        alias = "min_score_increment",
        default = "default_one"
    )]
    min_upgrade_increment: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    qualities: Vec<ProfilarrQualityEntry>,
    #[serde(
        alias = "customFormats",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    custom_formats: Vec<ProfilarrFormatScoreEntry>,
    #[serde(
        alias = "customFormatsRadarr",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    custom_formats_radarr: Vec<ProfilarrFormatScoreEntry>,
    #[serde(
        alias = "customFormatsSonarr",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    custom_formats_sonarr: Vec<ProfilarrFormatScoreEntry>,
}

impl ProfilarrQualityProfile {
    fn effective_custom_formats(&self, is_sonarr: bool) -> Vec<&ProfilarrFormatScoreEntry> {
        let mut out: Vec<&ProfilarrFormatScoreEntry> = self.custom_formats.iter().collect();
        let scoped = if is_sonarr {
            &self.custom_formats_sonarr
        } else {
            &self.custom_formats_radarr
        };
        out.extend(scoped.iter());
        out
    }
}

#[derive(Debug, Deserialize)]
struct ProfilarrQualityEntry {
    name: String,
    #[serde(default = "default_true")]
    allowed: bool,
    #[serde(default)]
    min_mb_per_min: Option<f64>,
    #[serde(default)]
    max_mb_per_min: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    qualities: Vec<ProfilarrQualityEntry>,
}

#[derive(Debug, Deserialize)]
struct ProfilarrFormatScoreEntry {
    name: String,
    score: i32,
}

// ============================================================================
// TRaSH Guides JSON Models
// ============================================================================

#[derive(Debug, Deserialize)]
struct TrashCustomFormat {
    trash_id: String,
    name: String,
    #[serde(rename = "includeCustomFormatWhenRenaming", default)]
    include_when_renaming: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    specifications: Vec<TrashSpecification>,
    #[serde(default)]
    trash_scores: BTreeMap<String, i32>,
}

#[derive(Debug, Deserialize)]
struct TrashSpecification {
    name: String,
    implementation: String,
    #[serde(default)]
    negate: bool,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    fields: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct TrashQualityProfile {
    trash_id: String,
    name: String,
    #[serde(rename = "upgradeAllowed", default = "default_true")]
    upgrade_allowed: bool,
    #[serde(default)]
    cutoff: Option<String>,
    #[serde(rename = "minFormatScore", default)]
    min_format_score: i32,
    #[serde(rename = "cutoffFormatScore", default)]
    cutoff_format_score: i32,
    #[serde(rename = "minUpgradeFormatScore", default = "default_one")]
    min_upgrade_increment: i32,
    #[serde(default)]
    trash_score_set: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    items: Vec<TrashQualityItem>,
    #[serde(rename = "formatItems", default)]
    format_items: BTreeMap<String, String>,
    #[serde(rename = "formatScores", default)]
    format_scores: BTreeMap<String, i32>,
}

#[derive(Debug, Deserialize)]
struct TrashQualityItem {
    name: String,
    #[serde(default)]
    allowed: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    items: Vec<String>,
}

enum SourceListing {
    NotModified,
    Files {
        allow_github_auth: bool,
        etag: Option<String>,
        cf_urls: Vec<String>,
        profile_urls: Vec<String>,
        warnings: Vec<String>,
    },
}

/// Hardened TRaSH Guides (JSON) & Profilarr/Dictionarry (YAML via `serde-saphyr`) sync client.
/// Completely decoupled from DB persistence, redirect-safe, and token-scoped to HTTPS GitHub hosts only.
#[derive(Clone)]
pub struct QualitySyncClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    github_token: Option<SecretString>,
}

impl std::fmt::Debug for QualitySyncClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QualitySyncClient")
            .field("has_github_token", &self.github_token.is_some())
            .finish()
    }
}

impl QualitySyncClient {
    pub fn new(http: HttpClientFactory) -> Self {
        Self {
            http,
            resilience: HttpResilience::new(),
            github_token: None,
        }
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn with_github_token(mut self, token: Option<SecretString>) -> Self {
        self.github_token = token.filter(|t| !t.expose_secret().trim().is_empty());
        self
    }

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

    async fn fetch_text(&self, url: &str, allow_github_auth: bool) -> Result<String> {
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

    async fn check_github_head_etag(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        if_none_match: Option<&str>,
    ) -> Result<(bool, Option<String>)> {
        let Some(prev) = if_none_match.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok((false, None));
        };
        let url = format!("https://api.github.com/repos/{owner}/{repo}/commits/{branch}");
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let res = self
            .resilience
            .send_with_retry("quality_sync", || {
                self.apply_github_auth(
                    client
                        .get(&url)
                        .timeout(SYNC_TIMEOUT)
                        .header(IF_NONE_MATCH, prev)
                        .header("Accept", "application/vnd.github+json"),
                    &url,
                    true,
                )
            })
            .await?;

        if res.status() == StatusCode::NOT_MODIFIED {
            return Ok((true, Some(prev.to_string())));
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
        let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
        let head = serde_json::from_slice::<GitHubCommitHead>(&bytes).ok();
        let sha_etag = head
            .and_then(|h| h.sha)
            .filter(|s| !s.is_empty())
            .map(|s| format!("\"{s}\""));
        Ok((false, sha_etag))
    }

    async fn fetch_github_head_etag(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<Option<String>> {
        let url = format!("https://api.github.com/repos/{owner}/{repo}/commits/{branch}");
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let res = self
            .resilience
            .send_with_retry("quality_sync", || {
                self.apply_github_auth(
                    client
                        .get(&url)
                        .timeout(SYNC_TIMEOUT)
                        .header("Accept", "application/vnd.github+json"),
                    &url,
                    true,
                )
            })
            .await;
        let Ok(res) = res else {
            return Ok(None);
        };
        if !res.status().is_success() {
            return Ok(None);
        }
        let etag_hdr = res
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if etag_hdr.is_some() {
            return Ok(etag_hdr);
        }
        if let Ok(bytes) = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await
            && let Ok(head) = serde_json::from_slice::<GitHubCommitHead>(&bytes)
        {
            return Ok(head.sha.filter(|s| !s.is_empty()).map(|s| format!("\"{s}\"")));
        }
        Ok(None)
    }

    async fn list_github_dir(
        &self,
        owner: &str,
        repo: &str,
        dir: &str,
        branch: &str,
        extensions: &[&str],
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

        if res.status() == StatusCode::NOT_FOUND {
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

    async fn resolve_source_files(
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
                let (not_mod, etag) = if let Some(prev) = if_none_match {
                    self.check_github_head_etag(owner, repo, branch, Some(prev))
                        .await?
                } else {
                    (false, self.fetch_github_head_etag(owner, repo, branch).await?)
                };
                if not_mod {
                    return Ok(SourceListing::NotModified);
                }

                let profile_urls = self
                    .list_github_dir(owner, repo, profiles_dir, branch, extensions)
                    .await?;
                let cf_urls = if let Some(dir) = cf_dir {
                    self.list_github_dir(owner, repo, dir, branch, extensions)
                        .await?
                } else {
                    Vec::new()
                };
                return Ok(SourceListing::Files {
                    allow_github_auth: true,
                    etag,
                    cf_urls,
                    profile_urls,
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

        Ok(SourceListing::Files {
            allow_github_auth: false,
            etag: new_etag,
            cf_urls,
            profile_urls,
            warnings,
        })
    }

    pub async fn list_catalog_profiles(
        &self,
        kind: &str,
        repo_url: &str,
        branch: &str,
        media_type: &str,
    ) -> Result<Vec<CatalogProfileEntry>> {
        let catalog_kind = CatalogKind::parse(kind)?;
        let (profiles_dir, extensions): (String, &[&str]) = match catalog_kind {
            CatalogKind::Profilarr => ("profiles".to_string(), &[".yml", ".yaml"]),
            CatalogKind::Trash => {
                let section = if is_sonarr_media_type(media_type) {
                    "sonarr"
                } else {
                    "radarr"
                };
                (
                    format!("docs/json/{section}/quality-profiles"),
                    &[".json"],
                )
            }
        };

        let SourceListing::Files {
            mut profile_urls, ..
        } = self
            .resolve_source_files(repo_url, branch, None, &profiles_dir, extensions, None)
            .await?
        else {
            return Ok(Vec::new());
        };
        profile_urls.truncate(MAX_PROFILE_URLS);

        let mut entries = Vec::with_capacity(profile_urls.len());
        for url in profile_urls {
            let decoded = url_filename_stem(&url);
            let display_name = decoded
                .replace(['-', '_'], " ")
                .split_whitespace()
                .map(|w| {
                    let mut chars = w.chars();
                    match chars.next() {
                        Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let slug = slugify(&decoded);
            entries.push(CatalogProfileEntry {
                name: display_name,
                slug,
                download_url: url,
                kind: catalog_kind.as_str().to_string(),
                media_type: media_type.to_string(),
            });
        }
        entries.sort_by_key(|a| a.name.to_ascii_lowercase());
        Ok(entries)
    }

    pub async fn fetch_sync_bundle(
        &self,
        kind: &str,
        repo_url: &str,
        branch: &str,
        media_type: &str,
        selected_profile_urls: &[String],
        if_none_match: Option<&str>,
    ) -> Result<QualitySyncResult> {
        let catalog_kind = CatalogKind::parse(kind)?;
        let is_sonarr = is_sonarr_media_type(media_type);
        let (cf_dir, profiles_dir, extensions): (String, String, &[&str]) = match catalog_kind {
            CatalogKind::Profilarr => (
                "custom_formats".to_string(),
                "profiles".to_string(),
                &[".yml", ".yaml"],
            ),
            CatalogKind::Trash => {
                let section = if is_sonarr { "sonarr" } else { "radarr" };
                (
                    format!("docs/json/{section}/cf"),
                    format!("docs/json/{section}/quality-profiles"),
                    &[".json"],
                )
            }
        };

        let listing = self
            .resolve_source_files(
                repo_url,
                branch,
                Some(&cf_dir),
                &profiles_dir,
                extensions,
                if_none_match,
            )
            .await?;

        let SourceListing::Files {
            allow_github_auth,
            mut etag,
            mut cf_urls,
            profile_urls,
            mut warnings,
        } = listing
        else {
            return Ok(QualitySyncResult {
                kind: catalog_kind.as_str().to_string(),
                skipped_not_modified: true,
                etag: if_none_match.map(str::to_string),
                custom_formats: Vec::new(),
                profiles: Vec::new(),
                warnings: Vec::new(),
            });
        };

        let selected_exact: BTreeSet<&str> = selected_profile_urls
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        let selected_slugs: BTreeSet<String> = selected_exact
            .iter()
            .map(|s| slugify(s))
            .filter(|s| !s.is_empty())
            .collect();
        let mut target_profile_urls: Vec<String> = if selected_exact.is_empty() {
            profile_urls
        } else {
            profile_urls
                .into_iter()
                .filter(|u| {
                    selected_exact.contains(u.as_str())
                        || selected_slugs.contains(&slug_from_url(u, ""))
                })
                .collect()
        };

        if cf_urls.len() > MAX_CUSTOM_FORMAT_URLS {
            warnings.push(format!(
                "Truncated custom formats list from {} to {MAX_CUSTOM_FORMAT_URLS}",
                cf_urls.len()
            ));
            cf_urls.truncate(MAX_CUSTOM_FORMAT_URLS);
        }
        if target_profile_urls.len() > MAX_PROFILE_URLS {
            warnings.push(format!(
                "Truncated profiles list from {} to {MAX_PROFILE_URLS}",
                target_profile_urls.len()
            ));
            target_profile_urls.truncate(MAX_PROFILE_URLS);
        }

        // When explicit profiles were requested and 0 matched, avoid downloading up to 500 unused CFs.
        if !selected_exact.is_empty() && target_profile_urls.is_empty() {
            return Ok(QualitySyncResult {
                kind: catalog_kind.as_str().to_string(),
                skipped_not_modified: false,
                etag,
                custom_formats: Vec::new(),
                profiles: Vec::new(),
                warnings,
            });
        }

        let mut total_attempted = 0usize;
        let mut fetch_failures = 0usize;

        total_attempted += target_profile_urls.len();
        let (custom_formats, profiles) = match catalog_kind {
            CatalogKind::Profilarr => {
                let mut parsed_profiles = Vec::new();
                let mut needed_cf_names = BTreeSet::new();
                let mut prof_stream = self.fetch_stream(target_profile_urls, allow_github_auth);
                while let Some((url, res)) = prof_stream.next().await {
                    let safe_url = redact_url_secrets(&url);
                    match res {
                        Err(err) => {
                            fetch_failures += 1;
                            warnings.push(format!("Failed fetching Profilarr profile {safe_url}: {err}"));
                        }
                        Ok(txt) => {
                            match serde_saphyr::from_str::<ProfilarrQualityProfile>(&txt) {
                                Ok(prof) => {
                                    for cf in prof.effective_custom_formats(is_sonarr) {
                                        needed_cf_names.insert(cf.name.to_ascii_lowercase());
                                    }
                                    parsed_profiles.push((url, prof));
                                }
                                Err(err) => warnings.push(format!(
                                    "Skipped invalid Profilarr profile {safe_url}: {err}"
                                )),
                            }
                            drop(txt);
                        }
                    }
                }

                let mut custom_formats = Vec::new();
                let mut name_to_ext_id = BTreeMap::new();
                if selected_exact.is_empty() || !parsed_profiles.is_empty() {
                    total_attempted += cf_urls.len();
                    let mut cf_stream = self.fetch_stream(cf_urls, allow_github_auth);
                    while let Some((url, res)) = cf_stream.next().await {
                        let safe_url = redact_url_secrets(&url);
                        match res {
                            Err(err) => {
                                fetch_failures += 1;
                                warnings.push(format!("Failed fetching Profilarr CF {safe_url}: {err}"));
                            }
                            Ok(txt) => {
                                match serde_saphyr::from_str::<ProfilarrCustomFormat>(&txt) {
                                    Ok(cf) => {
                                        let lower = cf.name.to_ascii_lowercase();
                                        if selected_exact.is_empty() || needed_cf_names.contains(&lower) {
                                            let slug = slug_from_url(&url, &cf.name);
                                            let external_id = format!("profilarr:{slug}");
                                            match convert_profilarr_cf(&cf, &external_id) {
                                                Ok(converted) => {
                                                    name_to_ext_id.insert(lower, external_id);
                                                    custom_formats.push(converted);
                                                }
                                                Err(reason) => warnings.push(reason),
                                            }
                                        }
                                    }
                                    Err(err) => warnings.push(format!(
                                        "Skipped invalid Profilarr CF {safe_url}: {err}"
                                    )),
                                }
                                drop(txt);
                            }
                        }
                    }
                }

                let profiles = parsed_profiles
                    .into_iter()
                    .map(|(url, prof)| {
                        let slug = slug_from_url(&url, &prof.name);
                        let external_id = format!("profilarr:{slug}");
                        convert_profilarr_profile(
                            &prof,
                            media_type,
                            is_sonarr,
                            &external_id,
                            Some(slug),
                            &name_to_ext_id,
                        )
                    })
                    .collect();

                (custom_formats, profiles)
            }
            CatalogKind::Trash => {
                let mut parsed_profiles = Vec::new();
                let mut needed_trash_ids = BTreeSet::new();
                let mut needed_cf_names = BTreeSet::new();
                let mut prof_stream = self.fetch_stream(target_profile_urls, allow_github_auth);
                while let Some((url, res)) = prof_stream.next().await {
                    let safe_url = redact_url_secrets(&url);
                    match res {
                        Err(err) => {
                            fetch_failures += 1;
                            warnings.push(format!("Failed fetching TRaSH profile {safe_url}: {err}"));
                        }
                        Ok(txt) => {
                            match serde_json::from_str::<TrashQualityProfile>(&txt) {
                                Ok(prof) => {
                                    for (cf_name, tid) in &prof.format_items {
                                        needed_trash_ids.insert(tid.clone());
                                        needed_cf_names.insert(cf_name.to_ascii_lowercase());
                                    }
                                    for cf_name in prof.format_scores.keys() {
                                        needed_cf_names.insert(cf_name.to_ascii_lowercase());
                                    }
                                    parsed_profiles.push((url, prof));
                                }
                                Err(err) => warnings.push(format!(
                                    "Skipped invalid TRaSH profile {safe_url}: {err}"
                                )),
                            }
                            drop(txt);
                        }
                    }
                }

                let mut custom_formats = Vec::new();
                let mut trash_id_to_ext_id = BTreeMap::new();
                let mut name_to_ext_id = BTreeMap::new();
                let mut cf_trash_scores: BTreeMap<String, BTreeMap<String, i32>> = BTreeMap::new();

                if selected_exact.is_empty() || !parsed_profiles.is_empty() {
                    total_attempted += cf_urls.len();
                    let mut cf_stream = self.fetch_stream(cf_urls, allow_github_auth);
                    while let Some((url, res)) = cf_stream.next().await {
                        let safe_url = redact_url_secrets(&url);
                        match res {
                            Err(err) => {
                                fetch_failures += 1;
                                warnings.push(format!("Failed fetching TRaSH CF {safe_url}: {err}"));
                            }
                            Ok(txt) => {
                                match serde_json::from_str::<TrashCustomFormat>(&txt) {
                                    Ok(cf) => {
                                        let lower = cf.name.to_ascii_lowercase();
                                        if selected_exact.is_empty()
                                            || needed_trash_ids.contains(&cf.trash_id)
                                            || needed_cf_names.contains(&lower)
                                        {
                                            match convert_trash_cf(&cf, is_sonarr) {
                                                Ok(converted) => {
                                                    if !cf.trash_scores.is_empty() {
                                                        cf_trash_scores.insert(
                                                            converted.external_id.clone(),
                                                            cf.trash_scores,
                                                        );
                                                    }
                                                    trash_id_to_ext_id.insert(
                                                        cf.trash_id.clone(),
                                                        converted.external_id.clone(),
                                                    );
                                                    name_to_ext_id.insert(lower, converted.external_id.clone());
                                                    custom_formats.push(converted);
                                                }
                                                Err(reason) => warnings.push(reason),
                                            }
                                        }
                                    }
                                    Err(err) => warnings.push(format!(
                                        "Skipped invalid TRaSH CF {safe_url}: {err}"
                                    )),
                                }
                                drop(txt);
                            }
                        }
                    }
                }

                let profiles = parsed_profiles
                    .into_iter()
                    .map(|(url, prof)| {
                        let slug = slug_from_url(&url, &prof.name);
                        convert_trash_profile(
                            &prof,
                            media_type,
                            Some(slug),
                            &trash_id_to_ext_id,
                            &name_to_ext_id,
                            &cf_trash_scores,
                        )
                    })
                    .collect();

                (custom_formats, profiles)
            }
        };

        if total_attempted > 0 && fetch_failures == total_attempted {
            bail!(
                "All {} quality sync file requests failed ({})",
                total_attempted,
                warnings.join("; ")
            );
        }
        if fetch_failures > 0 {
            etag = None;
        }

        Ok(QualitySyncResult {
            kind: catalog_kind.as_str().to_string(),
            skipped_not_modified: false,
            etag,
            custom_formats,
            profiles,
            warnings,
        })
    }

    fn fetch_stream(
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

    /// Parse a pasted Profilarr YAML or TRaSH JSON payload purely without database access.
    pub fn parse_raw_payload(
        kind: &str,
        media_type: &str,
        payload: &str,
    ) -> Result<ParsedRawPayload> {
        let is_sonarr = is_sonarr_media_type(media_type);
        match CatalogKind::parse(kind)? {
            CatalogKind::Profilarr => {
                if let Ok(cf) = serde_saphyr::from_str::<ProfilarrCustomFormat>(payload)
                    && !cf.conditions.is_empty()
                {
                    let slug = slugify(&cf.name);
                    let ext_id = format!("profilarr:{slug}");
                    let converted = convert_profilarr_cf(&cf, &ext_id).map_err(anyhow::Error::msg)?;
                    return Ok(ParsedRawPayload::CustomFormat(converted));
                }
                if let Ok(prof) = serde_saphyr::from_str::<ProfilarrQualityProfile>(payload)
                    && (!prof.qualities.is_empty()
                        || prof.cutoff_quality.is_some()
                        || !prof.effective_custom_formats(is_sonarr).is_empty())
                {
                    let slug = slugify(&prof.name);
                    let ext_id = format!("profilarr:{slug}");
                    return Ok(ParsedRawPayload::QualityProfile(convert_profilarr_profile(
                        &prof,
                        media_type,
                        is_sonarr,
                        &ext_id,
                        Some(slug),
                        &BTreeMap::new(),
                    )));
                }
                bail!(
                    "Could not parse payload as a Profilarr Custom Format or Quality Profile YAML"
                );
            }
            CatalogKind::Trash => {
                if let Ok(cf) = serde_json::from_str::<TrashCustomFormat>(payload)
                    && !cf.specifications.is_empty()
                {
                    let converted = convert_trash_cf(&cf, is_sonarr).map_err(anyhow::Error::msg)?;
                    return Ok(ParsedRawPayload::CustomFormat(converted));
                }
                if let Ok(prof) = serde_json::from_str::<TrashQualityProfile>(payload)
                    && (!prof.items.is_empty()
                        || prof.cutoff.is_some()
                        || !prof.format_items.is_empty()
                        || !prof.format_scores.is_empty())
                {
                    let slug = slugify(&prof.name);
                    return Ok(ParsedRawPayload::QualityProfile(convert_trash_profile(
                        &prof,
                        media_type,
                        (!slug.is_empty()).then_some(slug),
                        &BTreeMap::new(),
                        &BTreeMap::new(),
                        &BTreeMap::new(),
                    )));
                }
                bail!("Could not parse payload as a TRaSH Guides Custom Format or Quality Profile JSON");
            }
        }
    }
}

fn is_sonarr_media_type(media_type: &str) -> bool {
    matches!(
        media_type.trim().to_ascii_lowercase().as_str(),
        "tv" | "series" | "anime"
    )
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

fn is_github_host(raw_url: &str) -> bool {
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

fn map_profilarr_source(raw: &str) -> (&'static str, String) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bluray" | "blu-ray" => ("source", "BluRay".to_string()),
        "bluray_raw" | "blurayraw" | "remux" => ("quality_modifier", "REMUX".to_string()),
        "webdl" | "web_dl" | "web-dl" | "web" => ("source", "WEB-?DL".to_string()),
        "webrip" | "web_rip" | "web-rip" => ("source", "WEBRip".to_string()),
        "hdtv" | "tv" | "television" => ("source", "HDTV".to_string()),
        "television_raw" | "televisionraw" | "raw_hd" | "rawhd" => {
            ("quality_modifier", "Raw-?HD".to_string())
        }
        "dvd" => ("source", "DVD".to_string()),
        "cam" => ("source", "CAM".to_string()),
        "telesync" => ("source", "TELESYNC".to_string()),
        "telecine" => ("release_title", r"\b(?:TELECINE|TC)\b".to_string()),
        "workprint" => ("release_title", r"\b(?:WORKPRINT|WP)\b".to_string()),
        other => ("source", other.to_string()),
    }
}

fn map_profilarr_quality_modifier(raw: &str) -> (&'static str, String) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "remux" => ("quality_modifier", "REMUX".to_string()),
        "brdisk" | "br-disk" | "br_disk" => ("quality_modifier", "BR-?DISK".to_string()),
        "rawhd" | "raw-hd" | "raw_hd" => ("quality_modifier", "RAW-?HD".to_string()),
        "regional" => ("quality_modifier", "REGIONAL".to_string()),
        "screener" => (
            "release_title",
            r"\b(?:SCREENER|SCR|DVDSCR|BDSCR)\b".to_string(),
        ),
        other => ("quality_modifier", other.to_string()),
    }
}

fn convert_profilarr_cf(
    cf: &ProfilarrCustomFormat,
    external_id: &str,
) -> std::result::Result<SyncedCustomFormat, String> {
    let mut conditions = Vec::with_capacity(cf.conditions.len());
    for c in &cf.conditions {
        let fallback_pat = c
            .pattern
            .as_deref()
            .or(c.regex.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let type_lower = c.cond_type.trim().to_ascii_lowercase();
        let resolved: Option<(String, String, bool)> = match type_lower.as_str() {
            "size" => {
                let min = c.min.filter(|&v| v.is_finite() && v >= 0.0);
                let max = c.max.filter(|&v| v.is_finite() && v >= 0.0);
                if min.is_some() || max.is_some() {
                    let min_v = min.unwrap_or(0.0);
                    let pat = match max {
                        Some(max_v) if max_v > 0.0 && max_v >= min_v => format!("{min_v}..{max_v}"),
                        _ => format!("{min_v}.."),
                    };
                    Some(("size".to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("size".to_string(), p.to_string(), c.negate))
                }
            }
            "source" => {
                if let Some(src) = c.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let (ct, pat) = map_profilarr_source(src);
                    Some((ct.to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("source".to_string(), p.to_string(), c.negate))
                }
            }
            "resolution" => {
                if let Some(res) = c
                    .resolution
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let pat = if res.bytes().all(|b| b.is_ascii_digit()) {
                        format!("{res}p")
                    } else {
                        res.to_string()
                    };
                    Some(("resolution".to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("resolution".to_string(), p.to_string(), c.negate))
                }
            }
            "quality_modifier" => {
                if let Some(qm) = c
                    .quality_modifier
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let (ct, pat) = map_profilarr_quality_modifier(qm);
                    Some((ct.to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("quality_modifier".to_string(), p.to_string(), c.negate))
                }
            }
            "language" => {
                let lang = c
                    .language
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or(fallback_pat);
                lang.map(|p| ("language".to_string(), p.to_string(), c.negate ^ c.except_language))
            }
            "indexer_flag" => {
                let fl = c
                    .flag
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or(fallback_pat);
                fl.map(|p| ("indexer_flag".to_string(), p.to_string(), c.negate))
            }
            _ => fallback_pat.map(|p| (c.cond_type.clone(), p.to_string(), c.negate)),
        };

        let Some((condition_type, pattern, negate)) = resolved else {
            if c.required {
                return Err(format!(
                    "Skipped Profilarr CF '{}': required condition '{}' has no pattern",
                    cf.name, c.name
                ));
            }
            continue;
        };
        conditions.push(FormatCondition {
            name: if c.name.trim().is_empty() {
                condition_type.clone()
            } else {
                c.name.clone()
            },
            condition_type,
            pattern,
            negate,
            required: c.required,
        });
    }

    Ok(SyncedCustomFormat {
        external_id: external_id.to_string(),
        name: cf.name.clone(),
        description: cf.description.clone(),
        include_when_renaming: cf.include_when_renaming,
        conditions,
        source: "profilarr".to_string(),
        trash_scores: BTreeMap::new(),
    })
}

fn convert_trash_cf(
    cf: &TrashCustomFormat,
    is_sonarr: bool,
) -> std::result::Result<SyncedCustomFormat, String> {
    let mut conditions = Vec::with_capacity(cf.specifications.len());
    for spec in &cf.specifications {
        if spec.implementation.eq_ignore_ascii_case("SizeSpecification") {
            let min = spec
                .fields
                .get("min")
                .and_then(|v| v.as_f64())
                .filter(|&v| v.is_finite() && v >= 0.0);
            let max = spec
                .fields
                .get("max")
                .and_then(|v| v.as_f64())
                .filter(|&v| v.is_finite() && v >= 0.0);
            if min.is_some() || max.is_some() {
                let min_v = min.unwrap_or(0.0);
                let pattern = match max {
                    Some(max_v) if max_v > 0.0 && max_v >= min_v => format!("{min_v}..{max_v}"),
                    _ => format!("{min_v}.."),
                };
                conditions.push(FormatCondition {
                    name: spec.name.clone(),
                    condition_type: "size".to_string(),
                    pattern,
                    negate: spec.negate,
                    required: spec.required,
                });
                continue;
            }
        }

        let mapped = match spec.fields.get("value") {
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => Some((
                map_trash_implementation(&spec.implementation).to_string(),
                s.clone(),
            )),
            Some(serde_json::Value::Number(n)) => {
                resolve_trash_numeric_spec(&spec.implementation, n, is_sonarr)
            }
            _ => None,
        };

        let Some((condition_type, pattern)) = mapped else {
            if spec.required {
                return Err(format!(
                    "Skipped TRaSH CF '{}': required specification '{}' could not be mapped",
                    cf.name, spec.name
                ));
            }
            continue;
        };

        let except_lang = if spec
            .implementation
            .eq_ignore_ascii_case("LanguageSpecification")
        {
            spec.fields
                .get("exceptLanguage")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        } else {
            false
        };

        conditions.push(FormatCondition {
            name: spec.name.clone(),
            condition_type,
            pattern,
            negate: spec.negate ^ except_lang,
            required: spec.required,
        });
    }

    Ok(SyncedCustomFormat {
        external_id: format!("trash:{}", cf.trash_id),
        name: cf.name.clone(),
        description: Some(format!("Synced from TRaSH Guides ({})", cf.trash_id)),
        include_when_renaming: cf.include_when_renaming,
        conditions,
        source: "trash".to_string(),
        trash_scores: cf.trash_scores.clone(),
    })
}

fn merge_tier_entry(
    order: &mut Vec<String>,
    allowed_map: &mut BTreeMap<String, QualityTierConfig>,
    canon: String,
    allowed: bool,
    min_mb_per_min: Option<f64>,
    max_mb_per_min: Option<f64>,
    group: Option<String>,
) {
    if let Some(existing) = allowed_map.get_mut(&canon) {
        let was_allowed = existing.allowed;
        existing.allowed |= allowed;
        if allowed && !was_allowed {
            if min_mb_per_min.is_some() {
                existing.min_mb_per_min = min_mb_per_min;
            }
            if max_mb_per_min.is_some() {
                existing.max_mb_per_min = max_mb_per_min;
            }
            if group.is_some() {
                existing.group = group;
            }
        } else {
            if existing.min_mb_per_min.is_none() {
                existing.min_mb_per_min = min_mb_per_min;
            }
            if existing.max_mb_per_min.is_none() {
                existing.max_mb_per_min = max_mb_per_min;
            }
            if existing.group.is_none() {
                existing.group = group;
            }
        }
    } else {
        order.push(canon.clone());
        allowed_map.insert(
            canon.clone(),
            QualityTierConfig {
                name: canon,
                allowed,
                min_mb_per_min,
                max_mb_per_min,
                group,
            },
        );
    }
}

fn convert_profilarr_profile(
    prof: &ProfilarrQualityProfile,
    media_type: &str,
    is_sonarr: bool,
    external_id: &str,
    external_slug: Option<String>,
    name_to_ext_id: &BTreeMap<String, String>,
) -> SyncedQualityProfile {
    let mut order = Vec::new();
    let mut allowed_map: BTreeMap<String, QualityTierConfig> = BTreeMap::new();
    let mut group_to_best: BTreeMap<String, String> = BTreeMap::new();

    fn collect_profilarr_qualities(
        entries: &[ProfilarrQualityEntry],
        parent_allowed: bool,
        parent_group: Option<&str>,
        depth: usize,
        order: &mut Vec<String>,
        out: &mut BTreeMap<String, QualityTierConfig>,
        group_to_best: &mut BTreeMap<String, String>,
    ) {
        if depth >= MAX_QUALITY_NESTING_DEPTH {
            return;
        }
        for q in entries {
            let effective_allowed = parent_allowed && q.allowed;
            if q.qualities.is_empty() {
                if let Some(canon) = normalize_external_quality(&q.name) {
                    if effective_allowed && let Some(grp) = parent_group {
                        let key = grp.to_ascii_lowercase();
                        let new_rank = CANONICAL_QUALITIES
                            .iter()
                            .position(|c| c.eq_ignore_ascii_case(&canon))
                            .unwrap_or(usize::MAX);
                        let replace = group_to_best.get(&key).is_none_or(|prev| {
                            let prev_rank = CANONICAL_QUALITIES
                                .iter()
                                .position(|c| c.eq_ignore_ascii_case(prev))
                                .unwrap_or(usize::MAX);
                            new_rank < prev_rank
                        });
                        if replace {
                            group_to_best.insert(key, canon.clone());
                        }
                    }
                    let (sanitized_min, sanitized_max) =
                        sanitize_mb_per_min_bounds(q.min_mb_per_min, q.max_mb_per_min);
                    merge_tier_entry(
                        order,
                        out,
                        canon,
                        effective_allowed,
                        sanitized_min,
                        sanitized_max,
                        parent_group.map(str::to_string),
                    );
                }
            } else {
                let grp_name = q.name.trim();
                let next_group = if grp_name.is_empty() {
                    parent_group
                } else {
                    Some(grp_name)
                };
                collect_profilarr_qualities(
                    &q.qualities,
                    effective_allowed,
                    next_group,
                    depth + 1,
                    order,
                    out,
                    group_to_best,
                );
            }
        }
    }

    collect_profilarr_qualities(
        &prof.qualities,
        true,
        None,
        0,
        &mut order,
        &mut allowed_map,
        &mut group_to_best,
    );

    let tiers = build_ordered_tiers(&order, &allowed_map);
    let cutoff = prof
        .cutoff_quality
        .as_ref()
        .and_then(ProfilarrCutoff::as_name)
        .and_then(|c| {
            group_to_best
                .get(&c.trim().to_ascii_lowercase())
                .cloned()
                .or_else(|| normalize_external_quality(c))
        })
        .or_else(|| tiers.iter().find(|t| t.allowed).map(|t| t.name.clone()))
        .unwrap_or_else(|| "Bluray-1080p".to_string());

    let mut format_scores = BTreeMap::new();
    for entry in prof.effective_custom_formats(is_sonarr) {
        let lower = entry.name.to_ascii_lowercase();
        let key = name_to_ext_id
            .get(&lower)
            .cloned()
            .unwrap_or_else(|| format!("profilarr:{}", slugify(&entry.name)));
        format_scores.insert(key, entry.score);
    }

    SyncedQualityProfile {
        external_id: external_id.to_string(),
        external_slug,
        name: prof.name.clone(),
        media_type: media_type.to_string(),
        upgrade_allowed: prof.upgrade_allowed,
        cutoff_quality: cutoff,
        min_format_score: prof.min_format_score,
        cutoff_format_score: prof.cutoff_format_score,
        min_upgrade_increment: prof.min_upgrade_increment.max(1),
        qualities: tiers,
        format_scores,
        source: "profilarr".to_string(),
        trash_score_set: None,
        format_items: BTreeMap::new(),
    }
}

fn convert_trash_profile(
    prof: &TrashQualityProfile,
    media_type: &str,
    external_slug: Option<String>,
    trash_id_to_ext_id: &BTreeMap<String, String>,
    name_to_ext_id: &BTreeMap<String, String>,
    cf_trash_scores: &BTreeMap<String, BTreeMap<String, i32>>,
) -> SyncedQualityProfile {
    let mut order = Vec::new();
    let mut allowed_map: BTreeMap<String, QualityTierConfig> = BTreeMap::new();
    let mut group_to_best: BTreeMap<String, String> = BTreeMap::new();

    for item in &prof.items {
        if item.items.is_empty() {
            if let Some(canon) = normalize_external_quality(&item.name) {
                merge_tier_entry(
                    &mut order,
                    &mut allowed_map,
                    canon,
                    item.allowed,
                    None,
                    None,
                    None,
                );
            }
        } else {
            let group_name = item.name.trim();
            let group_opt = (!group_name.is_empty()).then(|| group_name.to_string());
            let mut best_in_group: Option<(usize, String)> = None;
            for sub in &item.items {
                if let Some(canon) = normalize_external_quality(sub) {
                    if item.allowed {
                        let rank = CANONICAL_QUALITIES
                            .iter()
                            .position(|c| c.eq_ignore_ascii_case(&canon))
                            .unwrap_or(usize::MAX);
                        if best_in_group.as_ref().is_none_or(|(r, _)| rank < *r) {
                            best_in_group = Some((rank, canon.clone()));
                        }
                    }
                    merge_tier_entry(
                        &mut order,
                        &mut allowed_map,
                        canon,
                        item.allowed,
                        None,
                        None,
                        group_opt.clone(),
                    );
                }
            }
            if let (Some(g), Some((_, best))) = (group_opt, best_in_group) {
                group_to_best.insert(g.to_ascii_lowercase(), best);
            }
        }
    }

    let tiers = build_ordered_tiers(&order, &allowed_map);
    let cutoff = prof
        .cutoff
        .as_deref()
        .and_then(|c| {
            group_to_best
                .get(&c.trim().to_ascii_lowercase())
                .cloned()
                .or_else(|| normalize_external_quality(c))
        })
        .or_else(|| tiers.iter().find(|t| t.allowed).map(|t| t.name.clone()))
        .unwrap_or_else(|| "Bluray-1080p".to_string());

    let mut format_scores = BTreeMap::new();
    // Populate default scores from `formatItems` + CF `trash_scores` first, then layer explicit
    // `profile.formatScores` overrides on top so partial overrides don't drop the remaining items.
    if !prof.format_items.is_empty() {
        let score_set = prof
            .trash_score_set
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        for (cf_name, tid) in &prof.format_items {
            let key = trash_id_to_ext_id
                .get(tid)
                .cloned()
                .unwrap_or_else(|| format!("trash:{tid}"));
            let scores_map = cf_trash_scores.get(&key).or_else(|| {
                name_to_ext_id
                    .get(&cf_name.to_ascii_lowercase())
                    .and_then(|k| cf_trash_scores.get(k))
            });
            if let Some(map) = scores_map
                && let Some(&score) = map.get(score_set).or_else(|| map.get("default"))
            {
                format_scores.insert(key, score);
            }
        }
    }
    for (cf_name, score) in &prof.format_scores {
        if let Some(tid) = prof.format_items.get(cf_name) {
            let key = trash_id_to_ext_id
                .get(tid)
                .cloned()
                .unwrap_or_else(|| format!("trash:{tid}"));
            format_scores.insert(key, *score);
            continue;
        }
        let lower = cf_name.to_ascii_lowercase();
        let key = name_to_ext_id
            .get(&lower)
            .cloned()
            .unwrap_or_else(|| format!("trash:{}", slugify(cf_name)));
        format_scores.insert(key, *score);
    }

    SyncedQualityProfile {
        external_id: format!("trash:{}", prof.trash_id),
        external_slug,
        name: prof.name.clone(),
        media_type: media_type.to_string(),
        upgrade_allowed: prof.upgrade_allowed,
        cutoff_quality: cutoff,
        min_format_score: prof.min_format_score,
        cutoff_format_score: prof.cutoff_format_score,
        min_upgrade_increment: prof.min_upgrade_increment.max(1),
        qualities: tiers,
        format_scores,
        source: "trash".to_string(),
        trash_score_set: prof.trash_score_set.clone(),
        format_items: prof.format_items.clone(),
    }
}

fn build_ordered_tiers(
    order: &[String],
    map: &BTreeMap<String, QualityTierConfig>,
) -> Vec<QualityTierConfig> {
    let mut tiers = Vec::with_capacity(CANONICAL_QUALITIES.len());
    let mut seen = BTreeSet::new();

    for name in order {
        if let Some(cfg) = map.get(name)
            && seen.insert(cfg.name.to_ascii_lowercase())
        {
            tiers.push(cfg.clone());
        }
    }

    for &q in CANONICAL_QUALITIES {
        if seen.insert(q.to_ascii_lowercase()) {
            tiers.push(
                map.get(q).cloned().unwrap_or_else(|| QualityTierConfig {
                    name: q.to_string(),
                    allowed: false,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                }),
            );
        }
    }
    tiers
}

pub fn map_trash_implementation(impl_name: &str) -> &'static str {
    match impl_name {
        "ReleaseGroupSpecification" => "release_group",
        "ResolutionSpecification" => "resolution",
        "SourceSpecification" => "source",
        "QualityModifierSpecification" => "quality_modifier",
        "EditionSpecification" => "edition",
        "LanguageSpecification" => "language",
        "IndexerFlagSpecification" => "indexer_flag",
        "SizeSpecification" => "size",
        _ => "release_title",
    }
}

/// Maps Radarr or Sonarr v3 numeric specification field values to canonical regex patterns.
///
/// Radarr and Sonarr use different integer enums for `SourceSpecification`.
pub fn map_arr_numeric_field(
    impl_name: &str,
    n: &serde_json::Number,
    is_sonarr: bool,
) -> Option<String> {
    let v = n.as_i64()?;
    match impl_name {
        "ResolutionSpecification" => Some(format!("{v}p")),
        "SourceSpecification" => {
            if is_sonarr {
                match v {
                    1 => Some("HDTV".to_string()),
                    2 => Some("Raw-?HD".to_string()),
                    3 => Some("WEB-?DL".to_string()),
                    4 => Some("WEBRip".to_string()),
                    5 => Some("DVD".to_string()),
                    6 => Some("BluRay".to_string()),
                    7 => Some("REMUX".to_string()),
                    _ => None,
                }
            } else {
                match v {
                    1 => Some("CAM".to_string()),
                    2 => Some("TELESYNC".to_string()),
                    3 => Some("TELECINE".to_string()),
                    4 => Some("WORKPRINT".to_string()),
                    5 => Some("DVD".to_string()),
                    6 => Some("HDTV".to_string()),
                    7 => Some("WEB-?DL".to_string()),
                    8 => Some("WEBRip".to_string()),
                    9 => Some("BluRay".to_string()),
                    _ => None,
                }
            }
        }
        "QualityModifierSpecification" => match v {
            1 => Some("REGIONAL".to_string()),
            2 => Some("SCREENER".to_string()),
            3 => Some("RAW-?HD".to_string()),
            4 => Some("BR-?DISK".to_string()),
            5 => Some("REMUX".to_string()),
            _ => None,
        },
        "LanguageSpecification" => match v {
            -2 => Some("Original".to_string()),
            -1 => Some("Any".to_string()),
            0 => Some("Unknown".to_string()),
            1 => Some("English".to_string()),
            2 => Some("French".to_string()),
            3 => Some("Spanish".to_string()),
            4 => Some("German".to_string()),
            5 => Some("Italian".to_string()),
            6 => Some("Danish".to_string()),
            7 => Some("Dutch".to_string()),
            8 => Some("Japanese".to_string()),
            9 => Some("Icelandic".to_string()),
            10 => Some("Chinese".to_string()),
            11 => Some("Russian".to_string()),
            12 => Some("Polish".to_string()),
            13 => Some("Vietnamese".to_string()),
            14 => Some("Swedish".to_string()),
            15 => Some("Norwegian".to_string()),
            16 => Some("Finnish".to_string()),
            17 => Some("Turkish".to_string()),
            18 => Some("Portuguese".to_string()),
            19 => Some("Flemish".to_string()),
            20 => Some("Greek".to_string()),
            21 => Some("Korean".to_string()),
            22 => Some("Hungarian".to_string()),
            23 => Some("Hebrew".to_string()),
            24 => Some("Lithuanian".to_string()),
            25 => Some("Czech".to_string()),
            // IDs >= 26 diverge between Sonarr v4 and Radarr v5 Language enums
            _ if is_sonarr => match v {
                26 => Some("Arabic".to_string()),
                27 => Some("Hindi".to_string()),
                28 => Some("Bulgarian".to_string()),
                29 => Some("Malayalam".to_string()),
                30 => Some("Ukrainian".to_string()),
                31 => Some("Slovak".to_string()),
                32 => Some("Thai".to_string()),
                33 => Some("Portuguese".to_string()), // Portuguese (Brazil)
                34 => Some("Spanish".to_string()),    // Spanish (Latino)
                35 => Some("Romanian".to_string()),
                36 => Some("Latvian".to_string()),
                37 => Some("Persian".to_string()),
                38 => Some("Catalan".to_string()),
                39 => Some("Croatian".to_string()),
                40 => Some("Serbian".to_string()),
                41 => Some("Bosnian".to_string()),
                42 => Some("Estonian".to_string()),
                43 => Some("Tamil".to_string()),
                44 => Some("Indonesian".to_string()),
                45 => Some("Telugu".to_string()),
                46 => Some("Macedonian".to_string()),
                47 => Some("Slovenian".to_string()),
                48 => Some("Bengali".to_string()),
                49 => Some("Kannada".to_string()),
                50 => Some("Albanian".to_string()),
                51 => Some("Afrikaans".to_string()),
                _ => None,
            },
            _ => match v {
                26 => Some("Hindi".to_string()),
                27 => Some("Romanian".to_string()),
                28 => Some("Thai".to_string()),
                29 => Some("Bulgarian".to_string()),
                30 => Some("Portuguese".to_string()), // Portuguese (Brazil)
                31 => Some("Arabic".to_string()),
                32 => Some("Ukrainian".to_string()),
                33 => Some("Persian".to_string()),
                34 => Some("Bengali".to_string()),
                35 => Some("Slovak".to_string()),
                36 => Some("Latvian".to_string()),
                37 => Some("Spanish".to_string()), // Spanish (Latino)
                38 => Some("Catalan".to_string()),
                39 => Some("Croatian".to_string()),
                40 => Some("Serbian".to_string()),
                41 => Some("Bosnian".to_string()),
                42 => Some("Estonian".to_string()),
                43 => Some("Tamil".to_string()),
                44 => Some("Indonesian".to_string()),
                45 => Some("Macedonian".to_string()),
                46 => Some("Slovenian".to_string()),
                47 => Some("Malayalam".to_string()),
                48 => Some("Kannada".to_string()),
                49 => Some("Albanian".to_string()),
                50 => Some("Afrikaans".to_string()),
                51 => Some("Telugu".to_string()),
                52 => Some("Marathi".to_string()),
                53 => Some("Punjabi".to_string()),
                54 => Some("Gujarati".to_string()),
                55 => Some("Sinhala".to_string()),
                _ => None,
            },
        },
        "IndexerFlagSpecification" => match v {
            1 => Some("G_Freeleech".to_string()),
            2 => Some("G_Halfleech".to_string()),
            4 => Some("G_DoubleUpload".to_string()),
            8 => Some("PTP_Golden".to_string()),
            16 => Some("PTP_Approved".to_string()),
            32 => Some("G_Internal".to_string()),
            64 => Some("G_Scene".to_string()),
            128 => Some("G_Freeleech75".to_string()),
            256 => Some("G_Freeleech25".to_string()),
            512 => Some("G_Nuked".to_string()),
            _ => Some(v.to_string()),
        },
        _ => Some(v.to_string()),
    }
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

fn is_safe_manifest_segment(seg: &str) -> bool {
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

fn sanitize_mb_per_min_bounds(min: Option<f64>, max: Option<f64>) -> (Option<f64>, Option<f64>) {
    let clean_min = min.filter(|&v| v.is_finite() && v >= 0.0);
    let mut clean_max = max.filter(|&v| v.is_finite() && v >= 0.0);
    if let (Some(mn), Some(mx)) = (clean_min, clean_max)
        && mx < mn
    {
        clean_max = None;
    }
    (clean_min, clean_max)
}

fn resolve_trash_numeric_spec(
    impl_name: &str,
    n: &serde_json::Number,
    is_sonarr: bool,
) -> Option<(String, String)> {
    let v = n.as_i64()?;
    if impl_name == "SourceSpecification" {
        if is_sonarr && matches!(v, 2 | 7) {
            return map_arr_numeric_field(impl_name, n, is_sonarr)
                .map(|pat| ("quality_modifier".to_string(), pat));
        }
        if !is_sonarr {
            match v {
                3 => return Some(("release_title".to_string(), r"\b(?:TELECINE|TC)\b".to_string())),
                4 => return Some(("release_title".to_string(), r"\b(?:WORKPRINT|WP)\b".to_string())),
                _ => {}
            }
        }
    } else if impl_name == "QualityModifierSpecification" && v == 2 {
        return Some((
            "release_title".to_string(),
            r"\b(?:SCREENER|SCR|DVDSCR|BDSCR)\b".to_string(),
        ));
    }
    map_arr_numeric_field(impl_name, n, is_sonarr)
        .map(|pat| (map_trash_implementation(impl_name).to_string(), pat))
}

fn decode_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn url_filename_stem(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let raw_file = without_query.rsplit('/').next().unwrap_or("item");
    let stem = raw_file
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(raw_file);
    decode_percent(stem)
}

/// Extract a stable slug from a URL filename stem using `rsplit_once('.')` and `%XX` decoding.
pub fn slug_from_url(url: &str, fallback_name: &str) -> String {
    let stem = url_filename_stem(url);
    let slug = slugify(&stem);
    if slug.is_empty() {
        slugify(fallback_name)
    } else {
        slug
    }
}

pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = true;
    for c in input.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_host_rejects_embedded_credentials_and_http() {
        assert!(is_github_host("https://api.github.com/repos/a/b"));
        assert!(is_github_host("https://raw.githubusercontent.com/a/b/main/x.json"));
        assert!(!is_github_host("http://api.github.com/repos/a/b"));
        assert!(!is_github_host("https://user:pass@api.github.com/repos/a/b"));
        assert!(!is_github_host("https://evil.example.com/repos/a/b"));
    }

    #[test]
    fn manifest_segment_rejects_traversal_and_control_chars() {
        assert!(is_safe_manifest_segment("profile-1.yml"));
        assert!(!is_safe_manifest_segment(".."));
        assert!(!is_safe_manifest_segment("%2e%2e"));
        assert!(!is_safe_manifest_segment("bad\nfile.yml"));
        assert!(!is_safe_manifest_segment("bad%0afile.yml"));
    }

    #[test]
    fn trash_language_except_language_xors_negate_and_maps_radarr_sonarr_tables() {
        let not_english_json = r#"{
            "trash_id": "lang-not-en",
            "name": "Language: Not English",
            "trash_scores": { "default": -10000 },
            "specifications": [
                {
                    "name": "Not English Language",
                    "implementation": "LanguageSpecification",
                    "negate": false,
                    "required": true,
                    "fields": { "value": 1, "exceptLanguage": true }
                },
                {
                    "name": "Double Negated",
                    "implementation": "LanguageSpecification",
                    "negate": true,
                    "required": false,
                    "fields": { "value": 2, "exceptLanguage": true }
                }
            ]
        }"#;
        let ParsedRawPayload::CustomFormat(cf) =
            QualitySyncClient::parse_raw_payload("trash", "movie", not_english_json).unwrap()
        else {
            panic!("expected CustomFormat");
        };
        assert_eq!(cf.conditions[0].condition_type, "language");
        assert_eq!(cf.conditions[0].pattern, "English");
        assert!(cf.conditions[0].negate, "exceptLanguage=true with negate=false must negate");
        assert!(
            !cf.conditions[1].negate,
            "exceptLanguage=true with negate=true must XOR to false"
        );
        assert_eq!(cf.trash_scores.get("default"), Some(&-10000));

        // Radarr vs Sonarr numeric language mapping table
        assert_eq!(
            map_arr_numeric_field("LanguageSpecification", &serde_json::Number::from(13), false),
            Some("Vietnamese".to_string())
        );
        assert_eq!(
            map_arr_numeric_field("LanguageSpecification", &serde_json::Number::from(20), false),
            Some("Greek".to_string())
        );
        assert_eq!(
            map_arr_numeric_field("LanguageSpecification", &serde_json::Number::from(27), false),
            Some("Romanian".to_string())
        );
        assert_eq!(
            map_arr_numeric_field("LanguageSpecification", &serde_json::Number::from(27), true),
            Some("Hindi".to_string())
        );
        assert_eq!(
            map_arr_numeric_field("LanguageSpecification", &serde_json::Number::from(35), true),
            Some("Romanian".to_string())
        );
        assert_eq!(
            map_arr_numeric_field("LanguageSpecification", &serde_json::Number::from(44), false),
            Some("Indonesian".to_string())
        );
    }

    #[test]
    fn real_dictionarry_profilarr_yaml_cf_and_profile_parse_faithfully() {
        let cf_yaml = r#"
name: 2160p Remux Freeleech
description: Real Dictionarry-Hub typed conditions fixture
include_when_renaming: false
conditions:
  - name: 2160p
    type: resolution
    resolution: 2160p
    negate: false
    required: true
  - name: BluRay
    type: source
    source: bluray
    negate: false
    required: true
  - name: Remux
    type: quality_modifier
    quality_modifier: remux
    negate: false
    required: true
  - name: Not French
    type: language
    language: French
    exceptLanguage: true
    negate: false
    required: true
  - name: Freeleech
    type: indexer_flag
    flag: G_Freeleech
    negate: false
    required: false
  - name: Size Bounds
    type: size
    min: 20
    max: 120
    negate: false
    required: false
"#;
        let ParsedRawPayload::CustomFormat(cf) =
            QualitySyncClient::parse_raw_payload("profilarr", "movie", cf_yaml).unwrap()
        else {
            panic!("expected CustomFormat");
        };
        assert_eq!(cf.conditions.len(), 6);
        assert_eq!(cf.conditions[0].condition_type, "resolution");
        assert_eq!(cf.conditions[0].pattern, "2160p");
        assert_eq!(cf.conditions[1].condition_type, "source");
        assert_eq!(cf.conditions[1].pattern, "BluRay");
        assert_eq!(cf.conditions[2].condition_type, "quality_modifier");
        assert_eq!(cf.conditions[2].pattern, "REMUX");
        assert_eq!(cf.conditions[3].condition_type, "language");
        assert_eq!(cf.conditions[3].pattern, "French");
        assert!(cf.conditions[3].negate);
        assert_eq!(cf.conditions[4].condition_type, "indexer_flag");
        assert_eq!(cf.conditions[4].pattern, "G_Freeleech");
        assert_eq!(cf.conditions[5].condition_type, "size");
        assert_eq!(cf.conditions[5].pattern, "20..120");

        let prof_yaml = r#"
name: 1080p Balanced
upgrades_allowed: true
min_custom_format_score: -500
upgrade_until_score: 2500
min_score_increment: 10
upgrade_until:
  id: 7
  name: Bluray-1080p
qualities:
  - id: 7
    name: Bluray-1080p
    allowed: true
  - id: -1
    name: WEB 1080p
    allowed: true
    qualities:
      - id: 3
        name: WEBDL-1080p
      - id: 12
        name: WEBRip-1080p
custom_formats:
  - name: Shared HDR
    score: 500
custom_formats_radarr:
  - name: IMAX Enhanced
    score: 800
custom_formats_sonarr:
  - name: Season Pack
    score: 600
"#;
        let ParsedRawPayload::QualityProfile(movie_prof) =
            QualitySyncClient::parse_raw_payload("profilarr", "movie", prof_yaml).unwrap()
        else {
            panic!("expected QualityProfile");
        };
        assert!(movie_prof.upgrade_allowed);
        assert_eq!(movie_prof.cutoff_quality, "Bluray-1080p");
        assert_eq!(movie_prof.min_format_score, -500);
        assert_eq!(movie_prof.cutoff_format_score, 2500);
        assert_eq!(movie_prof.min_upgrade_increment, 10);
        assert_eq!(
            movie_prof.format_scores.get("profilarr:shared-hdr"),
            Some(&500)
        );
        assert_eq!(
            movie_prof.format_scores.get("profilarr:imax-enhanced"),
            Some(&800)
        );
        assert!(!movie_prof.format_scores.contains_key("profilarr:season-pack"));

        let ParsedRawPayload::QualityProfile(tv_prof) =
            QualitySyncClient::parse_raw_payload("profilarr", "series", prof_yaml).unwrap()
        else {
            panic!("expected QualityProfile");
        };
        assert_eq!(
            tv_prof.format_scores.get("profilarr:season-pack"),
            Some(&600)
        );
        assert!(!tv_prof.format_scores.contains_key("profilarr:imax-enhanced"));
    }
}

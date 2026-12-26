//! MDBList REST API public and wire DTOs, error types, and target parser.
//!
//! Owns `MdbListApiError`, `MdbListTestOutcome`, `MdbListUserInfo`, `MdbListSummary`,
//! `MdbListTarget`, `MdbListItemsPage`, `MdbListItem`, `parse_mdblist_target`, and wire DTOs.
//! Does *not* own HTTP transport (`mdblist::mod`) or import-list provider adaptation
//! (`lists/mdblist.rs`). Global ratings sync DTOs were retired when MDBList moved to lists-only.

use std::fmt;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use url::Url;
use utoipa::ToSchema;

use marquee_domain::MediaType;

use crate::metadata::deserialize_null_default;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdbListApiErrorKind {
    Unauthorized,
    RateLimited,
    NotFound,
    Http(u16),
}

#[derive(Debug, Clone)]
pub struct MdbListApiError {
    pub kind: MdbListApiErrorKind,
    pub message: String,
}

impl fmt::Display for MdbListApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MdbListApiError {}

impl MdbListApiError {
    pub fn is_unauthorized(&self) -> bool {
        self.kind == MdbListApiErrorKind::Unauthorized
    }

    pub fn is_rate_limited(&self) -> bool {
        self.kind == MdbListApiErrorKind::RateLimited
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MdbListTestOutcome {
    pub ok: bool,
    pub latency_ms: u64,
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub is_supporter: bool,
    pub api_requests_limit: Option<i64>,
    pub api_requests_used: Option<i64>,
    pub api_requests_remaining: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MdbListUserInfo {
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub is_supporter: bool,
    pub api_requests_limit: Option<i64>,
    pub api_requests_used: Option<i64>,
}

impl MdbListUserInfo {
    pub fn remaining_requests(&self) -> Option<i64> {
        match (self.api_requests_limit, self.api_requests_used) {
            (Some(limit), Some(used)) => Some((limit - used).max(0)),
            (Some(limit), None) => Some(limit.max(0)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MdbListSummary {
    pub id: i64,
    pub name: String,
    pub slug: Option<String>,
    pub user_name: Option<String>,
    pub description: Option<String>,
    pub item_count: Option<i32>,
    pub media_type: Option<String>,
    pub dynamic: bool,
    pub is_private: bool,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MdbListTarget {
    ListId(i64),
    UserSlug { username: String, slug: String },
}

/// A single paginated page of items returned by MDBList list/watchlist endpoints.
///
/// Tracks `raw_count` (items returned by the upstream API *before* dropping entries with
/// unsupported media types or missing external IDs) so callers advance `offset` accurately
/// and never terminate pagination early on filtered pages.
#[derive(Debug, Clone)]
pub struct MdbListItemsPage {
    pub items: Vec<MdbListItem>,
    pub raw_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MdbListItem {
    pub rank: i32,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub overview: Option<String>,
    pub score: Option<f64>,
}

fn validate_path_segment(raw: &str, field: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains(['/', '\\'])
        || trimmed.chars().any(char::is_control)
    {
        bail!("Invalid MDBList {field} segment");
    }
    Ok(trimmed.to_string())
}

/// Parse an MDBList target from a numeric ID (`"12345"`), `"username/slug"`, or full URL
/// (`"https://mdblist.com/lists/username/slug"` or `"https://mdblist.com/lists/12345"`).
pub fn parse_mdblist_target(raw: &str) -> Result<MdbListTarget> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("MDBList target cannot be empty");
    }

    if let Ok(id) = trimmed.parse::<i64>() {
        if id <= 0 {
            bail!("MDBList list ID must be a positive integer");
        }
        return Ok(MdbListTarget::ListId(id));
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let parsed = Url::parse(trimmed).context("Invalid MDBList URL")?;
        let segments: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|seg| !seg.is_empty()).collect())
            .unwrap_or_default();
        // Accept /lists/{id}, /lists/{username}/{slug}, /lists/{username}/{slug}/json
        let rest = match segments.as_slice() {
            ["lists", tail @ ..] => tail,
            _ => bail!(
                "MDBList URL must look like https://mdblist.com/lists/<username>/<slug> or /lists/<id>"
            ),
        };
        if rest.len() == 1
            && let Ok(id) = rest[0].parse::<i64>()
            && id > 0
        {
            return Ok(MdbListTarget::ListId(id));
        }
        if rest.len() >= 2 {
            let username = validate_path_segment(rest[0], "username")?;
            let slug = validate_path_segment(rest[1], "slug")?;
            return Ok(MdbListTarget::UserSlug { username, slug });
        }
        bail!(
            "MDBList URL must look like https://mdblist.com/lists/<username>/<slug> or /lists/<id>"
        );
    }

    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 2 {
        let username = validate_path_segment(parts[0], "username")?;
        let slug = validate_path_segment(parts[1], "slug")?;
        return Ok(MdbListTarget::UserSlug { username, slug });
    }

    bail!(
        "Invalid MDBList target '{trimmed}'; expected list ID, 'username/slug', or mdblist.com/lists/... URL"
    );
}

#[derive(Debug, Deserialize)]
pub(super) struct RawUserResponse {
    #[serde(default)]
    pub(super) user_id: Option<i64>,
    #[serde(default)]
    pub(super) username: Option<String>,
    #[serde(default)]
    pub(super) patron_status: Option<String>,
    #[serde(default)]
    pub(super) is_supporter: Option<bool>,
    #[serde(default)]
    pub(super) api_requests: Option<i64>,
    #[serde(default)]
    pub(super) api_requests_count: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawListSummary {
    pub(super) id: i64,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) slug: Option<String>,
    #[serde(default)]
    pub(super) user_name: Option<String>,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) items: Option<i32>,
    #[serde(default)]
    pub(super) mediatype: Option<String>,
    #[serde(default)]
    pub(super) dynamic: Option<bool>,
    #[serde(default)]
    pub(super) private: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawListItem {
    #[serde(default)]
    pub(super) id: Option<i32>,
    #[serde(default)]
    pub(super) tmdb_id: Option<i32>,
    #[serde(default)]
    pub(super) tmdbid: Option<i32>,
    #[serde(default)]
    pub(super) imdb_id: Option<String>,
    #[serde(default)]
    pub(super) imdbid: Option<String>,
    #[serde(default)]
    pub(super) tvdb_id: Option<i32>,
    #[serde(default)]
    pub(super) tvdbid: Option<i32>,
    #[serde(default)]
    pub(super) rank: Option<i32>,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) release_year: Option<i32>,
    #[serde(default)]
    pub(super) year: Option<i32>,
    #[serde(default)]
    pub(super) mediatype: Option<String>,
    #[serde(default)]
    pub(super) media_type: Option<String>,
    #[serde(default)]
    pub(super) poster: Option<String>,
    #[serde(default)]
    pub(super) overview: Option<String>,
    #[serde(default)]
    pub(super) score: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawSplitListItemsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) movies: Vec<RawListItem>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) shows: Vec<RawListItem>,
}

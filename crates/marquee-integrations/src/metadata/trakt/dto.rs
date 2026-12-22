//! Public Trakt v2 API DTOs, error types, OAuth token/device-code structs, and wire parsers.
//!
//! Owns strongly-typed Trakt data structures and zeroizing secret wrappers (`TraktOAuthToken`,
//! `TraktDeviceCode`). Does *not* perform HTTP requests (`trakt::mod`, `trakt::oauth`, `trakt::feeds`).
//! Invariant: sensitive OAuth tokens and device codes implement `Drop` with `zeroize()` and
//! redacted `Debug`.

use std::fmt;

use chrono::{DateTime, Utc};
use marquee_domain::MediaType;
use secrecy::zeroize::Zeroize;
use serde::{Deserialize, Serialize};
use url::Url;
use utoipa::ToSchema;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraktApiErrorKind {
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited,
    Http(u16),
}

#[derive(Debug, Clone)]
pub struct TraktApiError {
    pub kind: TraktApiErrorKind,
    pub message: String,
}

impl fmt::Display for TraktApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TraktApiError {}

impl TraktApiError {
    pub fn is_unauthorized(&self) -> bool {
        self.kind == TraktApiErrorKind::Unauthorized
    }

    pub fn is_rate_limited(&self) -> bool {
        self.kind == TraktApiErrorKind::RateLimited
    }
}

/// Encrypted-at-rest OAuth token bundle returned by Trakt Device Code & Refresh flows.
#[derive(Clone, Serialize, Deserialize)]
pub struct TraktOAuthToken {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub created_at: i64,
}

impl Drop for TraktOAuthToken {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

impl fmt::Debug for TraktOAuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraktOAuthToken")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl TraktOAuthToken {
    /// Returns the UTC timestamp at which the access token expires.
    pub fn expires_at(&self) -> DateTime<Utc> {
        let secs = self.created_at.saturating_add(self.expires_in.max(0));
        DateTime::<Utc>::from_timestamp(secs, 0).unwrap_or_else(Utc::now)
    }

    /// Returns `true` when the access token is expired or within `leeway_secs` of expiring.
    pub fn needs_refresh(&self, leeway_secs: i64) -> bool {
        let now = Utc::now().timestamp();
        let exp = self.created_at.saturating_add(self.expires_in.max(0));
        now.saturating_add(leeway_secs.max(0)) >= exp
    }
}

/// Response from `POST /oauth/device/code`.
/// `device_code` is a bearer-equivalent OAuth secret and must never be returned to browsers
/// or printed in debug logs.
#[derive(Clone, Serialize, Deserialize)]
pub struct TraktDeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl Drop for TraktDeviceCode {
    fn drop(&mut self) {
        self.device_code.zeroize();
    }
}

impl fmt::Debug for TraktDeviceCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraktDeviceCode")
            .field("device_code", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("verification_url", &self.verification_url)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// Outcome of polling `POST /oauth/device/token`.
#[derive(Debug, Clone)]
pub enum TraktDevicePollResult {
    Authorized(TraktOAuthToken),
    Pending,
    SlowDown,
    Expired,
    Denied,
    AlreadyUsed,
    NotFound,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TraktTestOutcome {
    pub ok: bool,
    pub latency_ms: u64,
    pub has_client_secret: bool,
    pub username: Option<String>,
    pub vip: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktUserProfile {
    pub username: String,
    pub slug: String,
    pub name: Option<String>,
    pub vip: bool,
    pub private: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TraktLastActivities {
    pub movies_watchlisted_at: Option<String>,
    pub shows_watchlisted_at: Option<String>,
}

impl TraktLastActivities {
    pub fn watchlist_watermark(&self) -> String {
        format!(
            "m:{}|s:{}",
            self.movies_watchlisted_at.as_deref().unwrap_or(""),
            self.shows_watchlisted_at.as_deref().unwrap_or("")
        )
    }
}

/// Provider-agnostic summary of a Trakt list (for Browse My Lists / Trending / Popular pickers).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TraktListSummary {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub username: String,
    pub description: Option<String>,
    pub item_count: Option<i32>,
    pub is_private: bool,
    pub likes: Option<i64>,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TraktMediaKind {
    Movie,
    Show,
}

impl TraktMediaKind {
    pub(super) fn path_segment(self) -> &'static str {
        match self {
            Self::Movie => "movies",
            Self::Show => "shows",
        }
    }

    pub(super) fn to_domain(self) -> MediaType {
        match self {
            Self::Movie => MediaType::Movie,
            Self::Show => MediaType::Series,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TraktChartType {
    Trending,
    Popular,
    Anticipated,
    Boxoffice,
    Watched,
    Collected,
    Favorited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum TraktPeriod {
    #[default]
    Weekly,
    Monthly,
    Yearly,
    All,
}

impl TraktPeriod {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
            Self::Yearly => "yearly",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TraktUserFeed {
    Watchlist,
    Watched,
    Collection,
    Recommendations,
}

/// Optional Trakt v2 query filters (matching Sonarr v5 / Radarr Trakt list filters).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TraktQueryFilters {
    pub genres: Option<String>,
    pub years: Option<String>,
    pub rating: Option<String>,
    pub languages: Option<String>,
    pub certifications: Option<String>,
}

impl TraktQueryFilters {
    pub(super) fn apply_to_url(&self, url: &mut Url) {
        let mut pairs = url.query_pairs_mut();
        if let Some(v) = clean_csv(&self.genres) {
            pairs.append_pair("genres", &v);
        }
        if let Some(v) = clean_trimmed(&self.years) {
            pairs.append_pair("years", &v);
        }
        if let Some(v) = normalize_rating_filter(&self.rating) {
            pairs.append_pair("ratings", &v);
        }
        if let Some(v) = clean_csv(&self.languages) {
            pairs.append_pair("languages", &v);
        }
        if let Some(v) = clean_csv(&self.certifications) {
            pairs.append_pair("certifications", &v);
        }
    }
}

fn clean_trimmed(val: &Option<String>) -> Option<String> {
    val.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn clean_csv(val: &Option<String>) -> Option<String> {
    let raw = val.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let parts: Vec<String> = raw
        .split(',')
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(","))
}

/// Accepts either a single minimum integer (`"70"` → `"70-100"`) or a range (`"70-95"`).
fn normalize_rating_filter(val: &Option<String>) -> Option<String> {
    let raw = val.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(min_score) = raw.parse::<u32>() {
        let clamped = min_score.min(100);
        return Some(format!("{clamped}-100"));
    }
    Some(raw.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktItem {
    pub rank: i32,
    pub media_type: MediaType,
    pub trakt_id: Option<i64>,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    /// Trakt rating scaled to 0..100 for uniform comparison with `ImportList.min_rating`.
    pub score: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct TraktItemsPage {
    pub items: Vec<TraktItem>,
    pub raw_count: usize,
    pub page_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTraktListTarget {
    pub username: String,
    pub list_slug: String,
}

/// Parses a Trakt custom list URL (`https://trakt.tv/users/{user}/lists/{slug}`),

#[derive(Deserialize)]
pub(super) struct RawDeviceCode {
    pub(super) device_code: String,
    pub(super) user_code: String,
    pub(super) verification_url: String,
    #[serde(default = "default_device_expires")]
    pub(super) expires_in: u64,
    #[serde(default = "default_device_interval")]
    pub(super) interval: u64,
}

fn default_device_expires() -> u64 {
    600
}
fn default_device_interval() -> u64 {
    5
}

#[derive(Deserialize)]
pub(super) struct RawOAuthToken {
    access_token: String,
    refresh_token: String,
    #[serde(default = "default_token_expires")]
    expires_in: i64,
    #[serde(default)]
    created_at: Option<i64>,
}

fn default_token_expires() -> i64 {
    86_400
}

impl RawOAuthToken {
    pub(super) fn into_token(self) -> TraktOAuthToken {
        TraktOAuthToken {
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            expires_in: self.expires_in.max(60),
            created_at: self.created_at.unwrap_or_else(|| Utc::now().timestamp()),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct RawUserSettings {
    pub(super) user: RawUserObj,
}

#[derive(Deserialize)]
pub(super) struct RawUserObj {
    pub(super) username: String,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) vip: bool,
    #[serde(default)]
    pub(super) private: bool,
    #[serde(default)]
    pub(super) ids: RawUserIds,
}

#[derive(Default, Deserialize)]
pub(super) struct RawUserIds {
    #[serde(default)]
    pub(super) slug: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct RawLastActivities {
    #[serde(default)]
    pub(super) movies: Option<RawActivitySection>,
    #[serde(default)]
    pub(super) shows: Option<RawActivitySection>,
}

#[derive(Deserialize)]
pub(super) struct RawActivitySection {
    #[serde(default)]
    pub(super) watchlisted_at: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct RawPublicListWrapper {
    pub(super) list: RawTraktList,
}

#[derive(Deserialize)]
pub(super) struct RawTraktList {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    privacy: Option<String>,
    #[serde(default)]
    item_count: Option<i32>,
    #[serde(default)]
    likes: Option<i64>,
    ids: RawTraktListIds,
    #[serde(default)]
    user: Option<RawUserObj>,
}

#[derive(Deserialize)]
pub(super) struct RawTraktListIds {
    trakt: i64,
    #[serde(default)]
    pub(super) slug: Option<String>,
}

impl RawTraktList {
    pub(super) fn into_summary(self) -> Option<TraktListSummary> {
        let slug = self
            .ids
            .slug
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.ids.trakt.to_string());
        let username = self
            .user
            .as_ref()
            .and_then(|u| {
                u.ids
                    .slug
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        let name = u.username.trim();
                        (!name.is_empty()).then(|| name.to_string())
                    })
            })
            .unwrap_or_else(|| "me".to_string());
        let is_private = matches!(
            self.privacy.as_deref(),
            Some("private" | "friends" | "link")
        );
        let url = format!("https://trakt.tv/users/{username}/lists/{slug}");
        Some(TraktListSummary {
            id: self.ids.trakt,
            name: self.name,
            slug,
            username,
            description: self.description.filter(|s| !s.trim().is_empty()),
            item_count: self.item_count,
            is_private,
            likes: self.likes,
            url,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct RawChartWrapper {
    #[serde(default)]
    pub(super) movie: Option<RawTraktMedia>,
    #[serde(default)]
    pub(super) show: Option<RawTraktMedia>,
}

#[derive(Deserialize)]
pub(super) struct RawListEntry {
    #[serde(default)]
    pub(super) rank: Option<i32>,
    #[serde(rename = "type", default)]
    pub(super) entry_type: Option<String>,
    #[serde(default)]
    pub(super) movie: Option<RawTraktMedia>,
    #[serde(default)]
    pub(super) show: Option<RawTraktMedia>,
}

#[derive(Deserialize)]
pub(super) struct RawTraktMedia {
    title: String,
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    ids: RawTraktIds,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    rating: Option<f64>,
}

#[derive(Default, Deserialize)]
pub(super) struct RawTraktIds {
    #[serde(default)]
    trakt: Option<i64>,
    #[serde(default)]
    imdb: Option<String>,
    #[serde(default)]
    tmdb: Option<i32>,
    #[serde(default)]
    tvdb: Option<i32>,
}

impl RawTraktMedia {
    pub(super) fn into_item(self, rank: i32, media_type: MediaType) -> Option<TraktItem> {
        let title = self.title.trim().to_string();
        if title.is_empty() {
            return None;
        }
        let tmdb_id = self.ids.tmdb.filter(|&v| v > 0);
        let tvdb_id = self.ids.tvdb.filter(|&v| v > 0);
        let imdb_id = self
            .ids
            .imdb
            .as_deref()
            .map(str::trim)
            .filter(|s| s.starts_with("tt") && s.len() > 2)
            .map(ToString::to_string);
        if tmdb_id.is_none() && imdb_id.is_none() && tvdb_id.is_none() {
            return None;
        }
        // Trakt ratings are 0.0..=10.0; scale to 0..=100 for ImportList.min_rating parity.
        let score = self
            .rating
            .filter(|r| r.is_finite() && *r > 0.0)
            .map(|r| (r * 10.0).clamp(0.0, 100.0));
        Some(TraktItem {
            rank,
            media_type,
            trakt_id: self.ids.trakt,
            tmdb_id,
            imdb_id,
            tvdb_id,
            title,
            year: self.year,
            overview: self.overview.filter(|s| !s.trim().is_empty()),
            score,
        })
    }
}


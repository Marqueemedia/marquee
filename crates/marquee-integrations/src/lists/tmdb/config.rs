//! TMDB import list configuration types and URL/target validation helpers.
//!
//! Owns [`TmdbImportConfig`], [`TmdbImportListKind`], [`TmdbMediaScope`], [`TmdbPersonRole`],
//! and [`parse_tmdb_numeric_target`]. Does *not* perform HTTP calls (`tmdb::mod`).
//! Invariant: all config structs enforce `#[serde(deny_unknown_fields)]` and reject non-TMDB hosts.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use url::Url;
use utoipa::ToSchema;

use marquee_domain::MediaType;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum TmdbImportListKind {
    List,
    #[default]
    Popular,
    Upcoming,
    TopRated,
    NowPlaying,
    OnTheAir,
    AiringToday,
    Company,
    Person,
    Keyword,
    UserWatchlist,
    UserFavorites,
    UserRated,
    UserList,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum TmdbMediaScope {
    #[default]
    All,
    Movie,
    Tv,
}

impl TmdbMediaScope {
    pub(super) fn to_media_types(self) -> Vec<MediaType> {
        match self {
            Self::All => vec![MediaType::Movie, MediaType::Series],
            Self::Movie => vec![MediaType::Movie],
            Self::Tv => vec![MediaType::Series],
        }
    }

    pub(super) fn matches(self, media_type: MediaType) -> bool {
        match self {
            Self::All => true,
            Self::Movie => media_type == MediaType::Movie,
            Self::Tv => matches!(media_type, MediaType::Series | MediaType::Anime),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum TmdbPersonRole {
    #[default]
    All,
    Cast,
    Crew,
}

impl TmdbPersonRole {
    pub(super) fn matches(self, credit_type: &str) -> bool {
        match self {
            Self::All => true,
            Self::Cast => credit_type.eq_ignore_ascii_case("cast"),
            Self::Crew => credit_type.eq_ignore_ascii_case("crew"),
        }
    }
}

/// Provider-specific configuration stored in `import_lists.config_json` for TMDB lists & charts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TmdbImportConfig {
    #[serde(default)]
    pub list_kind: TmdbImportListKind,
    #[serde(default)]
    pub media_scope: TmdbMediaScope,
    #[serde(default)]
    pub list_id: Option<i64>,
    #[serde(default)]
    pub company_id: Option<i64>,
    #[serde(default)]
    pub person_id: Option<i32>,
    #[serde(default)]
    pub person_role: TmdbPersonRole,
    #[serde(default)]
    pub keyword_id: Option<i64>,
    /// Optional pasted `https://www.themoviedb.org/{list|company|person|keyword}/<id>` URL.
    #[serde(default)]
    pub url: Option<String>,
    /// TMDB v4 account ID (populated by Sign in with TMDB; required for `user_*` list kinds).
    #[serde(default)]
    pub account_id: Option<String>,
    /// Maximum items to pull from TMDB per sync (defaults to 100, clamped `1..=500`).
    #[serde(default = "default_tmdb_limit")]
    pub limit: u32,
}

fn default_tmdb_limit() -> u32 {
    100
}

impl Default for TmdbImportConfig {
    fn default() -> Self {
        Self {
            list_kind: TmdbImportListKind::Popular,
            media_scope: TmdbMediaScope::All,
            list_id: None,
            company_id: None,
            person_id: None,
            person_role: TmdbPersonRole::All,
            keyword_id: None,
            url: None,
            account_id: None,
            limit: default_tmdb_limit(),
        }
    }
}

/// Parses a numeric TMDB ID from either a raw ID/slug (`"8256478-scifi"`) or an official
/// `https://www.themoviedb.org/{expected_segment}/{id}[-slug]` URL.
pub fn parse_tmdb_numeric_target(raw: &str, expected_segment: &str) -> Result<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("TMDB {expected_segment} ID or URL is required");
    }
    if let Some(id) = parse_leading_id_token(trimmed) {
        return Ok(id);
    }
    let parsed = Url::parse(trimmed)
        .with_context(|| format!("Invalid TMDB {expected_segment} ID or URL"))?;
    let host = parsed
        .host_str()
        .context("TMDB URL is missing a host")?
        .trim_end_matches('.');
    if !host.eq_ignore_ascii_case("themoviedb.org")
        && !host.eq_ignore_ascii_case("www.themoviedb.org")
    {
        bail!("TMDB URL must point to themoviedb.org");
    }
    let segs: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() < 2 || !segs[0].eq_ignore_ascii_case(expected_segment) {
        bail!("Expected a TMDB URL like https://www.themoviedb.org/{expected_segment}/<id>");
    }
    parse_leading_id_token(segs[1])
        .with_context(|| format!("Could not parse numeric TMDB {expected_segment} ID from URL"))
}

fn parse_leading_id_token(token: &str) -> Option<i64> {
    let head = token.split('-').next().unwrap_or("");
    if head.is_empty() || !head.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    head.parse::<i64>().ok().filter(|&id| id > 0)
}

impl TmdbImportConfig {
    pub fn resolve_list_id(&self) -> Result<i64> {
        if let Some(id) = self.list_id
            && id > 0
        {
            return Ok(id);
        }
        if let Some(raw) = self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return parse_tmdb_numeric_target(raw, "list");
        }
        bail!("TMDB public list requires list_id or a themoviedb.org/list/<id> URL");
    }

    pub fn resolve_company_id(&self) -> Result<i64> {
        if let Some(id) = self.company_id
            && id > 0
        {
            return Ok(id);
        }
        if let Some(raw) = self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return parse_tmdb_numeric_target(raw, "company");
        }
        bail!("TMDB company list requires company_id or a themoviedb.org/company/<id> URL");
    }

    pub fn resolve_person_id(&self) -> Result<i32> {
        if let Some(id) = self.person_id
            && id > 0
        {
            return Ok(id);
        }
        if let Some(raw) = self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let id = parse_tmdb_numeric_target(raw, "person")?;
            return i32::try_from(id).context("TMDB person_id out of range");
        }
        bail!("TMDB person list requires person_id or a themoviedb.org/person/<id> URL");
    }

    pub fn resolve_keyword_id(&self) -> Result<i64> {
        if let Some(id) = self.keyword_id
            && id > 0
        {
            return Ok(id);
        }
        if let Some(raw) = self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return parse_tmdb_numeric_target(raw, "keyword");
        }
        bail!("TMDB keyword list requires keyword_id or a themoviedb.org/keyword/<id> URL");
    }

    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("TMDB import list limit must be at least 1");
        }
        match self.list_kind {
            TmdbImportListKind::List | TmdbImportListKind::UserList => {
                let _ = self.resolve_list_id()?;
            }
            TmdbImportListKind::UserWatchlist
            | TmdbImportListKind::UserFavorites
            | TmdbImportListKind::UserRated => {}
            TmdbImportListKind::Company => {
                let _ = self.resolve_company_id()?;
            }
            TmdbImportListKind::Person => {
                let _ = self.resolve_person_id()?;
            }
            TmdbImportListKind::Keyword => {
                let _ = self.resolve_keyword_id()?;
            }
            TmdbImportListKind::Upcoming | TmdbImportListKind::NowPlaying => {
                if self.media_scope == TmdbMediaScope::Tv {
                    bail!("TMDB upcoming and now_playing charts only support movies");
                }
            }
            TmdbImportListKind::OnTheAir | TmdbImportListKind::AiringToday => {
                if self.media_scope == TmdbMediaScope::Movie {
                    bail!("TMDB on_the_air and airing_today charts only support TV series");
                }
            }
            TmdbImportListKind::Popular | TmdbImportListKind::TopRated => {}
        }
        Ok(())
    }
}

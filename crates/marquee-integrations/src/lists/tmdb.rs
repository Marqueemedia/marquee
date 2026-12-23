//! TMDB Lists, Charts, Company, Person, and Keyword import list provider adapter.
//!
//! Owns [`TmdbImportConfig`], [`TmdbImportListKind`], [`TmdbMediaScope`], [`TmdbPersonRole`],
//! and [`TmdbImportListProvider`] implementing [`ImportListProvider`] over [`TmdbClient`].
//! Works seamlessly with both personal TMDB API keys and the built-in Marquee Metadata Relay.
//! Does *not* own DB persistence, list scheduling, or catalog/request mutations (`marquee-core::import_lists`).

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use url::Url;
use utoipa::ToSchema;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::metadata::{TmdbClient, TmdbDiscoverEntry, TmdbV4UserClient};

use super::{ExternalListItem, ImportListProvider};

const MAX_TMDB_LIST_PAGES: u32 = 25;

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
    fn to_media_types(self) -> Vec<MediaType> {
        match self {
            Self::All => vec![MediaType::Movie, MediaType::Series],
            Self::Movie => vec![MediaType::Movie],
            Self::Tv => vec![MediaType::Series],
        }
    }

    fn matches(self, media_type: MediaType) -> bool {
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
    fn matches(self, credit_type: &str) -> bool {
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

/// [`ImportListProvider`] backed by Marquee's existing [`TmdbClient`] (direct key or relay)
/// and optional user-authenticated [`TmdbV4UserClient`] for private watchlists & lists.
pub struct TmdbImportListProvider {
    client: TmdbClient,
    v4_client: Option<TmdbV4UserClient>,
    config: TmdbImportConfig,
}

impl TmdbImportListProvider {
    pub fn new(client: TmdbClient, config: TmdbImportConfig) -> Self {
        Self {
            client,
            v4_client: None,
            config,
        }
    }

    pub fn with_v4_client(mut self, v4_client: Option<TmdbV4UserClient>) -> Self {
        self.v4_client = v4_client;
        self
    }

    fn require_v4(&self) -> Result<&TmdbV4UserClient> {
        self.v4_client.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "TMDB account is not connected (click Sign in with TMDB to access private lists and watchlists)"
            )
        })
    }

    /// Paginates one or two TMDB media-type buckets with per-bucket deduplication. When
    /// `media_types` has two buckets and one exhausts below `per_kind_limit`, expands the
    /// remaining bucket up to `effective_limit - short_bucket.len()`.
    async fn fetch_balanced_buckets<F, Fut>(
        &self,
        media_types: &[MediaType],
        effective_limit: usize,
        mut fetch_page: F,
    ) -> Result<Vec<Vec<TmdbDiscoverEntry>>>
    where
        F: FnMut(MediaType, u32) -> Fut,
        Fut: std::future::Future<Output = Result<crate::metadata::TmdbDiscoverPage>>,
    {
        struct BucketState {
            mt: MediaType,
            items: Vec<TmdbDiscoverEntry>,
            seen: HashSet<i32>,
            next_page: u32,
            exhausted: bool,
        }

        async fn fill_bucket<F, Fut>(
            state: &mut BucketState,
            target: usize,
            fetch_page: &mut F,
        ) -> Result<()>
        where
            F: FnMut(MediaType, u32) -> Fut,
            Fut: std::future::Future<Output = Result<crate::metadata::TmdbDiscoverPage>>,
        {
            while state.items.len() < target
                && !state.exhausted
                && state.next_page <= MAX_TMDB_LIST_PAGES
            {
                let page = state.next_page;
                let resp = fetch_page(state.mt, page).await?;
                if resp.items.is_empty() || (page > 1 && resp.page < page) {
                    state.exhausted = true;
                    break;
                }
                let mut added = 0usize;
                for entry in resp.items {
                    if entry.tmdb_id > 0 && state.seen.insert(entry.tmdb_id) {
                        state.items.push(entry);
                        added += 1;
                    }
                }
                if added == 0 || page >= resp.total_pages {
                    state.exhausted = true;
                }
                state.next_page += 1;
            }
            Ok(())
        }

        let per_kind_limit = if media_types.len() > 1 {
            effective_limit.div_ceil(media_types.len())
        } else {
            effective_limit
        };
        let mut states: Vec<BucketState> = media_types
            .iter()
            .map(|&mt| BucketState {
                mt,
                items: Vec::new(),
                seen: HashSet::new(),
                next_page: 1,
                exhausted: false,
            })
            .collect();

        for s in &mut states {
            fill_bucket(s, per_kind_limit, &mut fetch_page).await?;
        }
        if states.len() == 2 {
            let len0 = states[0].items.len();
            let len1 = states[1].items.len();
            if len0 < per_kind_limit && !states[1].exhausted {
                let target1 = effective_limit.saturating_sub(len0);
                fill_bucket(&mut states[1], target1, &mut fetch_page).await?;
            } else if len1 < per_kind_limit && !states[0].exhausted {
                let target0 = effective_limit.saturating_sub(len1);
                fill_bucket(&mut states[0], target0, &mut fetch_page).await?;
            }
        }
        Ok(states.into_iter().map(|s| s.items).collect())
    }
}

fn discover_entry_media_type(entry: &TmdbDiscoverEntry) -> MediaType {
    if entry.media_type.eq_ignore_ascii_case("tv") {
        MediaType::Series
    } else {
        MediaType::Movie
    }
}

fn to_external_item(entry: TmdbDiscoverEntry, rank: i32) -> ExternalListItem {
    let media_type = discover_entry_media_type(&entry);
    ExternalListItem {
        rank,
        media_type,
        tmdb_id: Some(entry.tmdb_id),
        imdb_id: None,
        tvdb_id: None,
        anilist_id: None,
        mal_id: None,
        title: entry.title,
        year: entry.year,
        poster_url: entry.poster_url,
        overview: entry.overview,
        score: entry
            .vote_average
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| (v * 10.0).clamp(0.0, 100.0)),
    }
}

fn interleave_tmdb_buckets(
    buckets: Vec<Vec<TmdbDiscoverEntry>>,
    limit: usize,
) -> Vec<ExternalListItem> {
    let mut collected = Vec::with_capacity(limit.min(100));
    let mut seen: HashSet<(MediaType, i32)> = HashSet::new();
    let max_bucket = buckets.iter().map(Vec::len).max().unwrap_or(0);
    for idx in 0..max_bucket {
        for bucket in &buckets {
            if let Some(entry) = bucket.get(idx) {
                let mt = discover_entry_media_type(entry);
                if entry.tmdb_id > 0 && seen.insert((mt, entry.tmdb_id)) {
                    let rank = collected.len() as i32 + 1;
                    collected.push(to_external_item(entry.clone(), rank));
                    if collected.len() >= limit {
                        return collected;
                    }
                }
            }
        }
    }
    collected
}

#[async_trait]
impl ImportListProvider for TmdbImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::Tmdb
    }

    async fn fetch_items(&self, max_items: usize) -> Result<Vec<ExternalListItem>> {
        self.config.validate()?;
        let effective_limit = (self.config.limit.clamp(1, 500) as usize).min(max_items.max(1));

        match self.config.list_kind {
            TmdbImportListKind::List => {
                let list_id = self.config.resolve_list_id()?;
                let mut collected = Vec::with_capacity(effective_limit.min(100));
                let mut seen: HashSet<(MediaType, i32)> = HashSet::new();
                let mut seen_raw: HashSet<(MediaType, i32)> = HashSet::new();
                let mut page = 1u32;
                while collected.len() < effective_limit && page <= MAX_TMDB_LIST_PAGES {
                    let resp = self.client.fetch_list_page(list_id, page).await?;
                    if resp.items.is_empty() || (page > 1 && resp.page < page) {
                        break;
                    }
                    let mut unseen_raw_in_page = 0usize;
                    for entry in resp.items {
                        let mt = discover_entry_media_type(&entry);
                        if entry.tmdb_id <= 0 {
                            continue;
                        }
                        if seen_raw.insert((mt, entry.tmdb_id)) {
                            unseen_raw_in_page += 1;
                        }
                        if !self.config.media_scope.matches(mt) {
                            continue;
                        }
                        if seen.insert((mt, entry.tmdb_id)) {
                            let rank = collected.len() as i32 + 1;
                            collected.push(to_external_item(entry, rank));
                            if collected.len() >= effective_limit {
                                break;
                            }
                        }
                    }
                    if unseen_raw_in_page == 0 || page >= resp.total_pages {
                        break;
                    }
                    page += 1;
                }
                Ok(collected)
            }
            TmdbImportListKind::Popular
            | TmdbImportListKind::TopRated
            | TmdbImportListKind::Upcoming
            | TmdbImportListKind::NowPlaying
            | TmdbImportListKind::OnTheAir
            | TmdbImportListKind::AiringToday => {
                let (chart_slug, media_types) = match self.config.list_kind {
                    TmdbImportListKind::Popular => {
                        ("popular", self.config.media_scope.to_media_types())
                    }
                    TmdbImportListKind::TopRated => {
                        ("top_rated", self.config.media_scope.to_media_types())
                    }
                    TmdbImportListKind::Upcoming => ("upcoming", vec![MediaType::Movie]),
                    TmdbImportListKind::NowPlaying => ("now_playing", vec![MediaType::Movie]),
                    TmdbImportListKind::OnTheAir => ("on_the_air", vec![MediaType::Series]),
                    TmdbImportListKind::AiringToday => ("airing_today", vec![MediaType::Series]),
                    _ => unreachable!(),
                };
                let buckets = self
                    .fetch_balanced_buckets(&media_types, effective_limit, |mt, page| async move {
                        self.client.fetch_chart_page(mt, chart_slug, page).await
                    })
                    .await?;
                Ok(interleave_tmdb_buckets(buckets, effective_limit))
            }
            TmdbImportListKind::Company | TmdbImportListKind::Keyword => {
                let (filter_key, filter_id) = match self.config.list_kind {
                    TmdbImportListKind::Company => {
                        ("with_companies", self.config.resolve_company_id()?)
                    }
                    TmdbImportListKind::Keyword => {
                        ("with_keywords", self.config.resolve_keyword_id()?)
                    }
                    _ => unreachable!(),
                };
                let media_types = self.config.media_scope.to_media_types();
                let buckets = self
                    .fetch_balanced_buckets(&media_types, effective_limit, |mt, page| async move {
                        self.client
                            .discover_by_filter_page(mt, filter_key, filter_id, page)
                            .await
                    })
                    .await?;
                Ok(interleave_tmdb_buckets(buckets, effective_limit))
            }
            TmdbImportListKind::Person => {
                let person_id = self.config.resolve_person_id()?;
                let Some(person) = self.client.person_details(person_id).await? else {
                    bail!("TMDB person {person_id} was not found");
                };
                let mut credits = person.credits;
                credits.sort_by(|a, b| {
                    b.popularity
                        .partial_cmp(&a.popularity)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let mut collected = Vec::with_capacity(effective_limit.min(credits.len()));
                let mut seen: HashSet<(MediaType, i32)> = HashSet::new();
                for credit in credits {
                    let mt = if credit.media_type.eq_ignore_ascii_case("movie") {
                        MediaType::Movie
                    } else {
                        MediaType::Series
                    };
                    if !self.config.media_scope.matches(mt)
                        || !self.config.person_role.matches(&credit.credit_type)
                    {
                        continue;
                    }
                    if credit.tmdb_id > 0 && seen.insert((mt, credit.tmdb_id)) {
                        let rank = collected.len() as i32 + 1;
                        collected.push(ExternalListItem {
                            rank,
                            media_type: mt,
                            tmdb_id: Some(credit.tmdb_id),
                            imdb_id: None,
                            tvdb_id: None,
                            anilist_id: None,
                            mal_id: None,
                            title: credit.title,
                            year: credit.year,
                            poster_url: credit.poster_url,
                            overview: credit.overview,
                            score: credit
                                .vote_average
                                .filter(|v| v.is_finite() && *v > 0.0)
                                .map(|v| (v * 10.0).clamp(0.0, 100.0)),
                        });
                        if collected.len() >= effective_limit {
                            break;
                        }
                    }
                }
                Ok(collected)
            }
            TmdbImportListKind::UserWatchlist
            | TmdbImportListKind::UserFavorites
            | TmdbImportListKind::UserRated => {
                let v4 = self.require_v4()?;
                let collection = match self.config.list_kind {
                    TmdbImportListKind::UserWatchlist => "watchlist",
                    TmdbImportListKind::UserFavorites => "favorites",
                    TmdbImportListKind::UserRated => "rated",
                    _ => unreachable!(),
                };
                let media_types = self.config.media_scope.to_media_types();
                let buckets = self
                    .fetch_balanced_buckets(&media_types, effective_limit, |mt, page| async move {
                        v4.fetch_account_collection_page(mt, collection, page).await
                    })
                    .await?;
                Ok(interleave_tmdb_buckets(buckets, effective_limit))
            }
            TmdbImportListKind::UserList => {
                let v4 = self.require_v4()?;
                let list_id = self.config.resolve_list_id()?;
                let mut collected = Vec::with_capacity(effective_limit.min(100));
                let mut seen: HashSet<(MediaType, i32)> = HashSet::new();
                let mut seen_raw: HashSet<(MediaType, i32)> = HashSet::new();
                let mut page = 1u32;
                while collected.len() < effective_limit && page <= MAX_TMDB_LIST_PAGES {
                    let resp = v4.fetch_list_page(list_id, page).await?;
                    if resp.items.is_empty() || (page > 1 && resp.page < page) {
                        break;
                    }
                    let mut unseen_raw_in_page = 0usize;
                    for entry in resp.items {
                        let mt = discover_entry_media_type(&entry);
                        if entry.tmdb_id <= 0 {
                            continue;
                        }
                        if seen_raw.insert((mt, entry.tmdb_id)) {
                            unseen_raw_in_page += 1;
                        }
                        if !self.config.media_scope.matches(mt) {
                            continue;
                        }
                        if seen.insert((mt, entry.tmdb_id)) {
                            let rank = collected.len() as i32 + 1;
                            collected.push(to_external_item(entry, rank));
                            if collected.len() >= effective_limit {
                                break;
                            }
                        }
                    }
                    if unseen_raw_in_page == 0 || page >= resp.total_pages {
                        break;
                    }
                    page += 1;
                }
                Ok(collected)
            }
        }
    }

    async fn test_connection(&self) -> Result<()> {
        let _ = self.fetch_items(5).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::http::HttpClientFactory;
    use crate::metadata::TmdbPreferences;
    use crate::resilience::HttpResilience;

    use super::*;

    #[test]
    fn parses_tmdb_urls_and_validates_chart_scope() {
        assert_eq!(
            parse_tmdb_numeric_target("https://www.themoviedb.org/list/8256478-oscar-winners", "list")
                .unwrap(),
            8256478
        );
        assert_eq!(
            parse_tmdb_numeric_target("https://themoviedb.org/company/41077-a24", "company").unwrap(),
            41077
        );
        assert_eq!(
            parse_tmdb_numeric_target("https://www.themoviedb.org/person/137427-denis-villeneuve", "person")
                .unwrap(),
            137427
        );
        assert!(parse_tmdb_numeric_target("https://evil.example/list/123", "list").is_err());

        let bad_chart = TmdbImportConfig {
            list_kind: TmdbImportListKind::Upcoming,
            media_scope: TmdbMediaScope::Tv,
            ..Default::default()
        };
        assert!(bad_chart.validate().is_err());
    }

    #[tokio::test]
    async fn tmdb_list_pagination_and_person_role_filtering() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/list/42"))
            .and(query_param("language", "en-US"))
            .and(query_param_is_missing("page"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "42",
                "page": 1,
                "total_pages": 2,
                "items": [
                    { "id": 603, "media_type": "movie", "title": "The Matrix", "release_date": "1999-03-31", "vote_average": 8.2 }
                ]
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/list/42"))
            .and(query_param("language", "en-US"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "42",
                "page": 2,
                "total_pages": 2,
                "items": [
                    { "id": 1396, "media_type": "tv", "name": "Breaking Bad", "first_air_date": "2008-01-20", "vote_average": 8.9 }
                ]
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/person/137427"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 137427,
                "name": "Denis Villeneuve",
                "combined_credits": {
                    "cast": [
                        { "id": 111, "media_type": "movie", "title": "Cameo Doc", "popularity": 10.0 }
                    ],
                    "crew": [
                        { "id": 693134, "media_type": "movie", "title": "Dune: Part Two", "release_date": "2024-02-27", "job": "Director", "popularity": 95.0, "vote_average": 8.3 }
                    ]
                }
            })))
            .mount(&srv)
            .await;

        let client = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            srv.uri(),
            TmdbPreferences::default(),
        )
        .unwrap()
        .with_resilience(HttpResilience::new());

        let list_provider = TmdbImportListProvider::new(
            client.clone(),
            TmdbImportConfig {
                list_kind: TmdbImportListKind::List,
                url: Some("https://www.themoviedb.org/list/42-favorites".to_string()),
                limit: 10,
                ..Default::default()
            },
        );
        let items = list_provider.fetch_items(10).await.unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].tmdb_id, Some(603));
        assert_eq!(items[0].media_type, MediaType::Movie);
        assert_eq!(items[1].tmdb_id, Some(1396));
        assert_eq!(items[1].media_type, MediaType::Series);

        let person_provider = TmdbImportListProvider::new(
            client,
            TmdbImportConfig {
                list_kind: TmdbImportListKind::Person,
                person_id: Some(137427),
                media_scope: TmdbMediaScope::Movie,
                person_role: TmdbPersonRole::Crew,
                limit: 10,
                ..Default::default()
            },
        );
        let directed = person_provider.fetch_items(10).await.unwrap();
        assert_eq!(directed.len(), 1);
        assert_eq!(directed[0].tmdb_id, Some(693134));
        assert!((directed[0].score.unwrap() - 83.0).abs() < 0.01);
    }

    #[tokio::test]
    async fn tmdb_company_and_popular_interleave_and_handle_429_retry_after() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let srv = MockServer::start().await;

        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_c = attempts.clone();
        Mock::given(method("GET"))
            .and(path("/discover/movie"))
            .and(query_param("with_companies", "41077"))
            .respond_with(move |_req: &wiremock::Request| {
                if attempts_c.fetch_add(1, Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(429).insert_header("Retry-After", "0")
                } else {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "page": 1,
                        "total_pages": 1,
                        "results": [
                            { "id": 545611, "title": "Everything Everywhere All at Once", "release_date": "2022-03-24", "vote_average": 7.8 }
                        ]
                    }))
                }
            })
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/discover/tv"))
            .and(query_param("with_companies", "41077"))
            .and(query_param_is_missing("page"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 1, "total_pages": 2,
                "results": [
                    { "id": 154385, "name": "Beef", "first_air_date": "2023-04-06", "vote_average": 8.0 },
                    { "id": 154385, "name": "Beef", "first_air_date": "2023-04-06", "vote_average": 8.0 },
                    { "id": 200001, "name": "Show Two", "first_air_date": "2024-01-01", "vote_average": 7.5 }
                ]
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/discover/tv"))
            .and(query_param("with_companies", "41077"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 2, "total_pages": 2,
                "results": [
                    { "id": 200002, "name": "Show Three", "first_air_date": "2024-05-01", "vote_average": 7.9 }
                ]
            })))
            .mount(&srv)
            .await;

        let resilience = HttpResilience::with_retry_delays(Duration::from_millis(1), Duration::from_millis(50), 2);
        let client = TmdbClient::new_relay(HttpClientFactory::new_default(), srv.uri(), TmdbPreferences::default())
            .unwrap()
            .with_resilience(resilience);

        // Movie bucket returns 1 (below per_kind_limit=2); TV bucket rebalances up to 4-1=3!
        let provider = TmdbImportListProvider::new(
            client,
            TmdbImportConfig {
                list_kind: TmdbImportListKind::Company,
                company_id: Some(41077),
                media_scope: TmdbMediaScope::All,
                limit: 4,
                ..Default::default()
            },
        );
        let items = provider.fetch_items(4).await.unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(items.len(), 4, "TV bucket must expand to backfill short movie bucket");
        assert_eq!(items[0].media_type, MediaType::Movie);
        assert_eq!(items[1].media_type, MediaType::Series);
        assert_eq!(items[3].tmdb_id, Some(200002));

        // Mirror ignoring `?page=` must break immediately on duplicate page without spinning 25x.
        let mirror_calls = Arc::new(AtomicUsize::new(0));
        let mirror_calls_c = mirror_calls.clone();
        Mock::given(method("GET"))
            .and(path("/list/777"))
            .respond_with(move |_req: &wiremock::Request| {
                mirror_calls_c.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": "777", "page": 1, "total_pages": 10,
                    "items": [{ "id": 603, "media_type": "movie", "title": "The Matrix", "release_date": "1999-03-31" }]
                }))
            })
            .mount(&srv)
            .await;
        let mirror_provider = TmdbImportListProvider::new(
            TmdbClient::new_relay(HttpClientFactory::new_default(), srv.uri(), TmdbPreferences::default()).unwrap(),
            TmdbImportConfig { list_kind: TmdbImportListKind::List, list_id: Some(777), limit: 50, ..Default::default() },
        );
        let mirror_items = mirror_provider.fetch_items(50).await.unwrap();
        assert_eq!(mirror_items.len(), 1);
        assert!(mirror_calls.load(Ordering::SeqCst) <= 2);
    }
}

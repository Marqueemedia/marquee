//! TMDB Lists, Charts, Company, Person, and Keyword import list provider adapter.
//!
//! Owns [`TmdbImportListProvider`] implementing [`ImportListProvider`] over [`TmdbClient`] and
//! [`TmdbV4UserClient`]. Config DTOs and URL parsing live in `tmdb::config`.
//! Does *not* own DB persistence or catalog mutations (`marquee-core::import_lists`).
//! Invariants: shares one `fetch_paginated_list` helper, reports `truncated` accurately, and
//! balances multi-type buckets when `media_scope == All`.

mod config;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::future::Future;

use anyhow::{Result, bail};
use async_trait::async_trait;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::metadata::{TmdbClient, TmdbDiscoverEntry, TmdbDiscoverPage, TmdbV4UserClient};

use super::{ExternalListItem, ImportListFetchResult, ImportListProvider};

pub use config::{
    TmdbImportConfig, TmdbImportListKind, TmdbMediaScope, TmdbPersonRole,
    parse_tmdb_numeric_target,
};

const MAX_TMDB_LIST_PAGES: u32 = 25;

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

    async fn fetch_paginated_list<F, Fut>(
        &self,
        effective_limit: usize,
        mut fetch_page: F,
    ) -> Result<ImportListFetchResult>
    where
        F: FnMut(u32) -> Fut,
        Fut: Future<Output = Result<TmdbDiscoverPage>>,
    {
        let mut collected = Vec::with_capacity(effective_limit.min(100));
        let mut seen: HashSet<(MediaType, i32)> = HashSet::new();
        let mut seen_raw: HashSet<(MediaType, i32)> = HashSet::new();
        let mut page = 1u32;
        let mut truncated = false;

        while page <= MAX_TMDB_LIST_PAGES {
            let resp = fetch_page(page).await?;
            if resp.items.is_empty() || (page > 1 && resp.page < page) {
                break;
            }
            let mut unseen_raw_in_page = 0usize;
            let mut overflow = false;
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
                    if collected.len() >= effective_limit {
                        overflow = true;
                        break;
                    }
                    let rank = collected.len() as i32 + 1;
                    collected.push(to_external_item(entry, rank));
                }
            }
            if overflow {
                truncated = true;
                break;
            }
            if unseen_raw_in_page == 0 || page >= resp.total_pages {
                break;
            }
            if collected.len() >= effective_limit || page >= MAX_TMDB_LIST_PAGES {
                truncated = true;
                break;
            }
            page += 1;
        }
        Ok(ImportListFetchResult::new(collected, truncated))
    }

    /// Paginates one or two TMDB media-type buckets with per-bucket deduplication, expanding a
    /// non-exhausted bucket when its sibling runs short.
    async fn fetch_balanced_buckets<F, Fut>(
        &self,
        media_types: &[MediaType],
        effective_limit: usize,
        mut fetch_page: F,
    ) -> Result<(Vec<Vec<TmdbDiscoverEntry>>, bool)>
    where
        F: FnMut(MediaType, u32) -> Fut,
        Fut: Future<Output = Result<TmdbDiscoverPage>>,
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
            Fut: Future<Output = Result<TmdbDiscoverPage>>,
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
        let truncated = states.iter().any(|s| !s.exhausted);
        Ok((states.into_iter().map(|s| s.items).collect(), truncated))
    }

    async fn fetch_chart_or_filter(
        &self,
        chart_spec: (&'static str, Vec<MediaType>),
        effective_limit: usize,
    ) -> Result<ImportListFetchResult> {
        let (chart_slug, media_types) = chart_spec;
        let (buckets, buckets_truncated) = self
            .fetch_balanced_buckets(&media_types, effective_limit, |mt, page| async move {
                self.client.fetch_chart_page(mt, chart_slug, page).await
            })
            .await?;
        let (items, interleave_truncated) = interleave_tmdb_buckets(buckets, effective_limit);
        Ok(ImportListFetchResult::new(
            items,
            buckets_truncated || interleave_truncated,
        ))
    }

    async fn fetch_discover_filter(
        &self,
        filter_key: &'static str,
        filter_id: i64,
        effective_limit: usize,
    ) -> Result<ImportListFetchResult> {
        let media_types = self.config.media_scope.to_media_types();
        let (buckets, buckets_truncated) = self
            .fetch_balanced_buckets(&media_types, effective_limit, |mt, page| async move {
                self.client
                    .discover_by_filter_page(mt, filter_key, filter_id, page)
                    .await
            })
            .await?;
        let (items, interleave_truncated) = interleave_tmdb_buckets(buckets, effective_limit);
        Ok(ImportListFetchResult::new(
            items,
            buckets_truncated || interleave_truncated,
        ))
    }

    async fn fetch_v4_collection(
        &self,
        collection: &'static str,
        effective_limit: usize,
    ) -> Result<ImportListFetchResult> {
        let v4 = self.require_v4()?;
        let media_types = self.config.media_scope.to_media_types();
        let (buckets, buckets_truncated) = self
            .fetch_balanced_buckets(&media_types, effective_limit, |mt, page| async move {
                v4.fetch_account_collection_page(mt, collection, page).await
            })
            .await?;
        let (items, interleave_truncated) = interleave_tmdb_buckets(buckets, effective_limit);
        Ok(ImportListFetchResult::new(
            items,
            buckets_truncated || interleave_truncated,
        ))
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
) -> (Vec<ExternalListItem>, bool) {
    let mut collected = Vec::with_capacity(limit.min(100));
    let mut seen: HashSet<(MediaType, i32)> = HashSet::new();
    let max_bucket = buckets.iter().map(Vec::len).max().unwrap_or(0);
    let mut overflow = false;
    'outer: for idx in 0..max_bucket {
        for bucket in &buckets {
            if let Some(entry) = bucket.get(idx) {
                let mt = discover_entry_media_type(entry);
                if entry.tmdb_id > 0 && seen.insert((mt, entry.tmdb_id)) {
                    if collected.len() >= limit {
                        overflow = true;
                        break 'outer;
                    }
                    let rank = collected.len() as i32 + 1;
                    collected.push(to_external_item(entry.clone(), rank));
                }
            }
        }
    }
    (collected, overflow)
}

#[async_trait]
impl ImportListProvider for TmdbImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::Tmdb
    }

    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult> {
        self.config.validate()?;
        let effective_limit = (self.config.limit.clamp(1, 500) as usize).min(max_items.max(1));

        match self.config.list_kind {
            TmdbImportListKind::List => {
                let list_id = self.config.resolve_list_id()?;
                self.fetch_paginated_list(effective_limit, |page| async move {
                    self.client.fetch_list_page(list_id, page).await
                })
                .await
            }
            TmdbImportListKind::Popular => {
                self.fetch_chart_or_filter(
                    ("popular", self.config.media_scope.to_media_types()),
                    effective_limit,
                )
                .await
            }
            TmdbImportListKind::TopRated => {
                self.fetch_chart_or_filter(
                    ("top_rated", self.config.media_scope.to_media_types()),
                    effective_limit,
                )
                .await
            }
            TmdbImportListKind::Upcoming => {
                self.fetch_chart_or_filter(("upcoming", vec![MediaType::Movie]), effective_limit)
                    .await
            }
            TmdbImportListKind::NowPlaying => {
                self.fetch_chart_or_filter(
                    ("now_playing", vec![MediaType::Movie]),
                    effective_limit,
                )
                .await
            }
            TmdbImportListKind::OnTheAir => {
                self.fetch_chart_or_filter(
                    ("on_the_air", vec![MediaType::Series]),
                    effective_limit,
                )
                .await
            }
            TmdbImportListKind::AiringToday => {
                self.fetch_chart_or_filter(
                    ("airing_today", vec![MediaType::Series]),
                    effective_limit,
                )
                .await
            }
            TmdbImportListKind::Company => {
                let company_id = self.config.resolve_company_id()?;
                self.fetch_discover_filter("with_companies", company_id, effective_limit)
                    .await
            }
            TmdbImportListKind::Keyword => {
                let keyword_id = self.config.resolve_keyword_id()?;
                self.fetch_discover_filter("with_keywords", keyword_id, effective_limit)
                    .await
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
                let mut truncated = false;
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
                        if collected.len() >= effective_limit {
                            truncated = true;
                            break;
                        }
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
                    }
                }
                Ok(ImportListFetchResult::new(collected, truncated))
            }
            TmdbImportListKind::UserWatchlist => {
                self.fetch_v4_collection("watchlist", effective_limit).await
            }
            TmdbImportListKind::UserFavorites => {
                self.fetch_v4_collection("favorites", effective_limit).await
            }
            TmdbImportListKind::UserRated => {
                self.fetch_v4_collection("rated", effective_limit).await
            }
            TmdbImportListKind::UserList => {
                let v4 = self.require_v4()?;
                let list_id = self.config.resolve_list_id()?;
                self.fetch_paginated_list(effective_limit, |page| async move {
                    v4.fetch_list_page(list_id, page).await
                })
                .await
            }
        }
    }

    async fn test_connection(&self) -> Result<()> {
        let _ = self.fetch_items(5).await?;
        Ok(())
    }
}

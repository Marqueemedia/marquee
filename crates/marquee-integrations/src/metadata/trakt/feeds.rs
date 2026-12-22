//! Trakt v2 user profile, activities watermark, chart, custom list, and watchlist endpoints.
//!
//! Owns read-only Trakt feed fetching and mixed list entry parsing (`fetch_chart`,
//! `fetch_custom_list`, `fetch_sync_watchlist`, `fetch_user_feed`, `list_*`, `get_user_settings`,
//! `get_last_activities`). Does *not* own OAuth Device Flow (`trakt::oauth`).
//! Invariant: honors Trakt pagination headers (`X-Pagination-Page-Count`) and never hotlinks Trakt CDN art.

use anyhow::{Context, Result, bail};
use marquee_domain::MediaType;

use super::dto::{
    RawChartWrapper, RawLastActivities, RawListEntry, RawPublicListWrapper, RawTraktList,
    RawTraktMedia, RawUserSettings, TraktChartType, TraktItemsPage, TraktLastActivities,
    TraktListSummary, TraktMediaKind, TraktPeriod, TraktQueryFilters, TraktUserFeed,
    TraktUserProfile,
};
use super::{TraktClient, validate_trakt_slug_segment};
use crate::http::{DEFAULT_MAX_RESPONSE_BYTES, SMALL_MAX_RESPONSE_BYTES};

impl TraktClient {
    /// Fetches authenticated user profile via `GET /users/settings`.
    pub async fn get_user_settings(&self, access_token: &str) -> Result<TraktUserProfile> {
        let url = self.build_url("/users/settings")?;
        let (bytes, _) = self
            .get_bytes(&url, Some(access_token), SMALL_MAX_RESPONSE_BYTES)
            .await?;
        let raw: RawUserSettings = serde_json::from_slice(&bytes)
            .context("Failed parsing Trakt /users/settings response")?;
        let slug = raw
            .user
            .ids
            .slug
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| raw.user.username.clone());
        Ok(TraktUserProfile {
            username: raw.user.username,
            slug,
            name: raw.user.name.filter(|s| !s.trim().is_empty()),
            vip: raw.user.vip,
            private: raw.user.private,
        })
    }

    /// Fetches lightweight change timestamps via `GET /sync/last_activities`.
    pub async fn get_last_activities(&self, access_token: &str) -> Result<TraktLastActivities> {
        let url = self.build_url("/sync/last_activities")?;
        let (bytes, _) = self
            .get_bytes(&url, Some(access_token), SMALL_MAX_RESPONSE_BYTES)
            .await?;
        let raw: RawLastActivities = serde_json::from_slice(&bytes)
            .context("Failed parsing Trakt /sync/last_activities response")?;
        Ok(TraktLastActivities {
            movies_watchlisted_at: raw.movies.and_then(|m| m.watchlisted_at),
            shows_watchlisted_at: raw.shows.and_then(|s| s.watchlisted_at),
        })
    }

    /// Lists the OAuth user's personal custom lists (`GET /users/me/lists`).
    pub async fn list_user_lists(&self, access_token: &str) -> Result<Vec<TraktListSummary>> {
        let url = self.build_url("/users/me/lists")?;
        let (bytes, _) = self
            .get_bytes(&url, Some(access_token), DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        let raw: Vec<RawTraktList> =
            serde_json::from_slice(&bytes).context("Failed parsing Trakt /users/me/lists")?;
        Ok(raw.into_iter().filter_map(RawTraktList::into_summary).collect())
    }

    /// Lists Trakt's trending or popular public custom lists (`GET /lists/{trending|popular}`).
    pub async fn list_public_lists(&self, scope: &str, limit: u32) -> Result<Vec<TraktListSummary>> {
        let endpoint = match scope.trim().to_ascii_lowercase().as_str() {
            "trending" => "/lists/trending",
            "popular" | "top" => "/lists/popular",
            other => bail!("Unsupported Trakt public list scope '{other}'"),
        };
        let mut url = self.build_url(endpoint)?;
        url.query_pairs_mut()
            .append_pair("page", "1")
            .append_pair("limit", &limit.clamp(1, 50).to_string());
        let (bytes, _) = self
            .get_bytes(&url, None, DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        let raw: Vec<RawPublicListWrapper> =
            serde_json::from_slice(&bytes).context("Failed parsing Trakt public lists")?;
        Ok(raw
            .into_iter()
            .filter_map(|w| w.list.into_summary())
            .collect())
    }

    /// Fetches a global Trakt chart (Trending, Popular, Anticipated, Box Office, Watched, Collected, Favorited).
    pub async fn fetch_chart(
        &self,
        media: TraktMediaKind,
        chart: TraktChartType,
        period: Option<TraktPeriod>,
        filters: &TraktQueryFilters,
        page: u32,
        limit: u32,
    ) -> Result<TraktItemsPage> {
        let effective_media = if chart == TraktChartType::Boxoffice {
            TraktMediaKind::Movie
        } else {
            media
        };
        let seg = effective_media.path_segment();
        let period_str = period.unwrap_or_default().as_str();
        let path = match chart {
            TraktChartType::Trending => format!("/{seg}/trending"),
            TraktChartType::Popular => format!("/{seg}/popular"),
            TraktChartType::Anticipated => format!("/{seg}/anticipated"),
            TraktChartType::Boxoffice => "/movies/boxoffice".to_string(),
            TraktChartType::Watched => format!("/{seg}/watched/{period_str}"),
            TraktChartType::Collected => format!("/{seg}/collected/{period_str}"),
            TraktChartType::Favorited => format!("/{seg}/favorited/{period_str}"),
        };
        let mut url = self.build_url(&path)?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("extended", "full");
            if chart != TraktChartType::Boxoffice {
                qp.append_pair("page", &page.max(1).to_string());
                qp.append_pair("limit", &limit.clamp(1, 100).to_string());
            }
        }
        if chart != TraktChartType::Boxoffice {
            filters.apply_to_url(&mut url);
        }

        let (bytes, page_count) = self
            .get_bytes(&url, None, DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        let rank_offset = (page.saturating_sub(1) as i32).saturating_mul(limit as i32);

        if chart == TraktChartType::Popular {
            let rows: Vec<RawTraktMedia> =
                serde_json::from_slice(&bytes).context("Failed parsing Trakt popular chart")?;
            let raw_count = rows.len();
            let items = rows
                .into_iter()
                .enumerate()
                .filter_map(|(idx, m)| {
                    m.into_item(rank_offset + idx as i32 + 1, effective_media.to_domain())
                })
                .collect();
            return Ok(TraktItemsPage {
                items,
                raw_count,
                page_count,
            });
        }

        let rows: Vec<RawChartWrapper> =
            serde_json::from_slice(&bytes).context("Failed parsing Trakt chart response")?;
        let raw_count = rows.len();
        let items = rows
            .into_iter()
            .enumerate()
            .filter_map(|(idx, w)| {
                let rank = rank_offset + idx as i32 + 1;
                match effective_media {
                    TraktMediaKind::Movie => w.movie.and_then(|m| m.into_item(rank, MediaType::Movie)),
                    TraktMediaKind::Show => w.show.and_then(|s| s.into_item(rank, MediaType::Series)),
                }
            })
            .collect();
        Ok(TraktItemsPage {
            items,
            raw_count,
            page_count: if chart == TraktChartType::Boxoffice {
                Some(1)
            } else {
                page_count
            },
        })
    }

    /// Fetches a user custom list (`GET /users/{username}/lists/{list_slug}/items/{type}`).
    pub async fn fetch_custom_list(
        &self,
        username: &str,
        list_slug: &str,
        media: Option<TraktMediaKind>,
        access_token: Option<&str>,
        page: u32,
        limit: u32,
    ) -> Result<TraktItemsPage> {
        validate_trakt_slug_segment(username, "username")?;
        validate_trakt_slug_segment(list_slug, "list_slug")?;
        let type_seg = match media {
            Some(TraktMediaKind::Movie) => "movies",
            Some(TraktMediaKind::Show) => "shows",
            None => "movies,shows",
        };
        let mut url =
            self.build_url_segments(&["users", username, "lists", list_slug, "items", type_seg])?;
        url.query_pairs_mut()
            .append_pair("extended", "full")
            .append_pair("page", &page.max(1).to_string())
            .append_pair("limit", &limit.clamp(1, 100).to_string());

        let (bytes, page_count) = self
            .get_bytes(&url, access_token, DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        parse_mixed_list_entries(&bytes, page, limit, page_count)
    }

    /// Fetches the authenticated user's personal watchlist (`GET /sync/watchlist` or
    /// `GET /sync/watchlist/{movies|shows}`).
    /// Note: Trakt `/sync/watchlist/{type}` does NOT accept comma-separated `movies,shows`.
    pub async fn fetch_sync_watchlist(
        &self,
        access_token: &str,
        media: Option<TraktMediaKind>,
        page: u32,
        limit: u32,
    ) -> Result<TraktItemsPage> {
        let mut url = match media {
            Some(TraktMediaKind::Movie) => self.build_url("/sync/watchlist/movies")?,
            Some(TraktMediaKind::Show) => self.build_url("/sync/watchlist/shows")?,
            None => self.build_url("/sync/watchlist")?,
        };
        url.query_pairs_mut()
            .append_pair("extended", "full")
            .append_pair("page", &page.max(1).to_string())
            .append_pair("limit", &limit.clamp(1, 100).to_string());

        let (bytes, page_count) = self
            .get_bytes(&url, Some(access_token), DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        parse_mixed_list_entries(&bytes, page, limit, page_count)
    }

    /// Fetches a Trakt user feed (`watchlist`, `watched`, `collection`, or `recommendations`).
    pub async fn fetch_user_feed(
        &self,
        feed: TraktUserFeed,
        username: Option<&str>,
        media: TraktMediaKind,
        access_token: Option<&str>,
        page: u32,
        limit: u32,
    ) -> Result<TraktItemsPage> {
        let seg = media.path_segment();
        let clean_user = username.map(str::trim).filter(|s| !s.is_empty());
        if let Some(u) = clean_user {
            validate_trakt_slug_segment(u, "username")?;
        }

        match feed {
            TraktUserFeed::Watchlist => {
                let mut url = match clean_user {
                    Some(u) => self.build_url_segments(&["users", u, "watchlist", seg])?,
                    None => self.build_url_segments(&["sync", "watchlist", seg])?,
                };
                url.query_pairs_mut()
                    .append_pair("extended", "full")
                    .append_pair("page", &page.max(1).to_string())
                    .append_pair("limit", &limit.clamp(1, 100).to_string());
                let (bytes, page_count) = self
                    .get_bytes(&url, access_token, DEFAULT_MAX_RESPONSE_BYTES)
                    .await?;
                parse_mixed_list_entries(&bytes, page, limit, page_count)
            }
            TraktUserFeed::Watched => {
                let mut url = match clean_user {
                    Some(u) => self.build_url_segments(&["users", u, "watched", seg])?,
                    None => self.build_url_segments(&["sync", "watched", seg])?,
                };
                // Pass `noseasons` for watched shows so Trakt omits per-episode watch trees
                // that can easily exceed DEFAULT_MAX_RESPONSE_BYTES for active users.
                let extended = match media {
                    TraktMediaKind::Show => "noseasons",
                    TraktMediaKind::Movie => "full",
                };
                url.query_pairs_mut().append_pair("extended", extended);
                let (bytes, _) = self
                    .get_bytes(&url, access_token, DEFAULT_MAX_RESPONSE_BYTES)
                    .await?;
                let rows: Vec<RawChartWrapper> = serde_json::from_slice(&bytes)
                    .context("Failed parsing Trakt watched feed")?;
                let raw_count = rows.len();
                let items = rows
                    .into_iter()
                    .enumerate()
                    .filter_map(|(idx, w)| match media {
                        TraktMediaKind::Movie => {
                            w.movie.and_then(|m| m.into_item(idx as i32 + 1, MediaType::Movie))
                        }
                        TraktMediaKind::Show => {
                            w.show.and_then(|s| s.into_item(idx as i32 + 1, MediaType::Series))
                        }
                    })
                    .collect();
                Ok(TraktItemsPage {
                    items,
                    raw_count,
                    page_count: Some(1),
                })
            }
            TraktUserFeed::Collection => {
                let mut url = match clean_user {
                    Some(u) => self.build_url_segments(&["users", u, "collection", seg])?,
                    None => self.build_url_segments(&["sync", "collection", seg])?,
                };
                url.query_pairs_mut().append_pair("extended", "full");
                let (bytes, _) = self
                    .get_bytes(&url, access_token, DEFAULT_MAX_RESPONSE_BYTES)
                    .await?;
                let rows: Vec<RawChartWrapper> = serde_json::from_slice(&bytes)
                    .context("Failed parsing Trakt collection feed")?;
                let raw_count = rows.len();
                let items = rows
                    .into_iter()
                    .enumerate()
                    .filter_map(|(idx, w)| match media {
                        TraktMediaKind::Movie => {
                            w.movie.and_then(|m| m.into_item(idx as i32 + 1, MediaType::Movie))
                        }
                        TraktMediaKind::Show => {
                            w.show.and_then(|s| s.into_item(idx as i32 + 1, MediaType::Series))
                        }
                    })
                    .collect();
                Ok(TraktItemsPage {
                    items,
                    raw_count,
                    page_count: Some(1),
                })
            }
            TraktUserFeed::Recommendations => {
                let tok = access_token
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!("Trakt recommendations require OAuth authentication")
                    })?;
                let path = format!("/recommendations/{seg}");
                let mut url = self.build_url(&path)?;
                url.query_pairs_mut()
                    .append_pair("extended", "full")
                    .append_pair("limit", &limit.clamp(1, 100).to_string());
                let (bytes, _) = self
                    .get_bytes(&url, Some(tok), DEFAULT_MAX_RESPONSE_BYTES)
                    .await?;
                let rows: Vec<RawTraktMedia> = serde_json::from_slice(&bytes)
                    .context("Failed parsing Trakt recommendations")?;
                let raw_count = rows.len();
                let items = rows
                    .into_iter()
                    .enumerate()
                    .filter_map(|(idx, m)| m.into_item(idx as i32 + 1, media.to_domain()))
                    .collect();
                Ok(TraktItemsPage {
                    items,
                    raw_count,
                    page_count: Some(1),
                })
            }
        }
    }
}

fn parse_mixed_list_entries(
    bytes: &[u8],
    page: u32,
    limit: u32,
    page_count: Option<u32>,
) -> Result<TraktItemsPage> {
    let rows: Vec<RawListEntry> =
        serde_json::from_slice(bytes).context("Failed parsing Trakt list items response")?;
    let raw_count = rows.len();
    let rank_offset = (page.saturating_sub(1) as i32).saturating_mul(limit as i32);
    let items = rows
        .into_iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            let rank = entry.rank.unwrap_or(rank_offset + idx as i32 + 1);
            match entry.entry_type.as_deref() {
                Some("movie") => entry.movie.and_then(|m| m.into_item(rank, MediaType::Movie)),
                Some("show") => entry.show.and_then(|s| s.into_item(rank, MediaType::Series)),
                // Skip explicit non-title entries (`season`, `episode`, `person`) even though
                // Trakt includes the parent `show` object on season/episode watchlist items.
                Some(_) => None,
                None => {
                    if let Some(m) = entry.movie {
                        m.into_item(rank, MediaType::Movie)
                    } else if let Some(s) = entry.show {
                        s.into_item(rank, MediaType::Series)
                    } else {
                        None
                    }
                }
            }
        })
        .collect();
    Ok(TraktItemsPage {
        items,
        raw_count,
        page_count,
    })
}


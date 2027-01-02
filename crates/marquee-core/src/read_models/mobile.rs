//! Strictly read-only (`ReadDb`) projections for native mobile companion apps.
//!
//! Owns `ReadModelService::resolve_mobile_url` (deterministic zero-SSRF URL parsing for OS Share
//! Sheets) and `ReadModelService::get_mobile_home` (single-round-trip permission-scoped summary).
//! Does *not* perform outbound HTTP requests to caller-supplied URLs or mutate database state.
//! Invariants: all queries target `DbPools::read()`; `admin_summary` fields are strictly gated by
//! the caller's live permissions; `in_flight_requests` omit tracker/indexer/client fields.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::Serialize;
use url::Url;

use marquee_db::entities::{
    anime_id_mappings, media_artwork, media_external_ids, media_issues, media_items,
    media_requests, outbox_events, retention_candidates, tracked_downloads, user_notifications,
    version_targets,
};
use marquee_domain::{MediaItemId, OutboxState};

use crate::auth::AuthPrincipal;
use crate::error::CoreError;

use super::ReadModelService;
use super::types::CalendarEntryView;

#[derive(Debug, Clone, Serialize)]
pub struct MobileResolvedUrlView {
    pub matched: bool,
    pub source: Option<String>,
    pub media_type: Option<String>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub anilist_id: Option<i32>,
    pub media_item_id: Option<String>,
    pub title: Option<String>,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub in_library: bool,
    pub targets_count: u64,
    pub request_status: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MobileInFlightRequestView {
    pub id: String,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub status: String,
    pub media_item_id: Option<String>,
    pub poster_url: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MobileLeavingSoonView {
    pub id: String,
    pub media_item_id: String,
    pub version_target_id: String,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub scheduled_action_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MobileAdminSummaryView {
    pub pending_requests_count: Option<u64>,
    pub open_issues_count: Option<u64>,
    pub queue_active_count: Option<u64>,
    pub queue_failed_count: Option<u64>,
    pub dead_outbox_count: Option<u64>,
    pub health_warning_count: Option<u64>,
    pub active_streams_count: Option<u64>,
    pub active_transcode_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MobileHomeView {
    pub in_flight_requests: Vec<MobileInFlightRequestView>,
    pub leaving_soon: Vec<MobileLeavingSoonView>,
    pub upcoming_calendar: Vec<CalendarEntryView>,
    pub unread_notifications_count: u64,
    pub admin_summary: Option<MobileAdminSummaryView>,
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedShareUrl {
    MarqueeMediaId(i64),
    Imdb(String),
    Tmdb { media_type: &'static str, id: i32 },
    Tvdb { media_type: &'static str, id: i32 },
    AniList(i32),
    Mal(i32),
    TraktSlug { media_type: &'static str, title: String },
    TvdbSlug { media_type: &'static str, title: String },
    LetterboxdSlug { title: String },
}

fn slug_to_title(slug: &str) -> Option<String> {
    let clean = slug.trim().trim_matches('/');
    if clean.is_empty() || clean.len() > 200 {
        return None;
    }
    let words: Vec<&str> = clean.split('-').filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return None;
    }
    Some(words.join(" "))
}

fn parse_share_url(raw: &str) -> Option<ParsedShareUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(trimmed).ok()?;
    let scheme = url.scheme().to_ascii_lowercase();

    if scheme == "marquee" {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let segs: Vec<&str> = url.path_segments().map(|s| s.filter(|p| !p.is_empty()).collect()).unwrap_or_default();
        if host == "media"
            && let Some(first) = segs.first()
            && let Ok(id) = first.parse::<i64>()
            && id > 0
        {
            return Some(ParsedShareUrl::MarqueeMediaId(id));
        }
        return None;
    }

    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }

    let host = url
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let host_bare = host.strip_prefix("www.").unwrap_or(&host);
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    match host_bare {
        "imdb.com" | "m.imdb.com" => {
            if segs.len() >= 2 && segs[0] == "title" {
                let id = segs[1];
                if let Some(digits) = id.strip_prefix("tt")
                    && (6..=12).contains(&digits.len())
                    && digits.bytes().all(|b| b.is_ascii_digit())
                {
                    return Some(ParsedShareUrl::Imdb(id.to_string()));
                }
            }
            None
        }
        "themoviedb.org" => {
            if segs.len() >= 2 && matches!(segs[0], "movie" | "tv") {
                let digits = segs[1].split('-').next().unwrap_or("");
                if !digits.is_empty()
                    && digits.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(id) = digits.parse::<i32>()
                    && id > 0
                {
                    let mt = if segs[0] == "tv" { "series" } else { "movie" };
                    return Some(ParsedShareUrl::Tmdb { media_type: mt, id });
                }
            }
            None
        }
        "thetvdb.com" => {
            let mt = if segs.first() == Some(&"movies") {
                "movie"
            } else if segs.first() == Some(&"series") {
                "series"
            } else {
                return None;
            };
            if let Some((_, val)) = url.query_pairs().find(|(k, _)| k.eq_ignore_ascii_case("id"))
                && let Ok(id) = val.parse::<i32>()
                && id > 0
            {
                return Some(ParsedShareUrl::Tvdb { media_type: mt, id });
            }
            if segs.len() >= 2
                && segs[1].bytes().all(|b| b.is_ascii_digit())
                && let Ok(id) = segs[1].parse::<i32>()
                && id > 0
            {
                return Some(ParsedShareUrl::Tvdb { media_type: mt, id });
            }
            if segs.len() >= 2
                && segs[1]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                let title = slug_to_title(segs[1])?;
                return Some(ParsedShareUrl::TvdbSlug {
                    media_type: mt,
                    title,
                });
            }
            None
        }
        "anilist.co" => {
            if segs.len() >= 2
                && segs[0] == "anime"
                && segs[1].bytes().all(|b| b.is_ascii_digit())
                && let Ok(id) = segs[1].parse::<i32>()
                && id > 0
            {
                return Some(ParsedShareUrl::AniList(id));
            }
            None
        }
        "myanimelist.net" => {
            if segs.len() >= 2
                && segs[0] == "anime"
                && segs[1].bytes().all(|b| b.is_ascii_digit())
                && let Ok(id) = segs[1].parse::<i32>()
                && id > 0
            {
                return Some(ParsedShareUrl::Mal(id));
            }
            None
        }
        "trakt.tv" => {
            if segs.len() >= 2
                && matches!(segs[0], "movies" | "shows")
                && segs[1]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                let mt = if segs[0] == "shows" { "series" } else { "movie" };
                let title = slug_to_title(segs[1])?;
                return Some(ParsedShareUrl::TraktSlug {
                    media_type: mt,
                    title,
                });
            }
            None
        }
        "letterboxd.com" => {
            if segs.len() >= 2
                && segs[0] == "film"
                && segs[1]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                let title = slug_to_title(segs[1])?;
                return Some(ParsedShareUrl::LetterboxdSlug { title });
            }
            None
        }
        _ => None,
    }
}

fn empty_resolved(source: Option<&str>) -> MobileResolvedUrlView {
    MobileResolvedUrlView {
        matched: false,
        source: source.map(str::to_string),
        media_type: None,
        tmdb_id: None,
        tvdb_id: None,
        imdb_id: None,
        anilist_id: None,
        media_item_id: None,
        title: None,
        year: None,
        poster_url: None,
        in_library: false,
        targets_count: 0,
        request_status: None,
    }
}

fn local_poster_url(media_item_id: i64, rev: Option<&str>, fallback: Option<&str>) -> Option<String> {
    if let Some(hash) = rev.filter(|h| !h.is_empty()) {
        let short: String = hash.chars().take(12).collect();
        return Some(format!(
            "/api/v1/artwork/media/{media_item_id}/poster?size=250&v={short}"
        ));
    }
    fallback.map(str::to_string)
}

async fn load_poster_revs(
    conn: &sea_orm::DatabaseConnection,
    media_ids: &[i64],
) -> HashMap<i64, String> {
    if media_ids.is_empty() {
        return HashMap::new();
    }
    let rows = media_artwork::Entity::find()
        .filter(media_artwork::Column::MediaItemId.is_in(media_ids.to_vec()))
        .filter(media_artwork::Column::Kind.eq("poster"))
        .filter(media_artwork::Column::State.eq("cached"))
        .all(conn)
        .await
        .unwrap_or_default();
    let mut map = HashMap::with_capacity(rows.len());
    for row in rows {
        if let (Some(mid), Some(hash)) = (row.media_item_id, row.content_hash) {
            map.insert(mid, hash);
        }
    }
    map
}

async fn find_local_media_by_external_id(
    conn: &sea_orm::DatabaseConnection,
    provider: &str,
    external_id: &str,
    media_type_hint: Option<&str>,
) -> Result<Option<i64>, CoreError> {
    let matches = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::Provider.eq(provider))
        .filter(media_external_ids::Column::ExternalId.eq(external_id))
        .limit(8)
        .all(conn)
        .await?;
    if matches.is_empty() {
        return Ok(None);
    }
    let Some(hint) = media_type_hint else {
        return Ok(matches.into_iter().next().map(|e| e.media_item_id));
    };
    let ids: Vec<i64> = matches.iter().map(|m| m.media_item_id).collect();
    let items = media_items::Entity::find()
        .filter(media_items::Column::Id.is_in(ids))
        .all(conn)
        .await?;
    Ok(items
        .into_iter()
        .find(|item| match hint {
            "movie" => item.media_type == "movie",
            "series" | "anime" => matches!(item.media_type.as_str(), "series" | "anime"),
            _ => true,
        })
        .map(|item| item.id))
}

async fn lookup_scoped_request_status(
    conn: &sea_orm::DatabaseConnection,
    principal: &AuthPrincipal,
    media_item_id: Option<i64>,
    tmdb_and_type: Option<(i32, &str)>,
) -> Result<Option<String>, CoreError> {
    let can_create = principal.has_permission("requests.create");
    let can_manage = principal.has_permission("requests.manage");
    if !can_create && !can_manage {
        return Ok(None);
    }
    let mut q = media_requests::Entity::find();
    if !can_manage {
        q = q.filter(media_requests::Column::UserId.eq(principal.user_id.to_string()));
    }
    if let Some(mid) = media_item_id {
        q = q.filter(media_requests::Column::MediaItemId.eq(mid));
    } else if let Some((tid, mt)) = tmdb_and_type {
        q = q.filter(media_requests::Column::TmdbId.eq(tid));
        if mt == "movie" {
            q = q.filter(media_requests::Column::MediaType.eq("movie"));
        } else {
            q = q.filter(media_requests::Column::MediaType.is_in(["series", "anime"]));
        }
    } else {
        return Ok(None);
    }
    Ok(q.order_by_desc(media_requests::Column::UpdatedAt)
        .one(conn)
        .await?
        .map(|r| r.status))
}

impl ReadModelService {
    /// Resolves a shared external media URL deterministically without fetching it over HTTP.
    /// Scopes `request_status` strictly to the calling `principal`'s permissions and matches
    /// local external IDs with media-type awareness to prevent movie/series numeric ID collisions.
    pub async fn resolve_mobile_url(
        &self,
        principal: &AuthPrincipal,
        raw_url: &str,
    ) -> Result<MobileResolvedUrlView, CoreError> {
        let Some(parsed) = parse_share_url(raw_url) else {
            return Ok(empty_resolved(None));
        };
        let conn = self.db.read().conn();

        struct ResolvedIds {
            source: &'static str,
            local_item_id: Option<i64>,
            tmdb_id: Option<i32>,
            tvdb_id: Option<i32>,
            imdb_id: Option<String>,
            anilist_id: Option<i32>,
            media_type_hint: Option<&'static str>,
            fallback_query: Option<String>,
        }

        let ids = match parsed {
            ParsedShareUrl::MarqueeMediaId(id) => ResolvedIds {
                source: "marquee",
                local_item_id: Some(id),
                tmdb_id: None,
                tvdb_id: None,
                imdb_id: None,
                anilist_id: None,
                media_type_hint: None,
                fallback_query: None,
            },
            ParsedShareUrl::Imdb(id) => {
                let local_item_id =
                    find_local_media_by_external_id(conn, "imdb", &id, None).await?;
                ResolvedIds {
                    source: "imdb",
                    local_item_id,
                    tmdb_id: None,
                    tvdb_id: None,
                    imdb_id: Some(id),
                    anilist_id: None,
                    media_type_hint: None,
                    fallback_query: None,
                }
            }
            ParsedShareUrl::Tmdb { media_type, id } => {
                let provider = if media_type == "movie" {
                    "tmdb_movie"
                } else {
                    "tmdb_tv"
                };
                let local_item_id = find_local_media_by_external_id(
                    conn,
                    provider,
                    &id.to_string(),
                    Some(media_type),
                )
                .await?;
                ResolvedIds {
                    source: "tmdb",
                    local_item_id,
                    tmdb_id: Some(id),
                    tvdb_id: None,
                    imdb_id: None,
                    anilist_id: None,
                    media_type_hint: Some(media_type),
                    fallback_query: None,
                }
            }
            ParsedShareUrl::Tvdb { media_type, id } => {
                let local_item_id = find_local_media_by_external_id(
                    conn,
                    "tvdb",
                    &id.to_string(),
                    Some(media_type),
                )
                .await?;
                ResolvedIds {
                    source: "tvdb",
                    local_item_id,
                    tmdb_id: None,
                    tvdb_id: Some(id),
                    imdb_id: None,
                    anilist_id: None,
                    media_type_hint: Some(media_type),
                    fallback_query: None,
                }
            }
            ParsedShareUrl::AniList(id) => {
                let map = anime_id_mappings::Entity::find()
                    .filter(anime_id_mappings::Column::AnilistId.eq(id))
                    .one(conn)
                    .await?;
                let (m_tmdb, m_tvdb, m_imdb) = map
                    .map(|m| (m.tmdb_id, m.tvdb_id, m.imdb_id))
                    .unwrap_or((None, None, None));
                let local = if let Some(tid) = m_tmdb {
                    let tid_str = tid.to_string();
                    match find_local_media_by_external_id(conn, "tmdb_tv", &tid_str, Some("anime"))
                        .await?
                    {
                        Some(id) => Some(id),
                        None => {
                            find_local_media_by_external_id(conn, "tmdb_movie", &tid_str, None)
                                .await?
                        }
                    }
                } else {
                    None
                };
                ResolvedIds {
                    source: "anilist",
                    local_item_id: local,
                    tmdb_id: m_tmdb,
                    tvdb_id: m_tvdb,
                    imdb_id: m_imdb,
                    anilist_id: Some(id),
                    media_type_hint: Some("anime"),
                    fallback_query: None,
                }
            }
            ParsedShareUrl::Mal(id) => {
                let map = anime_id_mappings::Entity::find()
                    .filter(anime_id_mappings::Column::MalId.eq(id))
                    .one(conn)
                    .await?;
                let (m_tmdb, m_tvdb, m_imdb, m_ani) = map
                    .map(|m| (m.tmdb_id, m.tvdb_id, m.imdb_id, m.anilist_id))
                    .unwrap_or((None, None, None, None));
                let local = if let Some(tid) = m_tmdb {
                    let tid_str = tid.to_string();
                    match find_local_media_by_external_id(conn, "tmdb_tv", &tid_str, Some("anime"))
                        .await?
                    {
                        Some(id) => Some(id),
                        None => {
                            find_local_media_by_external_id(conn, "tmdb_movie", &tid_str, None)
                                .await?
                        }
                    }
                } else {
                    None
                };
                ResolvedIds {
                    source: "myanimelist",
                    local_item_id: local,
                    tmdb_id: m_tmdb,
                    tvdb_id: m_tvdb,
                    imdb_id: m_imdb,
                    anilist_id: m_ani,
                    media_type_hint: Some("anime"),
                    fallback_query: None,
                }
            }
            ParsedShareUrl::TraktSlug { media_type, title } => ResolvedIds {
                source: "trakt",
                local_item_id: None,
                tmdb_id: None,
                tvdb_id: None,
                imdb_id: None,
                anilist_id: None,
                media_type_hint: Some(media_type),
                fallback_query: Some(title),
            },
            ParsedShareUrl::TvdbSlug { media_type, title } => ResolvedIds {
                source: "tvdb",
                local_item_id: None,
                tmdb_id: None,
                tvdb_id: None,
                imdb_id: None,
                anilist_id: None,
                media_type_hint: Some(media_type),
                fallback_query: Some(title),
            },
            ParsedShareUrl::LetterboxdSlug { title } => ResolvedIds {
                source: "letterboxd",
                local_item_id: None,
                tmdb_id: None,
                tvdb_id: None,
                imdb_id: None,
                anilist_id: None,
                media_type_hint: Some("movie"),
                fallback_query: Some(title),
            },
        };
        let ResolvedIds {
            source,
            local_item_id,
            mut tmdb_id,
            mut tvdb_id,
            mut imdb_id,
            anilist_id,
            media_type_hint,
            fallback_query,
        } = ids;

        if let Some(mid) = local_item_id
            && let Some(item) = media_items::Entity::find_by_id(mid).one(conn).await?
        {
            let exts = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.eq(mid))
                .all(conn)
                .await?;
            for e in exts {
                match e.provider.as_str() {
                    "tmdb_movie" | "tmdb_tv" if tmdb_id.is_none() => {
                        tmdb_id = e.external_id.parse().ok()
                    }
                    "tvdb" if tvdb_id.is_none() => tvdb_id = e.external_id.parse().ok(),
                    "imdb" if imdb_id.is_none() => imdb_id = Some(e.external_id),
                    _ => {}
                }
            }
            let targets_count = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(mid))
                .count(conn)
                .await?;
            let revs = load_poster_revs(conn, &[mid]).await;
            let request_status =
                lookup_scoped_request_status(conn, principal, Some(mid), None).await?;
            return Ok(MobileResolvedUrlView {
                matched: true,
                source: Some(source.to_string()),
                media_type: Some(item.media_type),
                tmdb_id,
                tvdb_id,
                imdb_id,
                anilist_id,
                media_item_id: Some(MediaItemId::new(mid).to_string()),
                title: Some(item.title),
                year: item.year,
                poster_url: local_poster_url(
                    mid,
                    revs.get(&mid).map(String::as_str),
                    item.poster_url.as_deref(),
                ),
                in_library: targets_count > 0,
                targets_count,
                request_status,
            });
        }

        // Fall back to configured TMDB metadata client when item is not yet in local DB.
        if let Ok(tmdb) = self.settings.tmdb_client().await {
            let candidate = if let Some(ref imdb) = imdb_id {
                if let Ok(Some(m)) = tmdb.find_movie_by_imdb_id(imdb).await {
                    Some(("movie", m.tmdb_id, m.title, m.year, m.poster_url))
                } else if let Ok(Some(t)) = tmdb.find_tv_by_imdb_id(imdb).await {
                    Some(("series", t.tmdb_id, t.title, t.year, t.poster_url))
                } else {
                    None
                }
            } else if let Some(tvdb) = tvdb_id {
                tmdb.find_tv_by_tvdb_id(tvdb)
                    .await
                    .ok()
                    .flatten()
                    .map(|t| ("series", t.tmdb_id, t.title, t.year, t.poster_url))
            } else if let Some(tid) = tmdb_id {
                match media_type_hint {
                    Some("series") | Some("anime") => tmdb
                        .tv_details(tid)
                        .await
                        .ok()
                        .map(|d| ("series", d.tmdb_id, d.title, d.year, d.poster_url)),
                    _ => tmdb
                        .movie_details(tid)
                        .await
                        .ok()
                        .map(|d| ("movie", d.tmdb_id, d.title, d.year, d.poster_url)),
                }
            } else if let Some(ref q) = fallback_query {
                match media_type_hint {
                    Some("series") => tmdb
                        .search_tv(q, None)
                        .await
                        .ok()
                        .and_then(|v| v.into_iter().next())
                        .map(|t| ("series", t.tmdb_id, t.title, t.year, t.poster_url)),
                    _ => tmdb
                        .search_movie(q, None)
                        .await
                        .ok()
                        .and_then(|v| v.into_iter().next())
                        .map(|m| ("movie", m.tmdb_id, m.title, m.year, m.poster_url)),
                }
            } else {
                None
            };

            if let Some((mt, tid, title, year, poster_url)) = candidate {
                let req_status =
                    lookup_scoped_request_status(conn, principal, None, Some((tid, mt))).await?;
                return Ok(MobileResolvedUrlView {
                    matched: true,
                    source: Some(source.to_string()),
                    media_type: Some(mt.to_string()),
                    tmdb_id: Some(tid),
                    tvdb_id,
                    imdb_id,
                    anilist_id,
                    media_item_id: None,
                    title: Some(title),
                    year,
                    poster_url,
                    in_library: false,
                    targets_count: 0,
                    request_status: req_status,
                });
            }
        }

        // Return extracted external IDs even if offline/unconfigured.
        let has_id = tmdb_id.is_some() || tvdb_id.is_some() || imdb_id.is_some() || anilist_id.is_some();
        Ok(MobileResolvedUrlView {
            matched: has_id,
            source: Some(source.to_string()),
            media_type: media_type_hint.map(str::to_string),
            tmdb_id,
            tvdb_id,
            imdb_id,
            anilist_id,
            media_item_id: None,
            title: None,
            year: None,
            poster_url: None,
            in_library: false,
            targets_count: 0,
            request_status: None,
        })
    }

    /// Returns a permission-scoped single-round-trip home summary for native mobile clients.
    pub async fn get_mobile_home(
        &self,
        principal: &AuthPrincipal,
        health_warning_count: Option<u64>,
        activity_counts: Option<(u64, u64)>,
    ) -> Result<MobileHomeView, CoreError> {
        let conn = self.db.read().conn();
        let can_view_library = principal.has_permission("library.view");
        let can_view_calendar = principal.has_permission("calendar.view");
        let can_manage_requests = principal.has_permission("requests.manage");
        let can_create_requests = principal.has_permission("requests.create");
        let can_view_queue = principal.has_permission("queue.view");
        let can_view_system = principal.has_permission("system.settings");

        // 1. In-flight requests (sanitized: strictly omits tracker/indexer/client fields).
        let in_flight_requests = if can_create_requests || can_manage_requests {
            let mut q = media_requests::Entity::find()
                .filter(
                    media_requests::Column::Status.is_in([
                        "pending",
                        "approved",
                        "processing",
                        "partially_available",
                    ]),
                )
                .order_by_desc(media_requests::Column::UpdatedAt)
                .limit(10);
            if !can_manage_requests {
                q = q.filter(media_requests::Column::UserId.eq(principal.user_id.to_string()));
            }
            let rows = q.all(conn).await?;
            let media_ids: Vec<i64> = rows.iter().filter_map(|r| r.media_item_id).collect();
            let revs = load_poster_revs(conn, &media_ids).await;
            rows.into_iter()
                .map(|r| {
                    let poster = match r.media_item_id {
                        Some(mid) => local_poster_url(
                            mid,
                            revs.get(&mid).map(String::as_str),
                            r.poster_url.as_deref(),
                        ),
                        None => r.poster_url,
                    };
                    MobileInFlightRequestView {
                        id: r.id.to_string(),
                        media_type: r.media_type,
                        title: r.title,
                        year: r.year,
                        status: r.status,
                        media_item_id: r.media_item_id.map(|id| id.to_string()),
                        poster_url: poster,
                        updated_at: r.updated_at.with_timezone(&Utc),
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        // 2. Leaving Soon retention shelf.
        let leaving_soon = if can_view_library {
            let rows = retention_candidates::Entity::find()
                .filter(retention_candidates::Column::State.eq("leaving_soon"))
                .order_by_asc(retention_candidates::Column::ScheduledActionAt)
                .limit(10)
                .all(conn)
                .await?;
            let media_ids: Vec<i64> = rows.iter().map(|r| r.media_item_id).collect();
            let items = super::fetch_media_items_by_ids(conn, &media_ids).await?;
            let revs = load_poster_revs(conn, &media_ids).await;
            rows.into_iter()
                .filter_map(|r| {
                    let item = items.get(&r.media_item_id)?;
                    Some(MobileLeavingSoonView {
                        id: r.id.to_string(),
                        media_item_id: r.media_item_id.to_string(),
                        version_target_id: r.version_target_id.to_string(),
                        title: item.title.clone(),
                        year: item.year,
                        poster_url: local_poster_url(
                            r.media_item_id,
                            revs.get(&r.media_item_id).map(String::as_str),
                            item.poster_url.as_deref(),
                        ),
                        scheduled_action_at: r.scheduled_action_at.with_timezone(&Utc),
                    })
                })
                .collect()
        } else {
            Vec::new()
        };

        // 3. Upcoming 7-day calendar window.
        let upcoming_calendar = if can_view_calendar {
            let today = Utc::now().date_naive();
            let end = today + Duration::days(7);
            let mut entries = self.calendar(today, end, false).await?;
            entries.truncate(15);
            entries
        } else {
            Vec::new()
        };

        // 4. Role-gated admin badge counts.
        let admin_summary = if can_manage_requests || can_view_queue || can_view_system {
            let pending_requests_count = if can_manage_requests {
                Some(
                    media_requests::Entity::find()
                        .filter(media_requests::Column::Status.eq("pending"))
                        .count(conn)
                        .await?,
                )
            } else {
                None
            };
            let open_issues_count = if can_manage_requests {
                Some(
                    media_issues::Entity::find()
                        .filter(media_issues::Column::Status.is_in(["open", "remediating"]))
                        .count(conn)
                        .await?,
                )
            } else {
                None
            };
            let (queue_active_count, queue_failed_count) = if can_view_queue {
                let active = tracked_downloads::Entity::find()
                    .filter(tracked_downloads::Column::State.is_in([
                        "queued",
                        "downloading",
                        "completed",
                        "importing",
                    ]))
                    .count(conn)
                    .await?;
                let failed = tracked_downloads::Entity::find()
                    .filter(tracked_downloads::Column::State.is_in(["failed", "warning"]))
                    .count(conn)
                    .await?;
                (Some(active), Some(failed))
            } else {
                (None, None)
            };
            let dead_outbox_count = if can_view_system {
                Some(
                    outbox_events::Entity::find()
                        .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
                        .count(conn)
                        .await?,
                )
            } else {
                None
            };
            Some(MobileAdminSummaryView {
                pending_requests_count,
                open_issues_count,
                queue_active_count,
                queue_failed_count,
                dead_outbox_count,
                health_warning_count: if can_view_system {
                    health_warning_count
                } else {
                    None
                },
                active_streams_count: if can_view_queue {
                    activity_counts.map(|(active, _)| active)
                } else {
                    None
                },
                active_transcode_count: if can_view_queue {
                    activity_counts.map(|(_, tc)| tc)
                } else {
                    None
                },
            })
        } else {
            None
        };

        let unread_notifications_count = user_notifications::Entity::find()
            .filter(user_notifications::Column::UserId.eq(principal.user_id.to_string()))
            .filter(user_notifications::Column::ReadAt.is_null())
            .count(conn)
            .await?;

        Ok(MobileHomeView {
            in_flight_requests,
            leaving_soon,
            upcoming_calendar,
            unread_notifications_count,
            admin_summary,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_share_url_covers_supported_providers_and_rejects_arbitrary_urls() {
        assert_eq!(
            parse_share_url("https://www.imdb.com/title/tt15239678/?ref_=fn_al_tt_1"),
            Some(ParsedShareUrl::Imdb("tt15239678".to_string()))
        );
        assert_eq!(
            parse_share_url("https://www.themoviedb.org/movie/693134-dune-part-two"),
            Some(ParsedShareUrl::Tmdb {
                media_type: "movie",
                id: 693134,
            })
        );
        assert_eq!(
            parse_share_url("https://www.themoviedb.org/tv/1396-breaking-bad"),
            Some(ParsedShareUrl::Tmdb {
                media_type: "series",
                id: 1396,
            })
        );
        assert_eq!(
            parse_share_url("https://anilist.co/anime/21/One-Piece/"),
            Some(ParsedShareUrl::AniList(21))
        );
        assert_eq!(
            parse_share_url("https://myanimelist.net/anime/5114/Fullmetal_Alchemist"),
            Some(ParsedShareUrl::Mal(5114))
        );
        assert_eq!(
            parse_share_url("marquee://media/412"),
            Some(ParsedShareUrl::MarqueeMediaId(412))
        );
        assert_eq!(
            parse_share_url("https://letterboxd.com/film/dune-part-two/"),
            Some(ParsedShareUrl::LetterboxdSlug {
                title: "dune part two".to_string(),
            })
        );
        assert_eq!(
            parse_share_url("http://169.254.169.254/latest/meta-data/"),
            None
        );
        assert_eq!(parse_share_url("https://evil.example/movie/123"), None);
    }
}

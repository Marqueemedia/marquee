//! External ID & poster resolution for Import List syncs (local cache first, bounded TMDB fallback).
//!
//! Owns [`ResolvedListItem`], [`ResolveOutcome`], [`LocalListResolutionCache`],
//! [`load_local_resolution_cache`], and [`resolve_external_items`]. Does *not* own provider HTTP
//! fetching or DB snapshot writes (`import_lists::sync`).
//! Invariants: local lookups run read-only in 500-ID chunks before spending TMDB budgets;
//! `unresolved_count` tracks dropped items so reconciliation never prunes incomplete syncs.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use marquee_db::entities::{anime_id_mappings, import_list_items, media_external_ids};
use marquee_domain::{ImportListId, MediaType};
use marquee_integrations::ExternalListItem;
use marquee_integrations::metadata::TmdbClient;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;

const MAX_EXTERNAL_ID_LOOKUPS_PER_SYNC: usize = 25;
const MAX_POSTER_ENRICHMENTS_PER_SYNC: usize = 25;
const DB_IN_CHUNK_SIZE: usize = 500;

pub(super) struct ResolvedListItem {
    pub rank: i32,
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub overview: Option<String>,
    pub vote_average: Option<f64>,
    pub score: Option<f64>,
}

pub(super) struct CachedItemMeta {
    pub title: String,
    pub year: Option<i32>,
}

#[derive(Default)]
pub(super) struct LocalListResolutionCache {
    pub posters: HashMap<(MediaType, i32), String>,
    pub item_meta: HashMap<(MediaType, i32), CachedItemMeta>,
    pub imdb_to_tmdb: HashMap<(MediaType, String), i32>,
    pub tvdb_to_tmdb: HashMap<(MediaType, i32), i32>,
    pub anilist_to_tmdb: HashMap<(MediaType, i32), i32>,
    pub mal_to_tmdb: HashMap<(MediaType, i32), i32>,
    pub anilist_to_fallback: HashMap<i32, (Option<i32>, Option<String>)>,
    pub mal_to_fallback: HashMap<i32, (Option<i32>, Option<String>)>,
}

/// Preloads previously resolved external IDs (`imdb_id` / `tvdb_id` → `tmdb_id`) and sanitized
/// posters from this list's cached `import_list_items` snapshot plus the local catalog (`ReadDb`).
pub(super) async fn load_local_resolution_cache(
    conn: &DatabaseConnection,
    list_id: ImportListId,
    raw_items: &[ExternalListItem],
) -> Result<LocalListResolutionCache, CoreError> {
    let mut cache = LocalListResolutionCache::default();

    // 1. Existing cached snapshot rows for this import list (posters + previously resolved IDs).
    let prev_rows = import_list_items::Entity::find()
        .filter(import_list_items::Column::ImportListId.eq(list_id.as_i64()))
        .all(conn)
        .await?;
    for row in prev_rows {
        let Ok(mt) = MediaType::from_str(&row.media_type) else {
            continue;
        };
        if row.tmdb_id > 0 {
            if let Some(clean) = crate::sanitize_poster_url(row.poster_url.as_deref()) {
                cache.posters.insert((mt, row.tmdb_id), clean);
            }
            if !row.title.trim().is_empty() && row.title != "Untitled" {
                cache
                    .item_meta
                    .entry((mt, row.tmdb_id))
                    .or_insert(CachedItemMeta {
                        title: row.title,
                        year: row.year,
                    });
            }
            if let Some(ref imdb) = row.imdb_id {
                let norm = imdb.trim().to_ascii_lowercase();
                if !norm.is_empty() {
                    cache.imdb_to_tmdb.entry((mt, norm)).or_insert(row.tmdb_id);
                }
            }
            if let Some(tvdb) = row.tvdb_id.filter(|&v| v > 0) {
                cache.tvdb_to_tmdb.entry((mt, tvdb)).or_insert(row.tmdb_id);
            }
        }
    }

    // 2. Local catalog `media_external_ids` cross-lookup for items lacking a `tmdb_id` and not
    //    already satisfied by this list's previous snapshot.
    let mut unresolved_imdbs: HashSet<String> = HashSet::new();
    let mut unresolved_tvdbs: HashSet<String> = HashSet::new();
    for item in raw_items {
        if item.tmdb_id.is_some_and(|v| v > 0) {
            continue;
        }
        if let Some(ref imdb) = item.imdb_id {
            let norm = imdb.trim().to_ascii_lowercase();
            if !norm.is_empty() && !cache.imdb_to_tmdb.contains_key(&(item.media_type, norm.clone()))
            {
                unresolved_imdbs.insert(norm);
            }
        }
        if matches!(item.media_type, MediaType::Series | MediaType::Anime)
            && let Some(tvdb) = item.tvdb_id.filter(|&v| v > 0)
            && !cache.tvdb_to_tmdb.contains_key(&(item.media_type, tvdb))
        {
            unresolved_tvdbs.insert(tvdb.to_string());
        }
    }

    let mut matched_media_ids: HashSet<i64> = HashSet::new();
    let mut imdb_by_media: HashMap<i64, Vec<String>> = HashMap::new();
    let mut tvdb_by_media: HashMap<i64, Vec<i32>> = HashMap::new();

    let imdb_vec: Vec<String> = unresolved_imdbs.into_iter().collect();
    for chunk in imdb_vec.chunks(DB_IN_CHUNK_SIZE) {
        let rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq("imdb"))
            .filter(media_external_ids::Column::ExternalId.is_in(chunk.iter().cloned()))
            .all(conn)
            .await?;
        for r in rows {
            matched_media_ids.insert(r.media_item_id);
            imdb_by_media
                .entry(r.media_item_id)
                .or_default()
                .push(r.external_id.trim().to_ascii_lowercase());
        }
    }

    let tvdb_vec: Vec<String> = unresolved_tvdbs.into_iter().collect();
    for chunk in tvdb_vec.chunks(DB_IN_CHUNK_SIZE) {
        let rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq("tvdb"))
            .filter(media_external_ids::Column::ExternalId.is_in(chunk.iter().cloned()))
            .all(conn)
            .await?;
        for r in rows {
            if let Ok(tvdb_id) = r.external_id.trim().parse::<i32>()
                && tvdb_id > 0
            {
                matched_media_ids.insert(r.media_item_id);
                tvdb_by_media
                    .entry(r.media_item_id)
                    .or_default()
                    .push(tvdb_id);
            }
        }
    }

    if !matched_media_ids.is_empty() {
        let media_ids_vec: Vec<i64> = matched_media_ids.into_iter().collect();
        for chunk in media_ids_vec.chunks(DB_IN_CHUNK_SIZE) {
            let tmdb_rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.iter().copied()))
                .filter(media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]))
                .all(conn)
                .await?;
            for r in tmdb_rows {
                let Ok(tid) = r.external_id.trim().parse::<i32>() else {
                    continue;
                };
                if tid <= 0 {
                    continue;
                }
                let media_types: &[MediaType] = if r.provider == "tmdb_movie" {
                    &[MediaType::Movie]
                } else {
                    &[MediaType::Series, MediaType::Anime]
                };
                if let Some(imdbs) = imdb_by_media.get(&r.media_item_id) {
                    for imdb in imdbs {
                        for &mt in media_types {
                            cache.imdb_to_tmdb.entry((mt, imdb.clone())).or_insert(tid);
                        }
                    }
                }
                if r.provider == "tmdb_tv"
                    && let Some(tvdbs) = tvdb_by_media.get(&r.media_item_id)
                {
                    for &tvdb in tvdbs {
                        for &mt in media_types {
                            cache.tvdb_to_tmdb.entry((mt, tvdb)).or_insert(tid);
                        }
                    }
                }
            }
        }
    }

    // 2b. Local `anime_id_mappings` cross-lookup for AniList / MyAnimeList IDs (0 network calls).
    let mut unresolved_anilists: HashSet<i32> = HashSet::new();
    let mut unresolved_mals: HashSet<i32> = HashSet::new();
    for item in raw_items {
        if item.tmdb_id.is_some_and(|v| v > 0) {
            continue;
        }
        if let Some(aid) = item.anilist_id.filter(|&v| v > 0) {
            unresolved_anilists.insert(aid);
        }
        if let Some(mid) = item.mal_id.filter(|&v| v > 0) {
            unresolved_mals.insert(mid);
        }
    }
    let anilist_vec: Vec<i32> = unresolved_anilists.into_iter().collect();
    for chunk in anilist_vec.chunks(DB_IN_CHUNK_SIZE) {
        let rows = anime_id_mappings::Entity::find()
            .filter(anime_id_mappings::Column::AnilistId.is_in(chunk.iter().copied()))
            .all(conn)
            .await?;
        for r in rows {
            let Some(aid) = r.anilist_id.filter(|&v| v > 0) else {
                continue;
            };
            let mts: &[MediaType] = if r.media_type.eq_ignore_ascii_case("movie") {
                &[MediaType::Movie]
            } else {
                &[MediaType::Anime, MediaType::Series]
            };
            if let Some(tid) = r.tmdb_id.filter(|&v| v > 0) {
                for &mt in mts {
                    cache.anilist_to_tmdb.entry((mt, aid)).or_insert(tid);
                }
            }
            if r.tvdb_id.is_some() || r.imdb_id.is_some() {
                cache
                    .anilist_to_fallback
                    .entry(aid)
                    .or_insert((r.tvdb_id.filter(|&v| v > 0), r.imdb_id));
            }
        }
    }
    let mal_vec: Vec<i32> = unresolved_mals.into_iter().collect();
    for chunk in mal_vec.chunks(DB_IN_CHUNK_SIZE) {
        let rows = anime_id_mappings::Entity::find()
            .filter(anime_id_mappings::Column::MalId.is_in(chunk.iter().copied()))
            .all(conn)
            .await?;
        for r in rows {
            let Some(mid) = r.mal_id.filter(|&v| v > 0) else {
                continue;
            };
            let mts: &[MediaType] = if r.media_type.eq_ignore_ascii_case("movie") {
                &[MediaType::Movie]
            } else {
                &[MediaType::Anime, MediaType::Series]
            };
            if let Some(tid) = r.tmdb_id.filter(|&v| v > 0) {
                for &mt in mts {
                    cache.mal_to_tmdb.entry((mt, mid)).or_insert(tid);
                }
            }
            if r.tvdb_id.is_some() || r.imdb_id.is_some() {
                cache
                    .mal_to_fallback
                    .entry(mid)
                    .or_insert((r.tvdb_id.filter(|&v| v > 0), r.imdb_id));
            }
        }
    }

    // 3. Local catalog posters keyed strictly by direct + locally resolved TMDB IDs.
    let mut known_tmdb_ids: Vec<i32> = raw_items
        .iter()
        .filter_map(|i| i.tmdb_id.filter(|&v| v > 0))
        .collect();
    known_tmdb_ids.extend(cache.imdb_to_tmdb.values().copied());
    known_tmdb_ids.extend(cache.tvdb_to_tmdb.values().copied());
    known_tmdb_ids.extend(cache.anilist_to_tmdb.values().copied());
    known_tmdb_ids.extend(cache.mal_to_tmdb.values().copied());
    crate::catalog::load_known_catalog_posters(conn, &known_tmdb_ids, &mut cache.posters).await?;

    Ok(cache)
}

pub(super) struct ResolveOutcome {
    pub items: Vec<ResolvedListItem>,
    pub unresolved_count: usize,
}

/// Resolves raw provider items into deduplicated [`ResolvedListItem`]s using `cache` first and
/// bounded TMDB lookups second. Returns `None` if cancelled mid-loop so callers never overwrite
/// an existing cached snapshot with a truncated prefix.
pub(super) async fn resolve_external_items(
    raw_items: Vec<ExternalListItem>,
    cache: &LocalListResolutionCache,
    tmdb_client: Option<&TmdbClient>,
    cancel: &CancellationToken,
) -> Option<ResolveOutcome> {
    let mut external_lookups = 0usize;
    let mut poster_lookups = 0usize;
    let mut unresolved_count = 0usize;
    let mut resolved: Vec<ResolvedListItem> = Vec::with_capacity(raw_items.len());
    let mut seen_keys: HashSet<(MediaType, i32)> = HashSet::new();

    for item in raw_items {
        if cancel.is_cancelled() {
            return None;
        }
        let mut tmdb_id = item.tmdb_id.filter(|&v| v > 0);
        let mut imdb_id = item.imdb_id;
        let mut tvdb_id = item.tvdb_id;
        let mut poster_url = crate::sanitize_poster_url(item.poster_url.as_deref());
        let mut title = item.title;
        let mut year = item.year;

        // 1. Local cache resolution (0 external HTTP calls).
        if tmdb_id.is_none()
            && let Some(aid) = item.anilist_id.filter(|&v| v > 0)
        {
            if let Some(&cached_tid) = cache.anilist_to_tmdb.get(&(item.media_type, aid)) {
                tmdb_id = Some(cached_tid);
            } else if let Some((fb_tvdb, fb_imdb)) = cache.anilist_to_fallback.get(&aid) {
                if tvdb_id.is_none() {
                    tvdb_id = *fb_tvdb;
                }
                if imdb_id.is_none() {
                    imdb_id = fb_imdb.clone();
                }
            }
        }
        if tmdb_id.is_none()
            && let Some(mid) = item.mal_id.filter(|&v| v > 0)
        {
            if let Some(&cached_tid) = cache.mal_to_tmdb.get(&(item.media_type, mid)) {
                tmdb_id = Some(cached_tid);
            } else if let Some((fb_tvdb, fb_imdb)) = cache.mal_to_fallback.get(&mid) {
                if tvdb_id.is_none() {
                    tvdb_id = *fb_tvdb;
                }
                if imdb_id.is_none() {
                    imdb_id = fb_imdb.clone();
                }
            }
        }
        if tmdb_id.is_none()
            && let Some(ref imdb) = imdb_id
        {
            let norm = imdb.trim().to_ascii_lowercase();
            if let Some(&cached_tid) = cache.imdb_to_tmdb.get(&(item.media_type, norm)) {
                tmdb_id = Some(cached_tid);
            }
        }
        if tmdb_id.is_none()
            && matches!(item.media_type, MediaType::Series | MediaType::Anime)
            && let Some(tvdb) = tvdb_id.filter(|&v| v > 0)
            && let Some(&cached_tid) = cache.tvdb_to_tmdb.get(&(item.media_type, tvdb))
        {
            tmdb_id = Some(cached_tid);
        }

        // 2. Bounded TMDB `/find` resolution for still-unresolved IMDb/TVDB items.
        if tmdb_id.is_none()
            && let Some(imdb) = imdb_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            && external_lookups < MAX_EXTERNAL_ID_LOOKUPS_PER_SYNC
            && let Some(tmdb) = tmdb_client
        {
            external_lookups += 1;
            let found = match item.media_type {
                MediaType::Movie => tmdb.find_movie_by_imdb_id(imdb).await.ok().flatten(),
                MediaType::Series | MediaType::Anime => {
                    tmdb.find_tv_by_imdb_id(imdb).await.ok().flatten()
                }
            };
            if let Some(first) = found {
                tmdb_id = Some(first.tmdb_id);
                if poster_url.is_none() {
                    poster_url = crate::sanitize_poster_url(first.poster_url.as_deref());
                }
                if year.is_none() {
                    year = first.year;
                }
                if (title.trim().is_empty() || title == "Untitled") && !first.title.is_empty() {
                    title = first.title;
                }
            }
        }
        if tmdb_id.is_none()
            && matches!(item.media_type, MediaType::Series | MediaType::Anime)
            && let Some(tvdb) = tvdb_id.filter(|&v| v > 0)
            && external_lookups < MAX_EXTERNAL_ID_LOOKUPS_PER_SYNC
            && let Some(tmdb) = tmdb_client
        {
            external_lookups += 1;
            if let Some(first) = tmdb.find_tv_by_tvdb_id(tvdb).await.ok().flatten() {
                tmdb_id = Some(first.tmdb_id);
                if poster_url.is_none() {
                    poster_url = crate::sanitize_poster_url(first.poster_url.as_deref());
                }
                if year.is_none() {
                    year = first.year;
                }
                if (title.trim().is_empty() || title == "Untitled") && !first.title.is_empty() {
                    title = first.title;
                }
            }
        }

        let Some(tid) = tmdb_id else {
            unresolved_count += 1;
            continue;
        };
        if !seen_keys.insert((item.media_type, tid)) {
            continue;
        }
        if let Some(cached_meta) = cache.item_meta.get(&(item.media_type, tid)) {
            if (title.trim().is_empty() || title == "Untitled") && !cached_meta.title.is_empty() {
                title = cached_meta.title.clone();
            }
            if year.is_none() {
                year = cached_meta.year;
            }
        }
        if poster_url.is_none() {
            poster_url = cache.posters.get(&(item.media_type, tid)).cloned();
        }
        if poster_url.is_none()
            && poster_lookups < MAX_POSTER_ENRICHMENTS_PER_SYNC
            && let Some(tmdb) = tmdb_client
        {
            poster_lookups += 1;
            let fetched = match item.media_type {
                MediaType::Movie => tmdb
                    .movie_details(tid)
                    .await
                    .ok()
                    .and_then(|d| d.poster_url),
                MediaType::Series | MediaType::Anime => {
                    tmdb.tv_details(tid).await.ok().and_then(|d| d.poster_url)
                }
            };
            poster_url = crate::sanitize_poster_url(fetched.as_deref());
        }
        let vote_average = item.score.map(|s| (s / 10.0).clamp(0.0, 10.0));
        resolved.push(ResolvedListItem {
            rank: item.rank,
            media_type: item.media_type,
            tmdb_id: tid,
            imdb_id,
            tvdb_id,
            title,
            year,
            poster_url,
            overview: item.overview,
            vote_average,
            score: item.score,
        });
    }

    Some(ResolveOutcome {
        items: resolved,
        unresolved_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_integrations::{HttpClientFactory, TmdbPreferences};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn empty_imdb_id_does_not_consume_external_lookup_budget() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/find/tt0133093"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [{
                    "id": 603,
                    "title": "The Matrix",
                    "release_date": "1999-03-31",
                    "poster_path": "/matrix.jpg"
                }]
            })))
            .expect(1)
            .mount(&srv)
            .await;

        let tmdb = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            srv.uri(),
            TmdbPreferences::default(),
        )
        .unwrap();

        let mut raw: Vec<ExternalListItem> = (0..30)
            .map(|i| ExternalListItem {
                rank: i + 1,
                media_type: MediaType::Movie,
                tmdb_id: None,
                imdb_id: Some("   ".to_string()),
                tvdb_id: None,
                anilist_id: None,
                mal_id: None,
                title: format!("Blank {i}"),
                year: None,
                poster_url: None,
                overview: None,
                score: None,
            })
            .collect();
        raw.push(ExternalListItem {
            rank: 31,
            media_type: MediaType::Movie,
            tmdb_id: None,
            imdb_id: Some("tt0133093".to_string()),
            tvdb_id: None,
            anilist_id: None,
            mal_id: None,
            title: "The Matrix".to_string(),
            year: Some(1999),
            poster_url: None,
            overview: None,
            score: None,
        });

        let res = resolve_external_items(
            raw,
            &LocalListResolutionCache::default(),
            Some(&tmdb),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.unresolved_count, 30);
        assert_eq!(res.items[0].tmdb_id, 603);
    }

    #[tokio::test]
    async fn anilist_and_mal_ids_resolve_from_local_cache_with_zero_network_calls() {
        let mut cache = LocalListResolutionCache::default();
        cache.anilist_to_tmdb.insert((MediaType::Anime, 154587), 209867);
        cache.mal_to_tmdb.insert((MediaType::Anime, 5114), 31911);

        let raw = vec![
            ExternalListItem {
                rank: 1,
                media_type: MediaType::Anime,
                tmdb_id: None,
                imdb_id: None,
                tvdb_id: None,
                anilist_id: Some(154587),
                mal_id: None,
                title: "Frieren".to_string(),
                year: Some(2023),
                poster_url: None,
                overview: None,
                score: Some(92.0),
            },
            ExternalListItem {
                rank: 2,
                media_type: MediaType::Anime,
                tmdb_id: None,
                imdb_id: None,
                tvdb_id: None,
                anilist_id: None,
                mal_id: Some(5114),
                title: "Fullmetal Alchemist: Brotherhood".to_string(),
                year: Some(2009),
                poster_url: None,
                overview: None,
                score: Some(91.0),
            },
        ];

        let res = resolve_external_items(raw, &cache, None, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(res.items.len(), 2);
        assert_eq!(res.unresolved_count, 0);
        assert_eq!(res.items[0].tmdb_id, 209867);
        assert_eq!(res.items[1].tmdb_id, 31911);
    }
}

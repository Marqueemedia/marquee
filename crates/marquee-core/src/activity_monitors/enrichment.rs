//! Read-only library cross-referencing, safe artwork URLs, and personal username resolution.
//!
//! Owns batch lookup of stream/history entries against `media_items`, `media_external_ids`, and
//! `media_artwork`, Marquee-relative proxy artwork URL formatting, and `user_identities` username
//! matching for `?mine=true` personal watch history.
//! Does *not* perform outbound HTTP calls or mutate database state (`ReadDb` only).
//! Invariants: never emits raw Tracearr/Tautulli URLs or API keys in `poster_url` /
//! `user_avatar_url`; validates every upstream relative artwork path before URL encoding.

use std::collections::{HashMap, HashSet};

use sea_orm::sea_query::{Expr, Func};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, ExprTrait, QueryFilter};

use marquee_db::entities::{media_artwork, media_external_ids, media_items, user_identities};
use marquee_domain::{ActivityMonitorId, MediaItemId};
use marquee_integrations::activity_monitors::validate_relative_artwork_path;

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::external_auth::IdentityMetadata;

const MAX_LOOKUP_TITLES: usize = 200;

/// Input keys extracted from a live stream or history item for batch library matching.
#[derive(Debug, Clone)]
pub(super) struct MediaLookupKey {
    pub title: String,
    pub show_title: Option<String>,
    pub media_type: String,
    pub year: Option<i32>,
    pub thumb_path: Option<String>,
    pub user_avatar_path: Option<String>,
}

/// Resolved cross-reference fields attached to each stream or history entry.
#[derive(Debug, Clone, Default)]
pub(super) struct EnrichedMediaLink {
    pub media_item_id: Option<MediaItemId>,
    pub tmdb_id: Option<i32>,
    pub poster_url: Option<String>,
    pub user_avatar_url: Option<String>,
}

/// Converts a validated monitor-relative artwork path into a safe Marquee-relative proxy URL.
/// Returns `None` for raw `http://`/`https://` LAN URLs, protocol-relative URLs, or traversal.
pub(super) fn build_monitor_artwork_url(
    monitor_id: ActivityMonitorId,
    raw_path: Option<&str>,
) -> Option<String> {
    let valid = validate_relative_artwork_path(raw_path?.trim()).ok()?;
    let encoded: String = url::form_urlencoded::byte_serialize(valid.as_bytes()).collect();
    Some(format!(
        "/api/v1/activity/monitors/{monitor_id}/artwork?path={encoded}"
    ))
}

fn local_poster_url(media_item_id: i64, content_hash: Option<&str>) -> String {
    if let Some(hash) = content_hash.filter(|h| !h.is_empty()) {
        let short: String = hash.chars().take(12).collect();
        format!("/api/v1/artwork/media/{media_item_id}/poster?size=250&v={short}")
    } else {
        format!("/api/v1/artwork/media/{media_item_id}/poster?size=250")
    }
}

fn lookup_target(key: &MediaLookupKey) -> Option<(String, &'static [&'static str])> {
    let mt = key.media_type.trim().to_ascii_lowercase();
    if mt == "episode" || mt == "show" || mt == "series" {
        let raw = key
            .show_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| key.title.trim());
        let lower = raw.to_ascii_lowercase();
        (!lower.is_empty()).then_some((lower, &["series", "anime"]))
    } else if mt == "movie" {
        let lower = key.title.trim().to_ascii_lowercase();
        (!lower.is_empty()).then_some((lower, &["movie"]))
    } else {
        let lower = key.title.trim().to_ascii_lowercase();
        (!lower.is_empty()).then_some((lower, &["movie", "series", "anime"]))
    }
}

/// Batch-resolves local library cross-references (`media_item_id`, `tmdb_id`, and safe relative
/// `poster_url` / `user_avatar_url`) using at most 3 `ReadDb` queries regardless of page size.
pub(super) async fn resolve_media_links(
    conn: &DatabaseConnection,
    monitor_ids: &[ActivityMonitorId],
    keys: &[MediaLookupKey],
) -> Vec<EnrichedMediaLink> {
    let mut out: Vec<EnrichedMediaLink> = keys
        .iter()
        .zip(monitor_ids.iter())
        .map(|(k, &mid)| EnrichedMediaLink {
            media_item_id: None,
            tmdb_id: None,
            poster_url: build_monitor_artwork_url(mid, k.thumb_path.as_deref()),
            user_avatar_url: build_monitor_artwork_url(mid, k.user_avatar_path.as_deref()),
        })
        .collect();
    if keys.is_empty() {
        return out;
    }

    let targets: Vec<Option<(String, &'static [&'static str])>> =
        keys.iter().map(lookup_target).collect();
    let mut unique_titles: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (title, _) in targets.iter().flatten() {
        if unique_titles.len() >= MAX_LOOKUP_TITLES {
            break;
        }
        if seen.insert(title.clone()) {
            unique_titles.push(title.clone());
        }
    }
    if unique_titles.is_empty() {
        return out;
    }

    let Ok(candidates) = media_items::Entity::find()
        .filter(Expr::expr(Func::lower(Expr::col(media_items::Column::Title))).is_in(unique_titles))
        .all(conn)
        .await
    else {
        return out;
    };
    if candidates.is_empty() {
        return out;
    }

    let mut by_title: HashMap<String, Vec<media_items::Model>> = HashMap::new();
    for item in candidates {
        by_title
            .entry(item.title.trim().to_ascii_lowercase())
            .or_default()
            .push(item);
    }

    let mut matched_ids_per_idx: Vec<Option<i64>> = vec![None; keys.len()];
    let mut matched_id_set: HashSet<i64> = HashSet::new();
    for (idx, target) in targets.iter().enumerate() {
        let Some((lower_title, allowed_types)) = target else {
            continue;
        };
        let Some(cands) = by_title.get(lower_title) else {
            continue;
        };
        let req_year = keys[idx].year;
        let best = cands
            .iter()
            .filter(|m| allowed_types.contains(&m.media_type.as_str()))
            .max_by_key(|m| {
                let exact_year = i32::from(req_year.is_some() && m.year == req_year);
                (exact_year, m.id)
            });
        if let Some(m) = best {
            matched_ids_per_idx[idx] = Some(m.id);
            matched_id_set.insert(m.id);
        }
    }
    if matched_id_set.is_empty() {
        return out;
    }

    let matched_ids: Vec<i64> = matched_id_set.into_iter().collect();
    let mut tmdb_by_id: HashMap<i64, i32> = HashMap::new();
    if let Ok(ext_rows) = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::MediaItemId.is_in(matched_ids.clone()))
        .filter(media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]))
        .all(conn)
        .await
    {
        for row in ext_rows {
            if let Ok(tid) = row.external_id.parse::<i32>() {
                tmdb_by_id.entry(row.media_item_id).or_insert(tid);
            }
        }
    }

    let mut poster_hash_by_id: HashMap<i64, Option<String>> = HashMap::new();
    if let Ok(art_rows) = media_artwork::Entity::find()
        .filter(media_artwork::Column::MediaItemId.is_in(matched_ids))
        .filter(media_artwork::Column::Kind.eq("poster"))
        .filter(media_artwork::Column::State.eq("cached"))
        .all(conn)
        .await
    {
        for row in art_rows {
            if let Some(mid) = row.media_item_id {
                poster_hash_by_id.entry(mid).or_insert(row.content_hash);
            }
        }
    }

    for (idx, matched_id) in matched_ids_per_idx.into_iter().enumerate() {
        if let Some(mid) = matched_id {
            out[idx].media_item_id = Some(MediaItemId::new(mid));
            out[idx].tmdb_id = tmdb_by_id.get(&mid).copied();
            if let Some(hash_opt) = poster_hash_by_id.get(&mid) {
                out[idx].poster_url = Some(local_poster_url(mid, hash_opt.as_deref()));
            }
        }
    }

    out
}

/// Resolves the caller's allowed watch-history usernames (local username + linked federated
/// Plex/Jellyfin/OIDC identity usernames) for strict `?mine=true` filtering.
pub(super) async fn resolve_allowed_usernames_for_user(
    conn: &DatabaseConnection,
    principal: &AuthPrincipal,
) -> Result<(String, HashSet<String>), CoreError> {
    let mut allowed = HashSet::new();
    let local_trimmed = principal.username.trim();
    if !local_trimmed.is_empty() {
        allowed.insert(local_trimmed.to_ascii_lowercase());
    }
    let mut preferred_upstream: Option<String> = None;

    let idents = user_identities::Entity::find()
        .filter(user_identities::Column::UserId.eq(principal.user_id.to_string()))
        .all(conn)
        .await?;
    for ident in idents {
        let meta = IdentityMetadata::from_json(ident.metadata_json.as_deref());
        if let Some(uname) = meta.username.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            allowed.insert(uname.to_ascii_lowercase());
            if preferred_upstream.is_none()
                && matches!(ident.provider.as_str(), "plex" | "jellyfin")
            {
                preferred_upstream = Some(uname.to_string());
            }
        }
    }

    let query_username = preferred_upstream.unwrap_or_else(|| local_trimmed.to_string());
    Ok((query_username, allowed))
}

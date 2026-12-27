//! Strictly `ReadDb`-only chunked batch revision loaders for `media_artwork`.
//!
//! Owns `load_media_artwork_revs_conn`, `load_season_poster_revs_conn`, and
//! `load_collection_artwork_revs_conn` used by catalog/read-model projections.
//! Does *not* own write transactions (`artwork::slots`) or HTTP fetching (`artwork::sync`).
//! Invariant: chunks all `IN` queries at 500 IDs for SQLite/PostgreSQL portability.

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::media_artwork;
use marquee_domain::{ArtworkKind, short_revision_from_hash};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use crate::error::CoreError;

use super::slots::normalize_source_url;
use super::{MediaArtworkRevs, SeasonPosterRev};

const SQL_IN_CHUNK_SIZE: usize = 500;

/// Batch-loads cached artwork revisions and optional `banner`/`clearlogo` source URLs for
/// `media_items` using chunked 500-ID read-only `IN` queries.
pub(crate) async fn load_media_artwork_revs_conn(
    conn: &DatabaseConnection,
    media_item_ids: &[i64],
) -> Result<HashMap<i64, MediaArtworkRevs>, CoreError> {
    let mut out: HashMap<i64, MediaArtworkRevs> = HashMap::new();
    if media_item_ids.is_empty() {
        return Ok(out);
    }
    for chunk in media_item_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let rows = media_artwork::Entity::find()
            .filter(media_artwork::Column::MediaItemId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for row in rows {
            let Some(mid) = row.media_item_id else {
                continue;
            };
            let entry = out.entry(mid).or_default();
            let src_opt = normalize_source_url(Some(row.source_url.as_str())).map(str::to_string);
            match row.kind.as_str() {
                "banner" => {
                    entry.banner_url = src_opt;
                }
                "clearlogo" => {
                    entry.clearlogo_url = src_opt;
                }
                _ => {}
            }
            if row.state != "cached" {
                continue;
            }
            let Some(ch) = row.content_hash.as_deref() else {
                continue;
            };
            let rev = short_revision_from_hash(ch);
            if rev.is_empty() {
                continue;
            }
            let ts = row.cached_at.unwrap_or(row.updated_at).with_timezone(&Utc);
            match row.kind.as_str() {
                "poster" => {
                    entry.poster_rev = Some(rev);
                    entry.poster_updated_at = Some(ts);
                }
                "fanart" => {
                    entry.backdrop_rev = Some(rev);
                    entry.backdrop_updated_at = Some(ts);
                }
                "banner" => {
                    entry.banner_rev = Some(rev);
                    entry.banner_updated_at = Some(ts);
                }
                "clearlogo" => {
                    entry.clearlogo_rev = Some(rev);
                    entry.clearlogo_updated_at = Some(ts);
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Batch-loads cached season poster revisions keyed by `season_id` (`ReadDb`-only).
pub(crate) async fn load_season_poster_revs_conn(
    conn: &DatabaseConnection,
    season_ids: &[i64],
) -> Result<HashMap<i64, SeasonPosterRev>, CoreError> {
    let mut out: HashMap<i64, SeasonPosterRev> = HashMap::new();
    if season_ids.is_empty() {
        return Ok(out);
    }
    for chunk in season_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let rows = media_artwork::Entity::find()
            .filter(media_artwork::Column::SeasonId.is_in(chunk.to_vec()))
            .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
            .filter(media_artwork::Column::State.eq("cached"))
            .all(conn)
            .await?;
        for row in rows {
            let (Some(sid), Some(ch)) = (row.season_id, row.content_hash.as_deref()) else {
                continue;
            };
            let rev = short_revision_from_hash(ch);
            if !rev.is_empty() {
                out.insert(
                    sid,
                    SeasonPosterRev {
                        poster_rev: rev,
                        updated_at: row.cached_at.unwrap_or(row.updated_at).with_timezone(&Utc),
                    },
                );
            }
        }
    }
    Ok(out)
}

/// Batch-loads cached artwork revisions for `collections` (`ReadDb`-only).
pub(crate) async fn load_collection_artwork_revs_conn(
    conn: &DatabaseConnection,
    collection_ids: &[i64],
) -> Result<HashMap<i64, MediaArtworkRevs>, CoreError> {
    let mut out: HashMap<i64, MediaArtworkRevs> = HashMap::new();
    if collection_ids.is_empty() {
        return Ok(out);
    }
    for chunk in collection_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let rows = media_artwork::Entity::find()
            .filter(media_artwork::Column::CollectionId.is_in(chunk.to_vec()))
            .filter(media_artwork::Column::State.eq("cached"))
            .all(conn)
            .await?;
        for row in rows {
            let (Some(cid), Some(ch)) = (row.collection_id, row.content_hash.as_deref()) else {
                continue;
            };
            let rev = short_revision_from_hash(ch);
            if rev.is_empty() {
                continue;
            }
            let ts = row.cached_at.unwrap_or(row.updated_at).with_timezone(&Utc);
            let entry = out.entry(cid).or_default();
            match row.kind.as_str() {
                "poster" => {
                    entry.poster_rev = Some(rev);
                    entry.poster_updated_at = Some(ts);
                }
                "fanart" => {
                    entry.backdrop_rev = Some(rev);
                    entry.backdrop_updated_at = Some(ts);
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

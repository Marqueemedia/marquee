//! Fribb anime external-ID mapping storage and cross-provider lookup queries.
//!
//! Owns `replace_fribb_mappings` and `lookup_anime_mappings*` on `CatalogService` over
//! `anime_id_mappings`. Does *not* fetch the remote Fribb dataset (`catalog::sync_jobs`)
//! or perform anime episode correlation (`catalog::episodes`).
//! Invariants: diffs on `ReadDb` and applies chunked insert/delete write TXs with yields for SQLite responsiveness.

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::anime_id_mappings;
use marquee_domain::AnimeMappingId;
use marquee_integrations::metadata::FribbEntry;
use sea_orm::sea_query::{Expr, ExprTrait, Func};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};

use super::{CatalogService, FRIBB_INSERT_CHUNK_SIZE};
use super::types::{AnimeMappingQuery, AnimeMappingView};
use super::validation::{MAX_DATE_CHARS, MAX_SOURCE_CHARS, clean_opt_len};
use crate::error::CoreError;

const FRIBB_DELETE_CHUNK_SIZE: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct NormalizedFribbRow {
    anilist_id: Option<i32>,
    anidb_id: Option<i32>,
    mal_id: Option<i32>,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    imdb_id: Option<String>,
    media_type: String,
    season_tmdb: Option<i32>,
    season_tvdb: Option<i32>,
}

impl NormalizedFribbRow {
    fn from_entry(e: &FribbEntry) -> Self {
        let media_type = clean_opt_len(Some(e.media_type.clone()), MAX_SOURCE_CHARS)
            .unwrap_or_else(|| "unknown".to_string());
        Self {
            anilist_id: e.anilist_id,
            anidb_id: e.anidb_id,
            mal_id: e.mal_id,
            tmdb_id: e.tmdb_id,
            tvdb_id: e.tvdb_id,
            imdb_id: clean_opt_len(e.imdb_id.clone(), MAX_DATE_CHARS),
            media_type,
            season_tmdb: e.season_tmdb,
            season_tvdb: e.season_tvdb,
        }
    }

    fn from_model(m: &anime_id_mappings::Model) -> Self {
        Self {
            anilist_id: m.anilist_id,
            anidb_id: m.anidb_id,
            mal_id: m.mal_id,
            tmdb_id: m.tmdb_id,
            tvdb_id: m.tvdb_id,
            imdb_id: m.imdb_id.clone(),
            media_type: m.media_type.clone(),
            season_tmdb: m.season_tmdb,
            season_tvdb: m.season_tvdb,
        }
    }
}

impl CatalogService {
    /// Diffs and replaces `source = "fribb"` rows in `anime_id_mappings` in bounded chunked
    /// write transactions (reading existing rows on `ReadDb` first so unchanged rows skip writes,
    /// inserting new/changed rows in chunks of `FRIBB_INSERT_CHUNK_SIZE`, and deleting stale IDs
    /// in chunks of `FRIBB_DELETE_CHUNK_SIZE`, yielding between chunks to keep SQLite responsive).
    pub async fn replace_fribb_mappings(&self, entries: &[FribbEntry]) -> Result<usize, CoreError> {
        let now = Utc::now().fixed_offset();
        let total = entries.len();

        // 1. Pre-load existing Fribb rows on ReadDb outside any write transaction.
        let existing_rows = anime_id_mappings::Entity::find()
            .filter(anime_id_mappings::Column::Source.eq("fribb"))
            .all(self.db.read().conn())
            .await?;

        let mut existing_by_row: HashMap<NormalizedFribbRow, Vec<i64>> =
            HashMap::with_capacity(existing_rows.len());
        for row in &existing_rows {
            existing_by_row
                .entry(NormalizedFribbRow::from_model(row))
                .or_default()
                .push(row.id);
        }

        // 2. Compute exact insert/delete delta in memory.
        let mut to_insert: Vec<NormalizedFribbRow> = Vec::new();
        for entry in entries {
            let norm = NormalizedFribbRow::from_entry(entry);
            if let Some(ids) = existing_by_row.get_mut(&norm)
                && ids.pop().is_some()
            {
                // Identical mapping already exists; keep untouched to avoid write churn.
                continue;
            }
            to_insert.push(norm);
        }

        let mut to_delete: Vec<i64> = existing_by_row
            .into_values()
            .flatten()
            .collect();
        to_delete.sort_unstable();

        // 3. Insert new/changed mappings first in bounded chunks so readers never see an empty set.
        for (chunk_idx, chunk) in to_insert.chunks(FRIBB_INSERT_CHUNK_SIZE).enumerate() {
            if chunk_idx > 0 {
                tokio::task::yield_now().await;
            }
            let chunk_owned = chunk.to_vec();
            self.db
                .write_tx(|tx| {
                    let chunk_owned = chunk_owned.clone();
                    Box::pin(async move {
                        marquee_db::acquire_tx_advisory_locks(tx, &["catalog:fribb_sync"]).await?;
                        let models: Vec<anime_id_mappings::ActiveModel> = chunk_owned
                            .into_iter()
                            .map(|row| anime_id_mappings::ActiveModel {
                                anilist_id: Set(row.anilist_id),
                                anidb_id: Set(row.anidb_id),
                                mal_id: Set(row.mal_id),
                                tmdb_id: Set(row.tmdb_id),
                                tvdb_id: Set(row.tvdb_id),
                                imdb_id: Set(row.imdb_id),
                                media_type: Set(row.media_type),
                                season_tmdb: Set(row.season_tmdb),
                                season_tvdb: Set(row.season_tvdb),
                                source: Set("fribb".to_string()),
                                updated_at: Set(now),
                                ..Default::default()
                            })
                            .collect();
                        anime_id_mappings::Entity::insert_many(models)
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
        }

        // 4. Delete stale/removed IDs in bounded chunks of 500, yielding between chunks.
        for (chunk_idx, chunk) in to_delete.chunks(FRIBB_DELETE_CHUNK_SIZE).enumerate() {
            if chunk_idx > 0 || !to_insert.is_empty() {
                tokio::task::yield_now().await;
            }
            let ids_chunk = chunk.to_vec();
            self.db
                .write_tx(|tx| {
                    let ids_chunk = ids_chunk.clone();
                    Box::pin(async move {
                        marquee_db::acquire_tx_advisory_locks(tx, &["catalog:fribb_sync"]).await?;
                        anime_id_mappings::Entity::delete_many()
                            .filter(anime_id_mappings::Column::Source.eq("fribb"))
                            .filter(anime_id_mappings::Column::Id.is_in(ids_chunk))
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
        }

        Ok(total)
    }

    pub async fn lookup_anime_mappings(
        &self,
        query: AnimeMappingQuery,
    ) -> Result<Vec<AnimeMappingView>, CoreError> {
        self.lookup_anime_mappings_filtered(query, None).await
    }

    pub async fn lookup_anime_mappings_filtered(
        &self,
        query: AnimeMappingQuery,
        media_type: Option<&str>,
    ) -> Result<Vec<AnimeMappingView>, CoreError> {
        let mut id_cond = Condition::any();
        let mut has_filter = false;
        if let Some(id) = query.anilist_id {
            id_cond = id_cond.add(anime_id_mappings::Column::AnilistId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.anidb_id {
            id_cond = id_cond.add(anime_id_mappings::Column::AnidbId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.mal_id {
            id_cond = id_cond.add(anime_id_mappings::Column::MalId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.tmdb_id {
            id_cond = id_cond.add(anime_id_mappings::Column::TmdbId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.tvdb_id {
            id_cond = id_cond.add(anime_id_mappings::Column::TvdbId.eq(id));
            has_filter = true;
        }
        if let Some(imdb) = query
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            id_cond = id_cond.add(anime_id_mappings::Column::ImdbId.eq(imdb.to_string()));
            has_filter = true;
        }
        if !has_filter {
            return Ok(Vec::new());
        }

        let mut cond = Condition::all().add(id_cond);
        if let Some(mt) = media_type.map(str::trim).filter(|s| !s.is_empty()) {
            let lower = mt.to_ascii_lowercase();
            let col_lower = Expr::expr(Func::lower(Expr::col(
                anime_id_mappings::Column::MediaType,
            )));
            match lower.as_str() {
                "movie" | "movies" => {
                    cond = cond.add(col_lower.eq("movie"));
                }
                "series" | "anime" => {
                    cond = cond.add(col_lower.ne("movie"));
                }
                _ => {
                    cond = cond.add(col_lower.eq(lower));
                }
            }
        }

        let mut rows = anime_id_mappings::Entity::find()
            .filter(cond)
            .order_by_asc(anime_id_mappings::Column::Id)
            .limit(200)
            .all(self.db.read().conn())
            .await?;

        // Prioritize primary TV/ONA rows ahead of OVA/SPECIAL/MUSIC entries sharing the same ID.
        rows.sort_by_key(|r| {
            let prio = match r.media_type.trim().to_ascii_lowercase().as_str() {
                "tv" | "movie" => 0u8,
                "ona" => 1u8,
                _ => 2u8,
            };
            (prio, r.id)
        });

        Ok(rows
            .into_iter()
            .map(|r| AnimeMappingView {
                id: AnimeMappingId::new(r.id),
                anilist_id: r.anilist_id,
                anidb_id: r.anidb_id,
                mal_id: r.mal_id,
                tmdb_id: r.tmdb_id,
                tvdb_id: r.tvdb_id,
                imdb_id: r.imdb_id,
                media_type: r.media_type,
                season_tmdb: r.season_tmdb,
                season_tvdb: r.season_tvdb,
                source: r.source,
                updated_at: r.updated_at.with_timezone(&Utc),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventBus;
    use sea_orm::ActiveModelTrait;

    fn sample_entry(idx: i32, media_type: &str) -> FribbEntry {
        FribbEntry {
            id: format!("fribb:al:{idx}"),
            anilist_id: Some(idx),
            anidb_id: Some(idx + 10_000),
            mal_id: Some(idx + 20_000),
            tmdb_id: Some(idx + 30_000),
            tvdb_id: None,
            imdb_id: Some(format!("tt{idx:07}")),
            media_type: media_type.to_string(),
            season_tmdb: Some(1),
            season_tvdb: None,
        }
    }

    #[tokio::test]
    async fn replace_fribb_mappings_diffs_chunks_and_preserves_unchanged_and_manual_rows() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let svc = CatalogService::new(db.clone(), EventBus::new());

        // Seed a non-fribb manual mapping that must never be touched.
        let now = Utc::now().fixed_offset();
        db.write_tx(|tx| {
            Box::pin(async move {
                anime_id_mappings::ActiveModel {
                    anilist_id: Set(Some(999_999)),
                    anidb_id: Set(None),
                    mal_id: Set(None),
                    tmdb_id: Set(Some(888_888)),
                    tvdb_id: Set(None),
                    imdb_id: Set(None),
                    media_type: Set("TV".to_string()),
                    season_tmdb: Set(None),
                    season_tvdb: Set(None),
                    source: Set("manual".to_string()),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

        // 1. Insert > 1000 entries across multiple insert chunks (1,150 rows).
        let initial: Vec<FribbEntry> = (1..=1_150).map(|i| sample_entry(i, "TV")).collect();
        assert_eq!(svc.replace_fribb_mappings(&initial).await.unwrap(), 1_150);

        let before_row_1 = svc
            .lookup_anime_mappings(AnimeMappingQuery {
                anilist_id: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(before_row_1.len(), 1);
        let original_id_1 = before_row_1[0].id;

        // 2. Re-applying identical set is a no-op: unchanged row IDs stay identical.
        assert_eq!(svc.replace_fribb_mappings(&initial).await.unwrap(), 1_150);
        let after_noop_1 = svc
            .lookup_anime_mappings(AnimeMappingQuery {
                anilist_id: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(after_noop_1.len(), 1);
        assert_eq!(after_noop_1[0].id, original_id_1);

        // 3. Diff sync: keep 1..=500 unchanged, modify 501, drop 502..=1150 (>500 deletes across 2 chunks), add 2001.
        let mut next_set: Vec<FribbEntry> = (1..=500).map(|i| sample_entry(i, "TV")).collect();
        next_set.push(sample_entry(501, "MOVIE"));
        next_set.push(sample_entry(2001, "OVA"));
        assert_eq!(svc.replace_fribb_mappings(&next_set).await.unwrap(), 502);

        // Row 1 unchanged -> preserved exact row ID.
        let kept = svc
            .lookup_anime_mappings(AnimeMappingQuery {
                anilist_id: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, original_id_1);

        // Row 501 updated -> MOVIE.
        let updated = svc
            .lookup_anime_mappings(AnimeMappingQuery {
                anilist_id: Some(501),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].media_type, "MOVIE");

        // Row 1150 deleted.
        let removed = svc
            .lookup_anime_mappings(AnimeMappingQuery {
                anilist_id: Some(1150),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(removed.is_empty());

        // Row 2001 added.
        let added = svc
            .lookup_anime_mappings(AnimeMappingQuery {
                anilist_id: Some(2001),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].media_type, "OVA");

        // 4. Empty slice clears all fribb rows while preserving manual row.
        assert_eq!(svc.replace_fribb_mappings(&[]).await.unwrap(), 0);
        let after_clear = svc
            .lookup_anime_mappings(AnimeMappingQuery {
                anilist_id: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(after_clear.is_empty());
        let manual = svc
            .lookup_anime_mappings(AnimeMappingQuery {
                anilist_id: Some(999_999),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(manual.len(), 1);
        assert_eq!(manual[0].source, "manual");
    }

    #[tokio::test]
    async fn lookup_anime_mappings_filtered_separates_movie_and_series_tmdb_ids() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let svc = CatalogService::new(db, EventBus::new());

        let movie_entry = FribbEntry {
            id: "fribb:al:10".to_string(),
            anilist_id: Some(10),
            anidb_id: Some(100),
            mal_id: None,
            tmdb_id: Some(777),
            tvdb_id: None,
            imdb_id: None,
            media_type: "movie".to_string(),
            season_tmdb: None,
            season_tvdb: None,
        };
        let tv_entry = FribbEntry {
            id: "fribb:al:20".to_string(),
            anilist_id: Some(20),
            anidb_id: Some(200),
            mal_id: None,
            tmdb_id: Some(777),
            tvdb_id: Some(888),
            imdb_id: None,
            media_type: "tv".to_string(),
            season_tmdb: Some(1),
            season_tvdb: Some(1),
        };
        svc.replace_fribb_mappings(&[movie_entry, tv_entry])
            .await
            .unwrap();

        let movies_only = svc
            .lookup_anime_mappings_filtered(
                AnimeMappingQuery {
                    tmdb_id: Some(777),
                    ..Default::default()
                },
                Some("movie"),
            )
            .await
            .unwrap();
        assert_eq!(movies_only.len(), 1);
        assert_eq!(movies_only[0].anilist_id, Some(10));

        let series_only = svc
            .lookup_anime_mappings_filtered(
                AnimeMappingQuery {
                    tmdb_id: Some(777),
                    ..Default::default()
                },
                Some("series"),
            )
            .await
            .unwrap();
        assert_eq!(series_only.len(), 1);
        assert_eq!(series_only[0].anilist_id, Some(20));
    }
}

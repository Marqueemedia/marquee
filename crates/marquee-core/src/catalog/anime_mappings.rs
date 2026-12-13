use chrono::Utc;
use marquee_db::entities::anime_id_mappings;
use marquee_domain::AnimeMappingId;
use marquee_integrations::metadata::FribbEntry;
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};

use super::{CatalogService, FRIBB_INSERT_CHUNK_SIZE};
use super::types::{AnimeMappingQuery, AnimeMappingView};
use super::validation::{MAX_DATE_CHARS, MAX_SOURCE_CHARS, clean_opt_len};
use crate::error::CoreError;

impl CatalogService {
    /// Atomically replaces all `source = "fribb"` rows in `anime_id_mappings` inside a single
    /// write transaction so readers never observe duplicate or partially-written mappings.
    pub async fn replace_fribb_mappings(&self, entries: &[FribbEntry]) -> Result<usize, CoreError> {
        let now = Utc::now().fixed_offset();
        let entries_owned = entries.to_vec();
        let total = entries_owned.len();

        self.db
            .write_tx(|tx| {
                let entries_owned = entries_owned.clone();
                Box::pin(async move {
                    anime_id_mappings::Entity::delete_many()
                        .filter(anime_id_mappings::Column::Source.eq("fribb"))
                        .exec(tx)
                        .await?;

                    for chunk in entries_owned.chunks(FRIBB_INSERT_CHUNK_SIZE) {
                        let models: Vec<anime_id_mappings::ActiveModel> = chunk
                            .iter()
                            .map(|e| {
                                let media_type = clean_opt_len(
                                    Some(e.media_type.clone()),
                                    MAX_SOURCE_CHARS,
                                )
                                .unwrap_or_else(|| "unknown".to_string());
                                anime_id_mappings::ActiveModel {
                                    anilist_id: Set(e.anilist_id),
                                    anidb_id: Set(e.anidb_id),
                                    mal_id: Set(e.mal_id),
                                    tmdb_id: Set(e.tmdb_id),
                                    tvdb_id: Set(e.tvdb_id),
                                    imdb_id: Set(clean_opt_len(e.imdb_id.clone(), MAX_DATE_CHARS)),
                                    media_type: Set(media_type),
                                    season_tmdb: Set(e.season_tmdb),
                                    season_tvdb: Set(e.season_tvdb),
                                    source: Set("fribb".to_string()),
                                    updated_at: Set(now),
                                    ..Default::default()
                                }
                            })
                            .collect();
                        anime_id_mappings::Entity::insert_many(models)
                            .exec(tx)
                            .await?;
                    }

                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        Ok(total)
    }

    pub async fn lookup_anime_mappings(
        &self,
        query: AnimeMappingQuery,
    ) -> Result<Vec<AnimeMappingView>, CoreError> {
        let mut cond = Condition::any();
        let mut has_filter = false;
        if let Some(id) = query.anilist_id {
            cond = cond.add(anime_id_mappings::Column::AnilistId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.anidb_id {
            cond = cond.add(anime_id_mappings::Column::AnidbId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.mal_id {
            cond = cond.add(anime_id_mappings::Column::MalId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.tmdb_id {
            cond = cond.add(anime_id_mappings::Column::TmdbId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.tvdb_id {
            cond = cond.add(anime_id_mappings::Column::TvdbId.eq(id));
            has_filter = true;
        }
        if let Some(imdb) = query
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cond = cond.add(anime_id_mappings::Column::ImdbId.eq(imdb.to_string()));
            has_filter = true;
        }
        if !has_filter {
            return Ok(Vec::new());
        }

        let rows = anime_id_mappings::Entity::find()
            .filter(cond)
            .order_by_asc(anime_id_mappings::Column::Id)
            .limit(200)
            .all(self.db.read().conn())
            .await?;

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

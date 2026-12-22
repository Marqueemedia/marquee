//! Read-only catalog query service methods (`list_items`, `get_item_detail`, season/episode views).
//!
//! Owns hydrated read projections for `media_items`, external IDs, genres, seasons, episodes,
//! and associated `version_targets`. Does *not* mutate catalog rows (`catalog::media_items`) or
//! run library browse/facet queries (`read_models::browse`).
//! Invariant: reads exclusively from `ReadDb`; zero DB writes.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use marquee_db::entities::{
    collections, episodes, genres, media_aliases, media_external_ids, media_item_credits,
    media_item_genres, media_items, media_ratings, movie_details, people, seasons, series_details,
    version_target_tags, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId, MediaItemId, MediaType,
    PersonId, SeasonId, SeriesType,
};
use sea_orm::sea_query::{Expr, ExprTrait, Func, LikeExpr, Query};
use sea_orm::{
    ColumnTrait, Condition, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect,
};

use super::CatalogService;
use super::types::{
    EpisodeView, ExternalIdView, GenreView, MediaAliasView, MediaCatalogFilter, MediaCreditView,
    MediaItemDetail, MediaItemSummary, MediaRatingView, MovieDetailsView, SeasonWithEpisodesView,
    SeriesDetailsView,
};
use super::validation::escape_like_literal;
use crate::error::CoreError;

impl CatalogService {
    pub async fn get_item(&self, id: MediaItemId) -> Result<MediaItemDetail, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = media_items::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Media item {} not found",
                id.as_i64()
            )));
        };
        hydrate_media_item_detail(conn, row).await
    }

    pub async fn find_by_external_id(
        &self,
        provider: ExternalIdProvider,
        external_id: &str,
    ) -> Result<Option<MediaItemDetail>, CoreError> {
        let clean = external_id.trim();
        if clean.is_empty() {
            return Ok(None);
        }
        let conn = self.db.read().conn();
        let Some(mapping) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(clean))
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        self.get_item(MediaItemId::new(mapping.media_item_id))
            .await
            .map(Some)
    }

    pub async fn list_items(
        &self,
        filter: MediaCatalogFilter,
        page: PageRequest,
    ) -> Result<Paginated<MediaItemSummary>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();

        if let Some(mt) = filter.media_type {
            cond = cond.add(media_items::Column::MediaType.eq(mt.as_str()));
        }
        if let Some(year) = filter.year {
            cond = cond.add(media_items::Column::Year.eq(year));
        }
        if let Some(cr) = filter
            .content_rating
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cond = cond.add(
                Expr::expr(Func::lower(Expr::col(media_items::Column::ContentRating)))
                    .eq(cr.to_lowercase()),
            );
        }
        if let Some(cid) = filter.collection_id {
            cond = cond.add(media_items::Column::CollectionId.eq(cid.as_i64()));
        }
        if let Some(search) = filter
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let escaped = escape_like_literal(&search.to_lowercase());
            let pattern = format!("%{escaped}%");
            let alias_subquery = Query::select()
                .column(media_aliases::Column::MediaItemId)
                .from(media_aliases::Entity)
                .and_where(
                    Expr::expr(Func::lower(Expr::col(
                        media_aliases::Column::NormalizedAlias,
                    )))
                    .like(LikeExpr::new(&pattern).escape('\\')),
                )
                .to_owned();
            cond = cond.add(
                Condition::any()
                    .add(
                        Expr::expr(Func::lower(Expr::col(media_items::Column::Title)))
                            .like(LikeExpr::new(&pattern).escape('\\')),
                    )
                    .add(
                        Expr::expr(Func::lower(Expr::col(media_items::Column::SortTitle)))
                            .like(LikeExpr::new(&pattern).escape('\\')),
                    )
                    .add(media_items::Column::Id.in_subquery(alias_subquery)),
            );
        }
        if let Some(genre) = filter
            .genre
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let lower_genre = genre.to_lowercase();
            let genre_subquery = Query::select()
                .column(media_item_genres::Column::MediaItemId)
                .from(media_item_genres::Entity)
                .inner_join(
                    genres::Entity,
                    Expr::col((media_item_genres::Entity, media_item_genres::Column::GenreId))
                        .equals((genres::Entity, genres::Column::Id)),
                )
                .and_where(
                    Expr::expr(Func::lower(Expr::col((genres::Entity, genres::Column::Name))))
                        .eq(lower_genre),
                )
                .to_owned();
            cond = cond.add(media_items::Column::Id.in_subquery(genre_subquery));
        }

        if let Some(tmdb_id) = filter.tmdb_id {
            let ext_subquery = Query::select()
                .column(media_external_ids::Column::MediaItemId)
                .from(media_external_ids::Entity)
                .and_where(
                    media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]),
                )
                .and_where(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
                .to_owned();
            cond = cond.add(media_items::Column::Id.in_subquery(ext_subquery));
        }
        if let Some(tvdb_id) = filter.tvdb_id {
            let ext_subquery = Query::select()
                .column(media_external_ids::Column::MediaItemId)
                .from(media_external_ids::Entity)
                .and_where(media_external_ids::Column::Provider.eq("tvdb"))
                .and_where(media_external_ids::Column::ExternalId.eq(tvdb_id.to_string()))
                .to_owned();
            cond = cond.add(media_items::Column::Id.in_subquery(ext_subquery));
        }
        if let Some(imdb_id) = filter
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let ext_subquery = Query::select()
                .column(media_external_ids::Column::MediaItemId)
                .from(media_external_ids::Entity)
                .and_where(media_external_ids::Column::Provider.eq("imdb"))
                .and_where(
                    Expr::expr(Func::lower(Expr::col(
                        media_external_ids::Column::ExternalId,
                    )))
                    .eq(imdb_id.to_ascii_lowercase()),
                )
                .to_owned();
            cond = cond.add(media_items::Column::Id.in_subquery(ext_subquery));
        }
        if filter.library_id.is_some()
            || filter.tag_id.is_some()
            || filter.monitored.is_some()
            || filter.has_file.is_some()
        {
            let mut target_subquery = Query::select();
            target_subquery
                .column((
                    version_targets::Entity,
                    version_targets::Column::MediaItemId,
                ))
                .from(version_targets::Entity);
            if let Some(lib_id) = filter.library_id {
                target_subquery.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                        .eq(lib_id.as_i64()),
                );
            }
            if let Some(monitored) = filter.monitored {
                target_subquery.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::Monitored))
                        .eq(monitored),
                );
            }
            if let Some(has_file) = filter.has_file {
                if has_file {
                    target_subquery.and_where(
                        Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                            .gt(0),
                    );
                } else {
                    target_subquery.and_where(
                        Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                            .eq(0),
                    );
                }
            }
            if let Some(tag_id) = filter.tag_id {
                target_subquery
                    .inner_join(
                        version_target_tags::Entity,
                        Expr::col((
                            version_target_tags::Entity,
                            version_target_tags::Column::VersionTargetId,
                        ))
                        .equals((version_targets::Entity, version_targets::Column::Id)),
                    )
                    .and_where(
                        Expr::col((
                            version_target_tags::Entity,
                            version_target_tags::Column::TagId,
                        ))
                        .eq(tag_id.as_i64()),
                    );
            }
            cond = cond.add(media_items::Column::Id.in_subquery(target_subquery));
        }

        let total = media_items::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let mut query = media_items::Entity::find().filter(cond);
        let desc = filter
            .sort_dir
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case("desc"));
        match filter
            .sort_by
            .as_deref()
            .map(str::trim)
            .unwrap_or("title")
            .to_ascii_lowercase()
            .as_str()
        {
            "year" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::Year)
                } else {
                    query.order_by_asc(media_items::Column::Year)
                };
            }
            "created_at" | "added" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::CreatedAt)
                } else {
                    query.order_by_asc(media_items::Column::CreatedAt)
                };
            }
            "updated_at" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::UpdatedAt)
                } else {
                    query.order_by_asc(media_items::Column::UpdatedAt)
                };
            }
            "rating" | "tmdb_rating" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::TmdbRating)
                } else {
                    query.order_by_asc(media_items::Column::TmdbRating)
                };
            }
            "imdb_rating" => {
                query = if desc {
                    query.order_by_desc(media_items::Column::ImdbRating)
                } else {
                    query.order_by_asc(media_items::Column::ImdbRating)
                };
            }
            _ => {
                query = if desc {
                    query.order_by_desc(media_items::Column::SortTitle)
                } else {
                    query.order_by_asc(media_items::Column::SortTitle)
                };
            }
        }
        let rows = query
            .order_by_asc(media_items::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;

        let items = rows.into_iter().map(model_to_item_summary).collect();
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn list_genres(&self) -> Result<Vec<GenreView>, CoreError> {
        let rows = genres::Entity::find()
            .order_by_asc(genres::Column::Name)
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|g| GenreView {
                id: GenreId::new(g.id),
                name: g.name,
            })
            .collect())
    }

    /// Returns `(all_imdb_ids, has_unrated_imdb_item)` for all library items linked to an IMDb ID.
    pub async fn list_imdb_rating_targets(&self) -> Result<(HashSet<String>, bool), CoreError> {
        let conn = self.db.read().conn();
        let ext_rows: Vec<(i64, String)> = media_external_ids::Entity::find()
            .select_only()
            .column(media_external_ids::Column::MediaItemId)
            .column(media_external_ids::Column::ExternalId)
            .filter(media_external_ids::Column::Provider.eq("imdb"))
            .into_tuple()
            .all(conn)
            .await?;
        if ext_rows.is_empty() {
            return Ok((HashSet::new(), false));
        }
        let mut ids = HashSet::with_capacity(ext_rows.len());
        let mut item_ids = Vec::with_capacity(ext_rows.len());
        for (media_item_id, external_id) in ext_rows {
            let clean = external_id.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                ids.insert(clean);
                item_ids.push(media_item_id);
            }
        }
        let mut has_unrated = false;
        for chunk in item_ids.chunks(500) {
            let unrated: Option<i64> = media_items::Entity::find()
                .select_only()
                .column(media_items::Column::Id)
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .filter(media_items::Column::ImdbRating.is_null())
                .into_tuple()
                .one(conn)
                .await?;
            if unrated.is_some() {
                has_unrated = true;
                break;
            }
        }
        Ok((ids, has_unrated))
    }

    /// Batch-updates `imdb_rating` and `imdb_votes` on `media_items` matching the provided
    /// `imdb_id` (`tt...`) -> `(rating, votes)` map. Returns the number of items updated.
    pub async fn apply_imdb_ratings(
        &self,
        ratings_by_imdb_id: &HashMap<String, (f64, i32)>,
    ) -> Result<usize, CoreError> {
        if ratings_by_imdb_id.is_empty() {
            return Ok(0);
        }
        let ext_rows: Vec<(i64, String)> = {
            let conn = self.db.read().conn();
            media_external_ids::Entity::find()
                .select_only()
                .column(media_external_ids::Column::MediaItemId)
                .column(media_external_ids::Column::ExternalId)
                .filter(media_external_ids::Column::Provider.eq("imdb"))
                .into_tuple()
                .all(conn)
                .await?
        };
        let mut updates: Vec<(i64, f64, i32)> = Vec::new();
        for (media_item_id, external_id) in ext_rows {
            let key = external_id.trim().to_ascii_lowercase();
            if let Some(&(rating, votes)) = ratings_by_imdb_id.get(&key)
                && rating.is_finite()
                && (0.0..=10.0).contains(&rating)
                && votes >= 0
            {
                updates.push((media_item_id, rating, votes));
            }
        }
        if updates.is_empty() {
            return Ok(0);
        }
        let now = Utc::now().fixed_offset();
        let mut updated_count = 0usize;
        for chunk in updates.chunks(250) {
            let chunk_vec = chunk.to_vec();
            let count = self
                .db
                .write_tx(|tx| {
                    let chunk_vec = chunk_vec.clone();
                    Box::pin(async move {
                        let chunk_ids: Vec<i64> = chunk_vec.iter().map(|(id, _, _)| *id).collect();
                        let existing_rows: Vec<(i64, Option<f64>, Option<i32>)> =
                            media_items::Entity::find()
                                .select_only()
                                .column(media_items::Column::Id)
                                .column(media_items::Column::ImdbRating)
                                .column(media_items::Column::ImdbVotes)
                                .filter(media_items::Column::Id.is_in(chunk_ids))
                                .into_tuple()
                                .all(tx)
                                .await?;
                        let existing_map: HashMap<i64, (Option<f64>, Option<i32>)> = existing_rows
                            .into_iter()
                            .map(|(id, r, v)| (id, (r, v)))
                            .collect();

                        let mut n = 0usize;
                        for (media_id, rating, votes) in chunk_vec {
                            if let Some(&(cur_r, cur_v)) = existing_map.get(&media_id)
                                && (cur_r != Some(rating) || cur_v != Some(votes))
                            {
                                media_items::Entity::update_many()
                                    .col_expr(
                                        media_items::Column::ImdbRating,
                                        Expr::value(Some(rating)),
                                    )
                                    .col_expr(
                                        media_items::Column::ImdbVotes,
                                        Expr::value(Some(votes)),
                                    )
                                    .col_expr(media_items::Column::UpdatedAt, Expr::value(now))
                                    .filter(media_items::Column::Id.eq(media_id))
                                    .exec(tx)
                                    .await?;
                                n += 1;
                            }
                        }
                        Ok::<_, CoreError>(n)
                    })
                })
                .await?;
            updated_count += count;
        }
        Ok(updated_count)
    }
}

fn model_to_item_summary(row: media_items::Model) -> MediaItemSummary {
    let media_type = row.media_type.parse::<MediaType>().unwrap_or(MediaType::Movie);
    MediaItemSummary {
        id: MediaItemId::new(row.id),
        media_type,
        title: row.title,
        sort_title: row.sort_title,
        year: row.year,
        status: row.status,
        poster_url: row.poster_url,
        backdrop_url: row.backdrop_url,
        tmdb_rating: row.tmdb_rating,
        tmdb_votes: row.tmdb_votes,
        imdb_rating: row.imdb_rating,
        imdb_votes: row.imdb_votes,
        collection_id: row.collection_id.map(CollectionId::new),
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    }
}

async fn hydrate_media_item_detail(
    conn: &DatabaseConnection,
    row: media_items::Model,
) -> Result<MediaItemDetail, CoreError> {
    let media_type = row.media_type.parse::<MediaType>().unwrap_or(MediaType::Movie);
    let movie_details_row = if media_type == MediaType::Movie {
        movie_details::Entity::find_by_id(row.id).one(conn).await?
    } else {
        None
    };
    let series_details_row = if media_type != MediaType::Movie {
        series_details::Entity::find_by_id(row.id).one(conn).await?
    } else {
        None
    };

    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_external_ids::Column::Provider)
        .all(conn)
        .await?;
    let external_ids = ext_rows
        .into_iter()
        .filter_map(|e| {
            e.provider
                .parse::<ExternalIdProvider>()
                .ok()
                .map(|provider| ExternalIdView {
                    provider,
                    external_id: e.external_id,
                })
        })
        .collect();

    let alias_rows = media_aliases::Entity::find()
        .filter(media_aliases::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_aliases::Column::Id)
        .all(conn)
        .await?;
    let aliases = alias_rows
        .into_iter()
        .map(|a| MediaAliasView {
            alias: a.alias,
            language: a.language,
            source: a.source,
        })
        .collect();

    let genre_id_subquery = Query::select()
        .column(media_item_genres::Column::GenreId)
        .from(media_item_genres::Entity)
        .and_where(Expr::col(media_item_genres::Column::MediaItemId).eq(row.id))
        .to_owned();
    let genre_list = genres::Entity::find()
        .filter(genres::Column::Id.in_subquery(genre_id_subquery))
        .order_by_asc(genres::Column::Name)
        .all(conn)
        .await?
        .into_iter()
        .map(|g| GenreView {
            id: GenreId::new(g.id),
            name: g.name,
        })
        .collect();

    let credit_rows = media_item_credits::Entity::find()
        .filter(media_item_credits::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_item_credits::Column::CreditType)
        .order_by_asc(media_item_credits::Column::BillingOrder)
        .order_by_asc(media_item_credits::Column::Id)
        .all(conn)
        .await?;
    let credits = if credit_rows.is_empty() {
        Vec::new()
    } else {
        let person_ids: Vec<i64> = credit_rows.iter().map(|c| c.person_id).collect();
        let person_map: HashMap<i64, people::Model> = people::Entity::find()
            .filter(people::Column::Id.is_in(person_ids))
            .all(conn)
            .await?
            .into_iter()
            .map(|p| (p.id, p))
            .collect();
        credit_rows
            .into_iter()
            .filter_map(|c| {
                let p = person_map.get(&c.person_id)?;
                Some(MediaCreditView {
                    person_id: PersonId::new(p.id),
                    tmdb_person_id: p.tmdb_id,
                    name: p.name.clone(),
                    profile_url: p.profile_url.clone(),
                    credit_type: c.credit_type,
                    department: c.department,
                    job: c.job,
                    character_name: c.character_name,
                    billing_order: c.billing_order,
                })
            })
            .collect()
    };

    let seasons = if media_type == MediaType::Movie {
        Vec::new()
    } else {
        let season_rows = seasons::Entity::find()
            .filter(seasons::Column::MediaItemId.eq(row.id))
            .order_by_asc(seasons::Column::SeasonNumber)
            .all(conn)
            .await?;
        let episode_rows = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(row.id))
            .order_by_asc(episodes::Column::SeasonNumber)
            .order_by_asc(episodes::Column::EpisodeNumber)
            .all(conn)
            .await?;

        let mut eps_by_season: HashMap<i64, Vec<EpisodeView>> = HashMap::new();
        for ep in episode_rows {
            eps_by_season
                .entry(ep.season_id)
                .or_default()
                .push(EpisodeView {
                    id: EpisodeId::new(ep.id),
                    season_id: SeasonId::new(ep.season_id),
                    season_number: ep.season_number,
                    episode_number: ep.episode_number,
                    absolute_number: ep.absolute_number,
                    scene_season_number: ep.scene_season_number,
                    scene_episode_number: ep.scene_episode_number,
                    scene_absolute_number: ep.scene_absolute_number,
                    title: ep.title,
                    overview: ep.overview,
                    air_date: ep.air_date,
                    air_timestamp: ep.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
                    runtime_mins: ep.runtime_mins,
                });
        }

        season_rows
            .into_iter()
            .map(|s| {
                let episodes = eps_by_season.remove(&s.id).unwrap_or_default();
                SeasonWithEpisodesView {
                    id: SeasonId::new(s.id),
                    season_number: s.season_number,
                    name: s.name,
                    overview: s.overview,
                    poster_url: s.poster_url,
                    air_date: s.air_date,
                    episodes,
                }
            })
            .collect()
    };

    let collection_name = if let Some(cid) = row.collection_id {
        collections::Entity::find_by_id(cid)
            .one(conn)
            .await?
            .map(|c| c.title)
    } else {
        None
    };

    let rating_rows = media_ratings::Entity::find()
        .filter(media_ratings::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_ratings::Column::Source)
        .all(conn)
        .await?;
    let ratings = rating_rows
        .into_iter()
        .filter_map(|r| {
            r.source
                .parse::<marquee_domain::RatingSource>()
                .ok()
                .map(|source| MediaRatingView {
                    source,
                    score: r.score,
                    normalized_score: r.normalized_score,
                    votes: r.votes,
                    url: r.url,
                    fetched_at: r.fetched_at.with_timezone(&Utc),
                })
        })
        .collect();

    Ok(MediaItemDetail {
        id: MediaItemId::new(row.id),
        media_type,
        title: row.title,
        sort_title: row.sort_title,
        year: row.year,
        overview: row.overview,
        status: row.status,
        poster_url: row.poster_url,
        backdrop_url: row.backdrop_url,
        runtime_mins: row.runtime_mins,
        content_rating: row.content_rating,
        tmdb_rating: row.tmdb_rating,
        tmdb_votes: row.tmdb_votes,
        imdb_rating: row.imdb_rating,
        imdb_votes: row.imdb_votes,
        original_language: row.original_language,
        collection_id: row.collection_id.map(CollectionId::new),
        collection_name,
        last_metadata_sync_at: row.last_metadata_sync_at.map(|ts| ts.with_timezone(&Utc)),
        movie_details: movie_details_row.map(|md| MovieDetailsView {
            in_cinemas_date: md.in_cinemas_date,
            digital_release_date: md.digital_release_date,
            physical_release_date: md.physical_release_date,
        }),
        series_details: series_details_row.map(|sd| SeriesDetailsView {
            series_type: sd.series_type.parse::<SeriesType>().unwrap_or(SeriesType::Standard),
            broadcast_type: sd.broadcast_type,
            network_name: sd.network_name,
            episode_ordering: sd
                .episode_ordering
                .parse::<EpisodeOrdering>()
                .unwrap_or(EpisodeOrdering::TmdbAired),
            tmdb_episode_group_id: sd.tmdb_episode_group_id,
        }),
        external_ids,
        aliases,
        genres: genre_list,
        ratings,
        credits,
        seasons,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
}

/// Populates `posters` with sanitized local catalog poster URLs for the given TMDB IDs using
/// bounded 500-ID `IN` chunks (read-only). Existing keys in `posters` are preserved.
pub(crate) async fn load_known_catalog_posters(
    conn: &DatabaseConnection,
    tmdb_ids: &[i32],
    posters: &mut HashMap<(MediaType, i32), String>,
) -> Result<(), CoreError> {
    let unique_ext_ids: Vec<String> = tmdb_ids
        .iter()
        .copied()
        .collect::<std::collections::HashSet<i32>>()
        .into_iter()
        .map(|id| id.to_string())
        .collect();
    if unique_ext_ids.is_empty() {
        return Ok(());
    }
    let mut ext_rows = Vec::new();
    for chunk in unique_ext_ids.chunks(500) {
        let rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]))
            .filter(media_external_ids::Column::ExternalId.is_in(chunk.iter().cloned()))
            .all(conn)
            .await?;
        ext_rows.extend(rows);
    }
    if ext_rows.is_empty() {
        return Ok(());
    }
    let media_ids: Vec<i64> = ext_rows
        .iter()
        .map(|e| e.media_item_id)
        .collect::<std::collections::HashSet<i64>>()
        .into_iter()
        .collect();
    let mut item_posters: HashMap<i64, String> = HashMap::new();
    for chunk in media_ids.chunks(500) {
        let rows: Vec<(i64, Option<String>)> = media_items::Entity::find()
            .select_only()
            .column(media_items::Column::Id)
            .column(media_items::Column::PosterUrl)
            .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
            .filter(media_items::Column::PosterUrl.is_not_null())
            .into_tuple()
            .all(conn)
            .await?;
        for (id, poster_opt) in rows {
            if let Some(clean) = crate::sanitize_poster_url(poster_opt.as_deref()) {
                item_posters.insert(id, clean);
            }
        }
    }
    for ext in ext_rows {
        if let (Ok(tid), Some(poster)) = (
            ext.external_id.trim().parse::<i32>(),
            item_posters.get(&ext.media_item_id),
        ) {
            if ext.provider == "tmdb_movie" {
                posters
                    .entry((MediaType::Movie, tid))
                    .or_insert_with(|| poster.clone());
            } else {
                posters
                    .entry((MediaType::Series, tid))
                    .or_insert_with(|| poster.clone());
                posters
                    .entry((MediaType::Anime, tid))
                    .or_insert_with(|| poster.clone());
            }
        }
    }
    Ok(())
}

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use chrono::Utc;
use futures::future::join_all;
use marquee_db::entities::{
    collection_parts, episodes, media_aliases, media_external_ids, media_items, movie_details,
    seasons, series_details, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups_with_options,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, QualityProfileId, SeriesType,
    VersionTargetId,
};
use marquee_integrations::metadata::{
    AnimeCourContext, TmdbClient, XemEpisodeMapping, collect_unique_aliases,
};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, Set,
};

use super::CatalogService;
use super::episodes::{apply_anime_episode_correlation_in_tx, sync_seasons_and_episodes_in_tx};
use super::merge::merge_media_items_in_tx;
use super::types::{
    AnimeMappingQuery, MediaItemDetail, UpsertAliasInput, UpsertEpisodeInput, UpsertSeasonInput,
};
use super::validation::{
    MAX_BROADCAST_TYPE_CHARS, MAX_CONTENT_RATING_CHARS, MAX_DATE_CHARS, MAX_IMAGE_URL_CHARS,
    MAX_LANGUAGE_CHARS, MAX_NETWORK_NAME_CHARS, clean_opt_len, clean_opt_text, clean_status,
    compute_sort_title, normalize_aliases, normalize_external_ids, normalize_genres,
    sanitize_title_for_sync, sync_aliases, sync_credits, sync_genres, upsert_external_ids,
};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::quality::{QualityService, load_compiled_ruleset_from_db};
use crate::settings::SettingsService;

const MAX_CONCURRENT_SEASON_FETCHES: usize = 6;
const MAX_ANILIST_COURS_PER_REFRESH: usize = 8;

/// Heuristic to auto-detect `SeriesType::Daily` (e.g. *The Daily Show*, *The Late Show*,
/// *Jeopardy!*) without misclassifying weekly talk/news shows (e.g. *Last Week Tonight*):
/// requires talk/news metadata AND at least one regular season with >= 3 distinct episode
/// air dates falling within a 7-day window.
pub(crate) fn detect_daily_series(
    show_type: Option<&str>,
    genres: &[String],
    seasons: &[UpsertSeasonInput],
) -> bool {
    let is_talk_or_news = show_type.is_some_and(|st| {
        let low = st.trim().to_ascii_lowercase();
        matches!(low.as_str(), "talk show" | "news")
    }) || genres.iter().any(|g| {
        let low = g.trim().to_ascii_lowercase();
        matches!(low.as_str(), "talk" | "news")
    });
    if !is_talk_or_news {
        return false;
    }

    for season in seasons.iter().filter(|s| s.season_number > 0) {
        let mut dates: Vec<chrono::NaiveDate> = season
            .episodes
            .iter()
            .filter_map(|e| e.air_date.as_deref())
            .filter_map(|d| chrono::NaiveDate::parse_from_str(d.trim(), "%Y-%m-%d").ok())
            .collect();
        if dates.len() < 3 {
            continue;
        }
        dates.sort_unstable();
        dates.dedup();
        if dates
            .windows(3)
            .any(|w| (w[2] - w[0]).num_days() <= 7)
        {
            return true;
        }
    }
    false
}

/// Deletes any orphaned ghost `media_items` (rows with zero `version_targets`) that currently
/// hold one of `ext_ids`, so matching/rematching is never blocked by stale leftovers from
/// previously deleted libraries.
async fn reclaim_orphaned_external_id_owners_in_tx(
    tx: &DatabaseTransaction,
    current_media_item_id: i64,
    ext_ids: &[(ExternalIdProvider, String)],
) -> Result<(), CoreError> {
    let mut candidate_owners: BTreeSet<i64> = BTreeSet::new();
    for (provider, val) in ext_ids {
        if let Some(row) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(val))
            .one(tx)
            .await?
            && row.media_item_id != current_media_item_id
        {
            candidate_owners.insert(row.media_item_id);
        }
    }
    for owner_id in candidate_owners {
        let target_count = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(owner_id))
            .count(tx)
            .await?;
        if target_count == 0 {
            media_items::Entity::delete_by_id(owner_id).exec(tx).await?;
        }
    }
    Ok(())
}

async fn rescore_item_targets_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: MediaItemId,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    rescore_files: bool,
) -> Result<(), CoreError> {
    let targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
        .all(tx)
        .await?;
    if targets.is_empty() {
        return Ok(());
    }
    let ruleset = if let Some(rs) = preloaded_ruleset {
        Some(rs)
    } else if targets.iter().any(|t| t.quality_profile_id.is_some()) {
        Some(Arc::new(load_compiled_ruleset_from_db(tx).await?))
    } else {
        None
    };
    let mut profiles_cache: HashMap<i64, Option<QualityProfile>> = HashMap::new();
    for target in targets {
        let profile_opt = if let Some(pid) = target.quality_profile_id {
            if let Some(cached) = profiles_cache.get(&pid) {
                cached.as_ref()
            } else {
                let loaded =
                    load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid)).await?;
                profiles_cache.insert(pid, loaded);
                profiles_cache.get(&pid).and_then(|o| o.as_ref())
            }
        } else {
            None
        };
        recompute_target_rollups_with_options(
            tx,
            VersionTargetId::new(target.id),
            profile_opt,
            ruleset.as_deref(),
            rescore_files,
        )
        .await?;
    }
    Ok(())
}

async fn fetch_tmdb_aired_seasons(
    tmdb: &TmdbClient,
    tmdb_id: i32,
    seasons_meta: &[marquee_integrations::metadata::TmdbSeasonSummary],
) -> Result<Vec<UpsertSeasonInput>, CoreError> {
    let semaphore = tokio::sync::Semaphore::new(MAX_CONCURRENT_SEASON_FETCHES);
    let season_results = join_all(seasons_meta.iter().map(|s| {
        let sem = &semaphore;
        async move {
            let _permit = sem
                .acquire()
                .await
                .map_err(|_| CoreError::Internal(anyhow::anyhow!("season fetch semaphore closed")))?;
            let eps = tmdb
                .tv_season_episodes(tmdb_id, s.season_number)
                .await
                .map_err(|e| {
                    CoreError::External(format!("TMDB season {} fetch failed: {e}", s.season_number))
                })?;
            Ok::<UpsertSeasonInput, CoreError>(UpsertSeasonInput {
                season_number: s.season_number,
                name: s.name.clone(),
                overview: s.overview.clone(),
                poster_url: s.poster_url.clone(),
                air_date: s.air_date.clone(),
                episodes: eps
                    .into_iter()
                    .map(|e| UpsertEpisodeInput {
                        episode_number: e.episode_number,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: e.title,
                        overview: e.overview,
                        air_date: e.air_date,
                        air_timestamp: None,
                        runtime_mins: e.runtime_mins,
                    })
                    .collect(),
            })
        }
    }))
    .await;

    let mut seasons_input = Vec::with_capacity(season_results.len());
    for res in season_results {
        seasons_input.push(res?);
    }
    Ok(seasons_input)
}

impl CatalogService {
    pub async fn refresh_metadata_with_tmdb(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_metadata_with_settings(id, tmdb, override_tmdb_id, None, None)
            .await
    }

    pub async fn refresh_metadata_with_tmdb_and_quality(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        quality: Option<&QualityService>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_metadata_with_settings(id, tmdb, override_tmdb_id, quality, None)
            .await
    }

    pub async fn refresh_metadata_with_settings(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_or_rematch_inner(id, tmdb, override_tmdb_id, false, quality, settings)
            .await
    }

    pub async fn rematch_media_item_with_settings(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        tmdb_id: i32,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_or_rematch_inner(id, tmdb, Some(tmdb_id), merge_if_exists, quality, settings)
            .await
    }

    async fn refresh_or_rematch_inner(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
    ) -> Result<MediaItemDetail, CoreError> {
        let existing = self.get_item(id).await?;
        let provider = match existing.media_type {
            MediaType::Movie => ExternalIdProvider::TmdbMovie,
            MediaType::Series | MediaType::Anime => ExternalIdProvider::TmdbTv,
        };
        let existing_tmdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == provider)
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&n| n > 0);
        let existing_tvdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == ExternalIdProvider::Tvdb)
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&n| n > 0);
        let existing_imdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == ExternalIdProvider::Imdb)
            .map(|e| e.external_id.trim().to_string())
            .filter(|s| !s.is_empty());

        let tmdb_id = match override_tmdb_id {
            Some(tid) if tid > 0 => tid,
            Some(_) => {
                return Err(CoreError::validation(
                    "tmdb_id must be positive",
                    Some("tmdb_id"),
                ));
            }
            None => match existing_tmdb_id {
                Some(tid) => tid,
                None => {
                    // Resolve missing TMDB ID from TVDB / IMDb external IDs outside any DB tx.
                    let mut resolved: Option<i32> = None;
                    if existing.media_type == MediaType::Movie {
                        if let Some(ref imdb) = existing_imdb_id
                            && let Ok(Some(hit)) = tmdb.find_movie_by_imdb_id(imdb).await
                            && hit.tmdb_id > 0
                        {
                            resolved = Some(hit.tmdb_id);
                        }
                    } else {
                        if let Some(tvdb) = existing_tvdb_id
                            && let Ok(Some(hit)) = tmdb.find_tv_by_tvdb_id(tvdb).await
                            && hit.tmdb_id > 0
                        {
                            resolved = Some(hit.tmdb_id);
                        }
                        if resolved.is_none()
                            && let Some(ref imdb) = existing_imdb_id
                            && let Ok(Some(hit)) = tmdb.find_tv_by_imdb_id(imdb).await
                            && hit.tmdb_id > 0
                        {
                            resolved = Some(hit.tmdb_id);
                        }
                    }
                    resolved.ok_or_else(|| {
                        CoreError::BadRequest(
                            "No TMDB ID is linked to this item yet. Use Fix Match to identify it first."
                                .to_string(),
                        )
                    })?
                }
            },
        };
        let is_rematch = override_tmdb_id.is_some() && existing_tmdb_id != Some(tmdb_id);

        if is_rematch
            && let Some(owner) = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
                .one(self.db.read().conn())
                .await?
            && owner.media_item_id != id.as_i64()
        {
            let owner_target_count = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(owner.media_item_id))
                .count(self.db.read().conn())
                .await?;
            if owner_target_count > 0 {
                let dest_id = MediaItemId::new(owner.media_item_id);
                if !merge_if_exists {
                    let owner_desc = match media_items::Entity::find_by_id(owner.media_item_id)
                        .one(self.db.read().conn())
                        .await?
                    {
                        Some(item) => match item.year {
                            Some(y) => format!("\"{}\" ({y})", item.title),
                            None => format!("\"{}\"", item.title),
                        },
                        None => format!("#{}", owner.media_item_id),
                    };
                    return Err(CoreError::Conflict(format!(
                        "Another media item in your library ({owner_desc}) already uses this TMDB ID"
                    )));
                }
                let preloaded_ruleset = match quality {
                    Some(qs) => Some(qs.compiled_ruleset().await?),
                    None => None,
                };
                let now_utc = Utc::now();
                self.db
                    .write_tx(|tx| {
                        let preloaded_ruleset = preloaded_ruleset.clone();
                        Box::pin(async move {
                            merge_media_items_in_tx(tx, id, dest_id, preloaded_ruleset, now_utc)
                                .await?;
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await?;
                self.events.publish(DomainEvent::MediaUpdated {
                    media_item_id: id,
                    reason: "merged".to_string(),
                });
                self.events.publish(DomainEvent::MediaUpdated {
                    media_item_id: dest_id,
                    reason: "merged".to_string(),
                });
                return self.get_item(dest_id).await;
            }
        }

        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();
        let surviving_id: MediaItemId;

        if existing.media_type == MediaType::Movie {
            let details = tmdb
                .movie_details(tmdb_id)
                .await
                .map_err(|e| CoreError::External(e.to_string()))?;
            let mut raw_ext_ids = vec![(ExternalIdProvider::TmdbMovie, details.tmdb_id.to_string())];
            if let Some(ref imdb) = details.imdb_id {
                raw_ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
            }
            let title = sanitize_title_for_sync(&details.title, &existing.title);
            let sort_title = compute_sort_title(&title);
            let status = clean_status(Some(&details.status));
            let overview = clean_opt_text(details.overview.clone());
            let poster_url = clean_opt_len(details.poster_url.clone(), MAX_IMAGE_URL_CHARS);
            let backdrop_url = clean_opt_len(details.backdrop_url.clone(), MAX_IMAGE_URL_CHARS);
            let content_rating =
                clean_opt_len(details.content_rating.clone(), MAX_CONTENT_RATING_CHARS);
            let original_language =
                clean_opt_len(details.original_language.clone(), MAX_LANGUAGE_CHARS);
            let runtime_mins = details.runtime_mins.filter(|&r| r >= 0);
            let in_cinemas_date = clean_opt_len(details.in_cinemas_date.clone(), MAX_DATE_CHARS);
            let digital_release_date =
                clean_opt_len(details.digital_release_date.clone(), MAX_DATE_CHARS);
            let physical_release_date =
                clean_opt_len(details.physical_release_date.clone(), MAX_DATE_CHARS);
            let genres = normalize_genres(&details.genres);
            let new_tmdb_id = details.tmdb_id;

            // Enrich anime movie external IDs from anime_id_mappings (filtered by movie media_type).
            if original_language
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case("ja"))
                && let Ok(mappings) = self
                    .lookup_anime_mappings_filtered(
                        AnimeMappingQuery {
                            tmdb_id: Some(details.tmdb_id),
                            imdb_id: details.imdb_id.clone(),
                            ..Default::default()
                        },
                        Some("movie"),
                    )
                    .await
                && let Some(first) = mappings.first()
            {
                if let Some(al) = first.anilist_id {
                    raw_ext_ids.push((ExternalIdProvider::Anilist, al.to_string()));
                }
                if let Some(adb) = first.anidb_id {
                    raw_ext_ids.push((ExternalIdProvider::Anidb, adb.to_string()));
                }
                if let Some(mal) = first.mal_id {
                    raw_ext_ids.push((ExternalIdProvider::Mal, mal.to_string()));
                }
            }
            let ext_ids = normalize_external_ids(&raw_ext_ids)?;

            let mut raw_aliases = Vec::new();
            if let Some(orig) = details
                .original_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&title))
            {
                raw_aliases.push(UpsertAliasInput {
                    alias: orig.to_string(),
                    language: original_language.clone(),
                    source: "tmdb".to_string(),
                });
            }
            for alt in &details.alternative_titles {
                if !alt.eq_ignore_ascii_case(&title) {
                    raw_aliases.push(UpsertAliasInput {
                        alias: alt.clone(),
                        language: None,
                        source: "tmdb".to_string(),
                    });
                }
            }
            let aliases = normalize_aliases(&raw_aliases);

            let rescore_files = is_rematch
                || existing.original_language != original_language
                || existing.runtime_mins != runtime_mins;
            let preloaded_ruleset = if rescore_files {
                match quality {
                    Some(qs) => Some(qs.compiled_ruleset().await?),
                    None => None,
                }
            } else {
                None
            };

            surviving_id = self
                .db
                .write_tx(|tx| {
                    let title = title.clone();
                    let sort_title = sort_title.clone();
                    let status = status.clone();
                    let overview = overview.clone();
                    let poster_url = poster_url.clone();
                    let backdrop_url = backdrop_url.clone();
                    let content_rating = content_rating.clone();
                    let original_language = original_language.clone();
                    let in_cinemas_date = in_cinemas_date.clone();
                    let digital_release_date = digital_release_date.clone();
                    let physical_release_date = physical_release_date.clone();
                    let ext_ids = ext_ids.clone();
                    let aliases = aliases.clone();
                    let genres = genres.clone();
                    let credits = details.credits.clone();
                    let preloaded_ruleset = preloaded_ruleset.clone();
                    let year = details.year;
                    let tmdb_rating = details.vote_average;
                    let tmdb_votes = details.vote_count;
                    Box::pin(async move {
                        if is_rematch
                            && merge_if_exists
                            && let Some(owner) = media_external_ids::Entity::find()
                                .filter(
                                    media_external_ids::Column::Provider
                                        .eq(ExternalIdProvider::TmdbMovie.as_str()),
                                )
                                .filter(
                                    media_external_ids::Column::ExternalId
                                        .eq(new_tmdb_id.to_string()),
                                )
                                .one(tx)
                                .await?
                            && owner.media_item_id != id.as_i64()
                            && version_targets::Entity::find()
                                .filter(version_targets::Column::MediaItemId.eq(owner.media_item_id))
                                .count(tx)
                                .await?
                                > 0
                        {
                            let dest_id = MediaItemId::new(owner.media_item_id);
                            merge_media_items_in_tx(tx, id, dest_id, preloaded_ruleset, now_utc)
                                .await?;
                            return Ok::<MediaItemId, CoreError>(dest_id);
                        }

                        if is_rematch {
                            reclaim_orphaned_external_id_owners_in_tx(tx, id.as_i64(), &ext_ids)
                                .await?;
                        }

                        let model = media_items::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Media item {id} not found"))
                            })?;
                        let mut current_collection_id = if is_rematch {
                            None
                        } else {
                            model.collection_id
                        };
                        let mut am: media_items::ActiveModel = model.into();
                        am.title = Set(title);
                        am.sort_title = Set(sort_title);
                        am.year = Set(year);
                        am.overview = Set(overview);
                        am.status = Set(status);
                        am.poster_url = Set(poster_url);
                        am.backdrop_url = Set(backdrop_url);
                        am.runtime_mins = Set(runtime_mins);
                        am.content_rating = Set(content_rating);
                        if tmdb_rating.is_some() || is_rematch {
                            am.tmdb_rating = Set(tmdb_rating);
                        }
                        if tmdb_votes.is_some() || is_rematch {
                            am.tmdb_votes = Set(tmdb_votes);
                        }
                        if is_rematch {
                            am.imdb_rating = Set(None);
                            am.imdb_votes = Set(None);
                        }
                        am.original_language = Set(original_language);
                        if is_rematch {
                            am.collection_id = Set(None);
                        }
                        am.last_metadata_sync_at = Set(Some(now));
                        am.metadata_refresh_failed_at = Set(None);
                        am.updated_at = Set(now);
                        am.update(tx).await?;

                        if is_rematch {
                            // Unlink stale collection_parts pointing to this media item so the old
                            // collection no longer reports the rematched movie as owned.
                            collection_parts::Entity::update_many()
                                .col_expr(
                                    collection_parts::Column::MediaItemId,
                                    Expr::value(Option::<i64>::None),
                                )
                                .filter(collection_parts::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;

                            // Purge stale non-manual aliases from the old match.
                            media_aliases::Entity::delete_many()
                                .filter(media_aliases::Column::MediaItemId.eq(id.as_i64()))
                                .filter(media_aliases::Column::Source.ne("manual"))
                                .exec(tx)
                                .await?;
                        }

                        let md = movie_details::ActiveModel {
                            media_item_id: Set(id.as_i64()),
                            in_cinemas_date: Set(in_cinemas_date),
                            digital_release_date: Set(digital_release_date),
                            physical_release_date: Set(physical_release_date),
                            collection_checked_at: Set(Some(now)),
                        };
                        movie_details::Entity::insert(md)
                            .on_conflict(
                                OnConflict::column(movie_details::Column::MediaItemId)
                                    .update_columns([
                                        movie_details::Column::InCinemasDate,
                                        movie_details::Column::DigitalReleaseDate,
                                        movie_details::Column::PhysicalReleaseDate,
                                        movie_details::Column::CollectionCheckedAt,
                                    ])
                                    .to_owned(),
                            )
                            .exec(tx)
                            .await?;

                        upsert_external_ids(tx, id.as_i64(), &ext_ids, is_rematch).await?;
                        sync_aliases(tx, id.as_i64(), &aliases).await?;
                        sync_genres(tx, id.as_i64(), &genres).await?;
                        if !credits.is_empty() || is_rematch {
                            sync_credits(tx, id.as_i64(), &credits).await?;
                        }

                        // Link any already-known local collection_parts for the resolved TMDB ID.
                        if new_tmdb_id > 0 {
                            let matching_parts = collection_parts::Entity::find()
                                .filter(collection_parts::Column::TmdbMovieId.eq(new_tmdb_id))
                                .order_by_asc(collection_parts::Column::CollectionId)
                                .all(tx)
                                .await?;
                            let mut linked_cid: Option<i64> = None;
                            for part in matching_parts {
                                let cid = part.collection_id;
                                if part.media_item_id != Some(id.as_i64()) {
                                    let mut active_part: collection_parts::ActiveModel =
                                        part.into();
                                    active_part.media_item_id = Set(Some(id.as_i64()));
                                    active_part.update(tx).await?;
                                }
                                if linked_cid.is_none() {
                                    linked_cid = Some(cid);
                                }
                            }
                            if current_collection_id.is_none()
                                && let Some(cid) = linked_cid
                            {
                                media_items::Entity::update_many()
                                    .col_expr(
                                        media_items::Column::CollectionId,
                                        Expr::value(Some(cid)),
                                    )
                                    .filter(media_items::Column::Id.eq(id.as_i64()))
                                    .exec(tx)
                                    .await?;
                                current_collection_id = Some(cid);
                            }
                        }
                        let _ = current_collection_id;

                        if rescore_files {
                            rescore_item_targets_in_tx(tx, id, preloaded_ruleset, true).await?;
                        }

                        Ok::<MediaItemId, CoreError>(id)
                    })
                })
                .await?;

            if surviving_id == id
                && let Some(col_tmdb_id) = details.collection_tmdb_id
                && let Err(err) = self.sync_collection_from_tmdb(tmdb, col_tmdb_id).await
            {
                tracing::warn!(
                    media_item_id = %id,
                    collection_tmdb_id = col_tmdb_id,
                    error = %err,
                    "failed syncing movie collection during metadata refresh"
                );
            }
        } else {
            let meta_settings = match settings {
                Some(s) => s.get_metadata().await.ok().map(|v| v.settings),
                None => None,
            };

            let details = tmdb
                .tv_details(tmdb_id)
                .await
                .map_err(|e| CoreError::External(e.to_string()))?;

            let (effective_ordering, effective_group_id) = if is_rematch {
                (EpisodeOrdering::TmdbAired, None)
            } else {
                existing
                    .series_details
                    .as_ref()
                    .map(|sd| (sd.episode_ordering, sd.tmdb_episode_group_id.clone()))
                    .unwrap_or((EpisodeOrdering::TmdbAired, None))
            };

            let effective_tvdb_id = details
                .tvdb_id
                .or_else(|| (!is_rematch).then_some(existing_tvdb_id).flatten());
            let effective_imdb_id = details
                .imdb_id
                .clone()
                .or_else(|| (!is_rematch).then(|| existing_imdb_id.clone()).flatten());

            // 1. Fetch episodes according to active series_details.episode_ordering (outside DB tx).
            let (mut seasons_input, full_sync_succeeded): (Vec<UpsertSeasonInput>, bool) =
                match effective_ordering {
                    EpisodeOrdering::TmdbEpisodeGroup => {
                        if let Some(ref group_id) = effective_group_id {
                            let group_details = tmdb
                                .tv_episode_group_details(group_id)
                                .await
                                .map_err(|e| {
                                    CoreError::External(format!(
                                        "TMDB episode group '{group_id}' fetch failed: {e}"
                                    ))
                                })?;
                            let mapped = group_details
                                .groups
                                .into_iter()
                                .map(|g| UpsertSeasonInput {
                                    season_number: g.order,
                                    name: (!g.name.trim().is_empty()).then_some(g.name),
                                    overview: None,
                                    poster_url: None,
                                    air_date: None,
                                    episodes: g
                                        .episodes
                                        .into_iter()
                                        .map(|e| UpsertEpisodeInput {
                                            episode_number: e.episode_number,
                                            absolute_number: None,
                                            scene_season_number: None,
                                            scene_episode_number: None,
                                            scene_absolute_number: None,
                                            title: e.title,
                                            overview: e.overview,
                                            air_date: e.air_date,
                                            air_timestamp: None,
                                            runtime_mins: e.runtime_mins,
                                        })
                                        .collect(),
                                })
                                .collect();
                            (mapped, true)
                        } else {
                            (fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons).await?, true)
                        }
                    }
                    EpisodeOrdering::TvdbAired => {
                        let tvdb_client = match settings {
                            Some(s) => s.tvdb_client().await.ok(),
                            None => None,
                        };
                        if let (Some(tvdb), Some(tid)) = (tvdb_client, effective_tvdb_id) {
                            let lang = meta_settings
                                .as_ref()
                                .map(|m| m.prefer_english_titles)
                                .unwrap_or(true)
                                .then_some("eng");
                            match tvdb.series_episodes_in_language(tid, "default", lang).await {
                                Ok(tvdb_eps) if !tvdb_eps.is_empty() => {
                                    let tmdb_seasons_by_num: HashMap<i32, &_> = details
                                        .seasons
                                        .iter()
                                        .map(|s| (s.season_number, s))
                                        .collect();
                                    let mut grouped: BTreeMap<i32, Vec<UpsertEpisodeInput>> =
                                        BTreeMap::new();
                                    for ep in tvdb_eps {
                                        grouped.entry(ep.season_number).or_default().push(
                                            UpsertEpisodeInput {
                                                episode_number: ep.episode_number,
                                                absolute_number: ep.absolute_number,
                                                scene_season_number: None,
                                                scene_episode_number: None,
                                                scene_absolute_number: None,
                                                title: ep.title,
                                                overview: ep.overview,
                                                air_date: ep.air_date,
                                                air_timestamp: None,
                                                runtime_mins: ep.runtime_mins,
                                            },
                                        );
                                    }
                                    let mapped = grouped
                                        .into_iter()
                                        .map(|(snum, eps)| {
                                            let meta = tmdb_seasons_by_num.get(&snum);
                                            UpsertSeasonInput {
                                                season_number: snum,
                                                name: meta.and_then(|m| m.name.clone()),
                                                overview: meta.and_then(|m| m.overview.clone()),
                                                poster_url: meta.and_then(|m| m.poster_url.clone()),
                                                air_date: meta.and_then(|m| m.air_date.clone()),
                                                episodes: eps,
                                            }
                                        })
                                        .collect();
                                    (mapped, true)
                                }
                                Ok(_) => (
                                    fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons)
                                        .await?,
                                    false,
                                ),
                                Err(err) => {
                                    tracing::warn!(
                                        media_item_id = %id,
                                        tvdb_id = tid,
                                        error = %err,
                                        "TVDB episode fetch failed under tvdb_aired ordering; falling back to TMDB without pruning"
                                    );
                                    (
                                        fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons)
                                            .await?,
                                        false,
                                    )
                                }
                            }
                        } else {
                            (fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons).await?, true)
                        }
                    }
                    EpisodeOrdering::TmdbAired | EpisodeOrdering::Absolute => {
                        (fetch_tmdb_aired_seasons(tmdb, tmdb_id, &details.seasons).await?, true)
                    }
                };

            // 2. Optional TVMaze enrichment for exact air_timestamps & broadcast/network info (non-fatal).
            let mut tvmaze_id: Option<i64> = None;
            let mut tvmaze_broadcast_type: Option<String> = None;
            let mut tvmaze_network_name: Option<String> = None;
            if let Some(s) = settings
                && meta_settings.as_ref().is_none_or(|m| m.tvmaze_enabled)
                && let Ok(tvmaze) = s.tvmaze_client()
            {
                match tvmaze
                    .fetch_show_and_episodes(
                        effective_imdb_id.as_deref(),
                        effective_tvdb_id,
                        &details.title,
                    )
                    .await
                {
                    Ok(Some((mz_meta, mz_eps))) => {
                        tvmaze_id = Some(mz_meta.tvmaze_id);
                        tvmaze_broadcast_type = clean_opt_len(
                            mz_meta.broadcast_type,
                            MAX_BROADCAST_TYPE_CHARS,
                        );
                        tvmaze_network_name =
                            clean_opt_len(mz_meta.network_name, MAX_NETWORK_NAME_CHARS);
                        type TvMazeAirPair = (Option<chrono::DateTime<Utc>>, Option<i32>);
                        let mut mz_by_pair: HashMap<(i32, i32), TvMazeAirPair> =
                            HashMap::with_capacity(mz_eps.len());
                        let mut mz_by_date: HashMap<String, Option<TvMazeAirPair>> =
                            HashMap::with_capacity(mz_eps.len());
                        for e in mz_eps {
                            let val = (e.air_timestamp, e.runtime_mins);
                            mz_by_pair.insert((e.season, e.episode), val);
                            if let Some(ad) = e.air_date {
                                mz_by_date
                                    .entry(ad)
                                    .and_modify(|slot| *slot = None)
                                    .or_insert(Some(val));
                            }
                        }
                        for season in &mut seasons_input {
                            for ep in &mut season.episodes {
                                let matched = mz_by_pair
                                    .get(&(season.season_number, ep.episode_number))
                                    .copied()
                                    .or_else(|| {
                                        ep.air_date
                                            .as_deref()
                                            .and_then(|d| mz_by_date.get(d.trim()).and_then(|v| *v))
                                    });
                                if let Some((air_ts, runtime)) = matched {
                                    if air_ts.is_some() {
                                        ep.air_timestamp = air_ts;
                                    }
                                    if ep.runtime_mins.is_none() && runtime.is_some() {
                                        ep.runtime_mins = runtime;
                                    }
                                }
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::debug!(
                            media_item_id = %id,
                            error = %err,
                            "TVMaze enrichment failed during metadata refresh (non-fatal)"
                        );
                    }
                }
            }

            // 3. Lookup anime_id_mappings (filtered to non-movie types) to discover AniList/AniDB/MAL IDs.
            let anime_mappings = self
                .lookup_anime_mappings_filtered(
                    AnimeMappingQuery {
                        tmdb_id: Some(details.tmdb_id),
                        tvdb_id: effective_tvdb_id,
                        imdb_id: effective_imdb_id.clone(),
                        ..Default::default()
                    },
                    Some("series"),
                )
                .await
                .unwrap_or_default();

            let mut sorted_mappings = anime_mappings;
            sorted_mappings.sort_by_key(|m| {
                (
                    m.season_tmdb.or(m.season_tvdb).unwrap_or(i32::MAX),
                    m.anilist_id.unwrap_or(i32::MAX),
                    m.id.as_i64(),
                )
            });

            let discovered_anilist_id = sorted_mappings.iter().find_map(|m| m.anilist_id);
            let discovered_anidb_id = sorted_mappings.iter().find_map(|m| m.anidb_id);
            let discovered_mal_id = sorted_mappings.iter().find_map(|m| m.mal_id);

            let mut raw_ext_ids = vec![(ExternalIdProvider::TmdbTv, details.tmdb_id.to_string())];
            if let Some(tvdb) = effective_tvdb_id {
                raw_ext_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
            }
            if let Some(ref imdb) = effective_imdb_id {
                raw_ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
            }
            if let Some(mz_id) = tvmaze_id {
                raw_ext_ids.push((ExternalIdProvider::Tvmaze, mz_id.to_string()));
            }
            if let Some(al) = discovered_anilist_id {
                raw_ext_ids.push((ExternalIdProvider::Anilist, al.to_string()));
            }
            if let Some(adb) = discovered_anidb_id {
                raw_ext_ids.push((ExternalIdProvider::Anidb, adb.to_string()));
            }
            if let Some(mal) = discovered_mal_id {
                raw_ext_ids.push((ExternalIdProvider::Mal, mal.to_string()));
            }
            let ext_ids = normalize_external_ids(&raw_ext_ids)?;

            let title = sanitize_title_for_sync(&details.title, &existing.title);
            let sort_title = compute_sort_title(&title);
            let status = clean_status(Some(&details.status));
            let overview = clean_opt_text(details.overview.clone());
            let poster_url = clean_opt_len(details.poster_url.clone(), MAX_IMAGE_URL_CHARS);
            let backdrop_url = clean_opt_len(details.backdrop_url.clone(), MAX_IMAGE_URL_CHARS);
            let content_rating =
                clean_opt_len(details.content_rating.clone(), MAX_CONTENT_RATING_CHARS);
            let original_language =
                clean_opt_len(details.original_language.clone(), MAX_LANGUAGE_CHARS);
            let runtime_mins = details.runtime_mins.filter(|&r| r >= 0);
            let cleaned_network =
                clean_opt_len(details.network_name.clone(), MAX_NETWORK_NAME_CHARS)
                    .or(tvmaze_network_name);
            let genres = normalize_genres(&details.genres);

            let mut raw_aliases = Vec::new();
            if let Some(orig) = details
                .original_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&title))
            {
                raw_aliases.push(UpsertAliasInput {
                    alias: orig.to_string(),
                    language: original_language.clone(),
                    source: "tmdb".to_string(),
                });
            }
            for alt in &details.alternative_titles {
                if !alt.eq_ignore_ascii_case(&title) {
                    raw_aliases.push(UpsertAliasInput {
                        alias: alt.clone(),
                        language: None,
                        source: "tmdb".to_string(),
                    });
                }
            }
            let auto_daily = existing.media_type != MediaType::Anime
                && detect_daily_series(
                    details.show_type.as_deref(),
                    &genres,
                    &seasons_input,
                );

            // 4. Optional TheXEM + AniList cour enrichment for anime/Japanese series (non-fatal).
            let is_anime_like = existing.media_type == MediaType::Anime
                || existing
                    .series_details
                    .as_ref()
                    .is_some_and(|sd| sd.series_type == SeriesType::Anime)
                || original_language
                    .as_deref()
                    .is_some_and(|l| l.eq_ignore_ascii_case("ja"))
                || !sorted_mappings.is_empty();

            let mut xem_mappings: Vec<XemEpisodeMapping> = Vec::new();
            let mut cour_contexts: Vec<AnimeCourContext> = Vec::new();
            if is_anime_like
                && let Some(s) = settings
                && let Ok(anime_client) = s.anime_client()
            {
                if let Some(tvdb) = effective_tvdb_id {
                    match anime_client.fetch_xem_by_tvdb(tvdb).await {
                        Ok(rows) => xem_mappings = rows,
                        Err(err) => {
                            tracing::debug!(
                                media_item_id = %id,
                                tvdb_id = tvdb,
                                error = %err,
                                "TheXEM lookup by TVDB failed (non-fatal)"
                            );
                        }
                    }
                }
                if xem_mappings.is_empty()
                    && let Some(adb) = discovered_anidb_id
                {
                    match anime_client.fetch_xem_by_anidb(adb).await {
                        Ok(rows) => xem_mappings = rows,
                        Err(err) => {
                            tracing::debug!(
                                media_item_id = %id,
                                anidb_id = adb,
                                error = %err,
                                "TheXEM lookup by AniDB failed (non-fatal)"
                            );
                        }
                    }
                }

                let regular_season_count = seasons_input
                    .iter()
                    .filter(|s| s.season_number > 0)
                    .map(|s| s.season_number)
                    .collect::<BTreeSet<_>>()
                    .len();
                let mut seen_anilist = BTreeSet::new();
                let unique_cour_mappings: Vec<_> = sorted_mappings
                    .iter()
                    .filter(|m| {
                        m.anilist_id
                            .is_some_and(|al| al > 0 && seen_anilist.insert(al))
                    })
                    .take(MAX_ANILIST_COURS_PER_REFRESH)
                    .collect();

                for m in &unique_cour_mappings {
                    let Some(al_id) = m.anilist_id else {
                        continue;
                    };
                    match anime_client.fetch_anilist_by_id(al_id).await {
                        Ok(Some(info)) => {
                            for alias in collect_unique_aliases(&info, &[]) {
                                if !alias.eq_ignore_ascii_case(&title) {
                                    raw_aliases.push(UpsertAliasInput {
                                        alias,
                                        language: None,
                                        source: "anilist".to_string(),
                                    });
                                }
                            }
                            let verified_season_one = unique_cour_mappings.len() == 1
                                && regular_season_count == 1
                                && m.season_tmdb.is_none()
                                && m.season_tvdb.is_none();
                            cour_contexts.push(AnimeCourContext {
                                anilist_id: al_id,
                                season_tmdb: m.season_tmdb,
                                season_tvdb: m.season_tvdb,
                                episode_count: info.episodes,
                                next_airing: info.next_airing,
                                verified_season_one,
                            });
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::debug!(
                                media_item_id = %id,
                                anilist_id = al_id,
                                error = %err,
                                "AniList cour lookup failed (non-fatal)"
                            );
                        }
                    }
                }
            }

            let aliases = normalize_aliases(&raw_aliases);
            let rescore_files = is_rematch
                || existing.original_language != original_language
                || existing.runtime_mins != runtime_mins;

            let preloaded_ruleset = match quality {
                Some(qs) => Some(qs.compiled_ruleset().await?),
                None => None,
            };

            // Run metadata update, rematch cleanup, episode sync, anime correlation, and rollup
            // recomputation in ONE atomic write transaction.
            let new_tmdb_id = details.tmdb_id;
            surviving_id = self
                .db
                .write_tx(|tx| {
                    let title = title.clone();
                    let sort_title = sort_title.clone();
                    let status = status.clone();
                    let overview = overview.clone();
                    let poster_url = poster_url.clone();
                    let backdrop_url = backdrop_url.clone();
                    let content_rating = content_rating.clone();
                    let original_language = original_language.clone();
                    let cleaned_network = cleaned_network.clone();
                    let tvmaze_broadcast_type = tvmaze_broadcast_type.clone();
                    let ext_ids = ext_ids.clone();
                    let aliases = aliases.clone();
                    let genres = genres.clone();
                    let credits = details.credits.clone();
                    let seasons_input = seasons_input.clone();
                    let xem_mappings = xem_mappings.clone();
                    let cour_contexts = cour_contexts.clone();
                    let preloaded_ruleset = preloaded_ruleset.clone();
                    let year = details.year;
                    let tmdb_rating = details.vote_average;
                    let tmdb_votes = details.vote_count;
                    let existing_mt = existing.media_type;
                    Box::pin(async move {
                        if is_rematch
                            && merge_if_exists
                            && let Some(owner) = media_external_ids::Entity::find()
                                .filter(
                                    media_external_ids::Column::Provider
                                        .eq(ExternalIdProvider::TmdbTv.as_str()),
                                )
                                .filter(
                                    media_external_ids::Column::ExternalId
                                        .eq(new_tmdb_id.to_string()),
                                )
                                .one(tx)
                                .await?
                            && owner.media_item_id != id.as_i64()
                            && version_targets::Entity::find()
                                .filter(version_targets::Column::MediaItemId.eq(owner.media_item_id))
                                .count(tx)
                                .await?
                                > 0
                        {
                            let dest_id = MediaItemId::new(owner.media_item_id);
                            merge_media_items_in_tx(tx, id, dest_id, preloaded_ruleset, now_utc)
                                .await?;
                            return Ok::<MediaItemId, CoreError>(dest_id);
                        }

                        if is_rematch {
                            reclaim_orphaned_external_id_owners_in_tx(tx, id.as_i64(), &ext_ids)
                                .await?;
                        }

                        let model = media_items::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Media item {id} not found"))
                            })?;
                        let mut am: media_items::ActiveModel = model.into();
                        am.title = Set(title);
                        am.sort_title = Set(sort_title);
                        am.year = Set(year);
                        am.overview = Set(overview);
                        am.status = Set(status);
                        am.poster_url = Set(poster_url);
                        am.backdrop_url = Set(backdrop_url);
                        am.runtime_mins = Set(runtime_mins);
                        am.content_rating = Set(content_rating);
                        if tmdb_rating.is_some() || is_rematch {
                            am.tmdb_rating = Set(tmdb_rating);
                        }
                        if tmdb_votes.is_some() || is_rematch {
                            am.tmdb_votes = Set(tmdb_votes);
                        }
                        if is_rematch {
                            am.imdb_rating = Set(None);
                            am.imdb_votes = Set(None);
                        }
                        am.original_language = Set(original_language);
                        am.last_metadata_sync_at = Set(Some(now));
                        am.metadata_refresh_failed_at = Set(None);
                        am.updated_at = Set(now);
                        am.update(tx).await?;

                        if is_rematch
                            || cleaned_network.is_some()
                            || tvmaze_broadcast_type.is_some()
                            || auto_daily
                        {
                            let detected_series_type = if existing_mt == MediaType::Anime {
                                SeriesType::Anime
                            } else if auto_daily {
                                SeriesType::Daily
                            } else {
                                SeriesType::Standard
                            };
                            if let Some(existing_sd) =
                                series_details::Entity::find_by_id(id.as_i64())
                                    .one(tx)
                                    .await?
                            {
                                let next_network = if is_rematch {
                                    cleaned_network
                                } else {
                                    cleaned_network.or(existing_sd.network_name.clone())
                                };
                                let next_broadcast = if is_rematch {
                                    tvmaze_broadcast_type
                                } else {
                                    tvmaze_broadcast_type.or(existing_sd.broadcast_type.clone())
                                };
                                let existing_is_standard =
                                    existing_sd.series_type == SeriesType::Standard.as_str();
                                let mut sd_am: series_details::ActiveModel = existing_sd.into();
                                sd_am.network_name = Set(next_network);
                                sd_am.broadcast_type = Set(next_broadcast);
                                if is_rematch {
                                    sd_am.series_type =
                                        Set(detected_series_type.as_str().to_string());
                                    sd_am.episode_ordering =
                                        Set(EpisodeOrdering::TmdbAired.as_str().to_string());
                                    sd_am.tmdb_episode_group_id = Set(None);
                                } else if auto_daily && existing_is_standard {
                                    sd_am.series_type = Set(SeriesType::Daily.as_str().to_string());
                                }
                                sd_am.update(tx).await?;
                            } else {
                                series_details::ActiveModel {
                                    media_item_id: Set(id.as_i64()),
                                    series_type: Set(detected_series_type.as_str().to_string()),
                                    broadcast_type: Set(tvmaze_broadcast_type),
                                    network_name: Set(cleaned_network),
                                    episode_ordering: Set(EpisodeOrdering::TmdbAired
                                        .as_str()
                                        .to_string()),
                                    tmdb_episode_group_id: Set(None),
                                }
                                .insert(tx)
                                .await?;
                            }
                        }

                        upsert_external_ids(tx, id.as_i64(), &ext_ids, is_rematch).await?;

                        if is_rematch {
                            media_aliases::Entity::delete_many()
                                .filter(media_aliases::Column::MediaItemId.eq(id.as_i64()))
                                .filter(media_aliases::Column::Source.ne("manual"))
                                .exec(tx)
                                .await?;
                            episodes::Entity::delete_many()
                                .filter(episodes::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                            seasons::Entity::delete_many()
                                .filter(seasons::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                        }

                        sync_aliases(tx, id.as_i64(), &aliases).await?;
                        sync_genres(tx, id.as_i64(), &genres).await?;
                        if !credits.is_empty() || is_rematch {
                            sync_credits(tx, id.as_i64(), &credits).await?;
                        }

                        if !seasons_input.is_empty() || is_rematch {
                            sync_seasons_and_episodes_in_tx(
                                tx,
                                id,
                                seasons_input,
                                preloaded_ruleset.clone(),
                                now_utc,
                                full_sync_succeeded && !is_rematch,
                                rescore_files,
                            )
                            .await?;
                        } else if rescore_files {
                            rescore_item_targets_in_tx(tx, id, preloaded_ruleset.clone(), true)
                                .await?;
                        }

                        if !xem_mappings.is_empty() || !cour_contexts.is_empty() {
                            let (_, air_ts_changed) = apply_anime_episode_correlation_in_tx(
                                tx,
                                id,
                                &xem_mappings,
                                &cour_contexts,
                                Some(effective_ordering),
                            )
                            .await?;
                            if air_ts_changed > 0 {
                                rescore_item_targets_in_tx(
                                    tx,
                                    id,
                                    preloaded_ruleset,
                                    false,
                                )
                                .await?;
                            }
                        }

                        Ok::<MediaItemId, CoreError>(id)
                    })
                })
                .await?;
        }

        if surviving_id != id {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: id,
                reason: "merged".to_string(),
            });
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: surviving_id,
                reason: "merged".to_string(),
            });
        } else {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: id,
                reason: if override_tmdb_id.is_some() {
                    "rematched".to_string()
                } else {
                    "metadata_refreshed".to_string()
                },
            });
        }

        self.get_item(surviving_id).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use marquee_db::DbPools;
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::metadata::FribbEntry;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::catalog::UpsertSeriesInput;
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKey;
    use crate::events::EventBus;
    use crate::settings::{MetadataSettings, SettingsService, UpdateMetadataSettingsInput};

    #[tokio::test]
    async fn refresh_supports_episode_group_tvdb_aired_tvdb_resolution_and_rematch_cleanup() {
        let server = MockServer::start().await;

        // 1. TVDB-only show resolves TMDB ID via /find/424536
        Mock::given(method("GET"))
            .and(path("/tmdb/find/424536"))
            .and(query_param("external_source", "tvdb_id"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [],
                "tv_results": [{
                    "id": 209867,
                    "name": "Frieren",
                    "first_air_date": "2023-09-29"
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tmdb/tv/209867"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 209867,
                "name": "Frieren: Beyond Journey's End",
                "original_name": "葬送のフリーレン",
                "first_air_date": "2023-09-29",
                "status": "Returning Series",
                "original_language": "ja",
                "external_ids": { "tvdb_id": 424536, "imdb_id": "tt22248376" },
                "seasons": [{ "season_number": 1, "name": "Season 1" }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tmdb/tv/episode_group/grp-arcs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "grp-arcs",
                "name": "Story Arcs",
                "type": 5,
                "groups": [{
                    "order": 1,
                    "name": "Arc 1",
                    "episodes": [{
                        "order": 0,
                        "episode_number": 1,
                        "name": "Arc Ep 1",
                        "air_date": "2023-09-29"
                    }]
                }]
            })))
            .mount(&server)
            .await;

        // TVDB mock for TvdbAired + prefer_english_titles ("eng")
        Mock::given(method("POST"))
            .and(path("/tvdb/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "token": "tvdb-jwt" }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/tvdb/series/424536/episodes/default/eng"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [{
                        "id": 9001,
                        "name": "TVDB English Title",
                        "aired": "2023-09-29",
                        "runtime": 25,
                        "seasonNumber": 1,
                        "number": 1,
                        "absoluteNumber": 1
                    }]
                },
                "links": { "next": null }
            })))
            .mount(&server)
            .await;

        // Rematch target TMDB 300001
        Mock::given(method("GET"))
            .and(path("/tmdb/tv/300001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 300001,
                "name": "New Show",
                "original_name": "Original New Show",
                "first_air_date": "2024-01-01",
                "status": "Ended",
                "original_language": "en",
                "seasons": [{ "season_number": 1, "name": "Season 1" }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/tmdb/tv/300001/season/1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "episodes": [{
                    "season_number": 1,
                    "episode_number": 1,
                    "name": "Pilot",
                    "air_date": "2024-01-01"
                }]
            })))
            .mount(&server)
            .await;

        let db = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
        let catalog = CatalogService::new(db.clone(), EventBus::new());
        let config = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let settings = SettingsService::new(config, HttpClientFactory::new_default());
        settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: MetadataSettings {
                    tmdb_base_url: format!("{}/tmdb", server.uri()),
                    tvdb_base_url: format!("{}/tvdb", server.uri()),
                    prefer_english_titles: true,
                    tvmaze_enabled: false,
                    ..Default::default()
                },
                tmdb_api_key: Some("tmdb-key".to_string()),
                tvdb_api_key: Some("tvdb-key".to_string()),
                tvdb_pin: None,
                mdblist_api_key: None,
            })
            .await
            .unwrap();

        // Seed Fribb mapping so refresh discovers AniList/AniDB/MAL IDs
        catalog
            .replace_fribb_mappings(&[FribbEntry {
                id: "fribb:al:154587".to_string(),
                anilist_id: Some(154587),
                anidb_id: Some(17617),
                mal_id: Some(52991),
                tmdb_id: Some(209867),
                tvdb_id: Some(424536),
                imdb_id: Some("tt22248376".to_string()),
                media_type: "tv".to_string(),
                season_tmdb: Some(1),
                season_tvdb: Some(1),
            }])
            .await
            .unwrap();

        // Create a TVDB-only show configured with TmdbEpisodeGroup + a manual alias and a metadata alias
        let show = catalog
            .upsert_series(UpsertSeriesInput {
                media_type: MediaType::Anime,
                title: "Frieren".to_string(),
                year: Some(2023),
                overview: None,
                status: Some("continuing".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                series_type: SeriesType::Anime,
                broadcast_type: None,
                network_name: None,
                episode_ordering: EpisodeOrdering::TmdbEpisodeGroup,
                tmdb_episode_group_id: Some("grp-arcs".to_string()),
                external_ids: vec![(ExternalIdProvider::Tvdb, "424536".to_string())],
                aliases: vec![
                    UpsertAliasInput {
                        alias: "My Custom Alias".to_string(),
                        language: None,
                        source: "manual".to_string(),
                    },
                    UpsertAliasInput {
                        alias: "Old Auto Alias".to_string(),
                        language: None,
                        source: "tmdb".to_string(),
                    },
                ],
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        let tmdb = settings.tmdb_client().await.unwrap();

        // Refresh 1: resolves TMDB via TVDB ID, fetches Episode Group, discovers AniList/AniDB/MAL + original_name alias!
        let refreshed = catalog
            .refresh_metadata_with_settings(show.id, &tmdb, None, None, None)
            .await
            .unwrap();
        assert_eq!(refreshed.seasons[0].name.as_deref(), Some("Arc 1"));
        assert_eq!(
            refreshed.seasons[0].episodes[0].title.as_deref(),
            Some("Arc Ep 1")
        );
        assert!(refreshed
            .external_ids
            .iter()
            .any(|e| e.provider == ExternalIdProvider::TmdbTv && e.external_id == "209867"));
        assert!(refreshed
            .external_ids
            .iter()
            .any(|e| e.provider == ExternalIdProvider::Anilist && e.external_id == "154587"));
        assert!(refreshed
            .aliases
            .iter()
            .any(|a| a.alias == "葬送のフリーレン" && a.source == "tmdb"));

        // Switch ordering to TvdbAired and refresh WITH settings -> uses TVDB /episodes/default/eng!
        catalog
            .update_media_item(
                show.id,
                crate::catalog::UpdateMediaItemInput {
                    episode_ordering: Some(EpisodeOrdering::TvdbAired),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let tvdb_refreshed = catalog
            .refresh_metadata_with_settings(show.id, &tmdb, None, None, Some(&settings))
            .await
            .unwrap();
        assert_eq!(
            tvdb_refreshed.seasons[0].episodes[0].title.as_deref(),
            Some("TVDB English Title")
        );
        assert_eq!(tvdb_refreshed.seasons[0].episodes[0].absolute_number, Some(1));

        // Rematch to 300001 -> resets episode_ordering = TmdbAired, clears group_id, purges non-manual aliases, keeps manual alias!
        let rematched = catalog
            .refresh_metadata_with_settings(show.id, &tmdb, Some(300001), None, None)
            .await
            .unwrap();
        let sd = rematched.series_details.unwrap();
        assert_eq!(sd.episode_ordering, EpisodeOrdering::TmdbAired);
        assert_eq!(sd.tmdb_episode_group_id, None);
        assert!(rematched
            .aliases
            .iter()
            .any(|a| a.alias == "My Custom Alias" && a.source == "manual"));
        assert!(!rematched
            .aliases
            .iter()
            .any(|a| a.alias == "Old Auto Alias" || a.alias == "葬送のフリーレン"));
        assert!(rematched
            .aliases
            .iter()
            .any(|a| a.alias == "Original New Show" && a.source == "tmdb"));
    }

    #[test]
    fn detect_daily_series_distinguishes_daily_talk_from_weekly_and_scripted() {
        let mk_season = |dates: &[&str]| UpsertSeasonInput {
            season_number: 1,
            name: None,
            overview: None,
            poster_url: None,
            air_date: None,
            episodes: dates
                .iter()
                .enumerate()
                .map(|(i, d)| UpsertEpisodeInput {
                    episode_number: (i + 1) as i32,
                    absolute_number: None,
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: None,
                    overview: None,
                    air_date: Some((*d).to_string()),
                    air_timestamp: None,
                    runtime_mins: None,
                })
                .collect(),
        };

        // True daily talk show (Mon/Tue/Wed in same week) -> Daily
        let daily_seasons = vec![mk_season(&["2026-03-16", "2026-03-17", "2026-03-18"])];
        assert!(detect_daily_series(
            Some("Talk Show"),
            &["Talk".to_string()],
            &daily_seasons
        ));

        // Weekly talk show (1 ep/week like Last Week Tonight) -> NOT Daily
        let weekly_seasons = vec![mk_season(&["2026-03-01", "2026-03-08", "2026-03-15"])];
        assert!(!detect_daily_series(
            Some("Talk Show"),
            &["Talk".to_string()],
            &weekly_seasons
        ));

        // Scripted binge-drop (all eps on same day, not Talk/News) -> NOT Daily
        let binge_seasons = vec![mk_season(&["2026-03-01", "2026-03-01", "2026-03-01"])];
        assert!(!detect_daily_series(
            Some("Scripted"),
            &["Drama".to_string()],
            &binge_seasons
        ));
    }
}

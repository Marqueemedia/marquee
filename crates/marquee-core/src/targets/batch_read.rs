//! Batched `ReadDb` target/episode/media projection loaders for high-throughput Arr v3 queries.
//!
//! Owns `get_target_scope_infos_batch`, `find_targets_for_episode_ids`, `episode_seasons_batch`,
//! and `load_arr_targets_batch` on [`TargetService`]. Does *not* own mutations (`targets::crud`)
//! or single-target routing evaluation.
//! Invariants: strictly read-only (`ReadDb`), chunked `IN (...)` queries (<= 500 IDs per batch)
//! to stay within SQLite bind parameter limits, omitting unused credits/aliases/ratings.

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use marquee_db::entities::{
    collections, episodes, genres, media_external_ids, media_file_episodes, media_files,
    media_item_genres, media_items, movie_details, seasons, series_details,
    version_target_episodes, version_targets,
};
use marquee_domain::{
    CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId, LibraryId, MediaItemId,
    MediaType, SeasonId, SeriesType, VersionTargetId,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};

use super::TargetService;
use super::types::{MediaFileView, TargetEpisodeView, VersionTargetDetail};
use super::validation::{load_targets_tags_map, model_to_media_file_view, model_to_target_summary};
use crate::catalog::{
    EpisodeView, ExternalIdView, GenreView, MediaItemDetail, MovieDetailsView,
    SeasonWithEpisodesView, SeriesDetailsView,
};
use crate::error::CoreError;

const BATCH_CHUNK_SIZE: usize = 450;

impl TargetService {
    /// Batch-loads `(media_item_id, library_id, media_type)` for a set of target IDs in 2 queries.
    pub async fn get_target_scope_infos_batch(
        &self,
        ids: &[VersionTargetId],
    ) -> Result<HashMap<VersionTargetId, (MediaItemId, LibraryId, MediaType)>, CoreError> {
        let raw_ids: Vec<i64> = ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if raw_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.db.read().conn();
        let mut target_rows: Vec<(i64, i64, i64)> = Vec::new();
        for chunk in raw_ids.chunks(BATCH_CHUNK_SIZE) {
            let batch: Vec<(i64, i64, i64)> = version_targets::Entity::find()
                .select_only()
                .column(version_targets::Column::Id)
                .column(version_targets::Column::MediaItemId)
                .column(version_targets::Column::LibraryId)
                .filter(version_targets::Column::Id.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await?;
            target_rows.extend(batch);
        }
        let media_ids: Vec<i64> = target_rows
            .iter()
            .map(|&(_, mid, _)| mid)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut media_types: HashMap<i64, MediaType> = HashMap::with_capacity(media_ids.len());
        for chunk in media_ids.chunks(BATCH_CHUNK_SIZE) {
            let batch: Vec<(i64, String)> = media_items::Entity::find()
                .select_only()
                .column(media_items::Column::Id)
                .column(media_items::Column::MediaType)
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await?;
            for (mid, mt) in batch {
                let parsed = mt.parse::<MediaType>().unwrap_or(MediaType::Movie);
                media_types.insert(mid, parsed);
            }
        }
        let mut out = HashMap::with_capacity(target_rows.len());
        for (tid, mid, lid) in target_rows {
            if let Some(&mt) = media_types.get(&mid) {
                out.insert(
                    VersionTargetId::new(tid),
                    (MediaItemId::new(mid), LibraryId::new(lid), mt),
                );
            }
        }
        Ok(out)
    }

    /// Indexed batch lookup mapping canonical `episode_id` values to matching
    /// `(episode_id, version_target_id, library_id, media_type)` tuples, optionally scoped to `library_id`.
    pub async fn find_targets_for_episode_ids(
        &self,
        ep_ids: &[EpisodeId],
        library_id: Option<LibraryId>,
    ) -> Result<Vec<(EpisodeId, VersionTargetId, LibraryId, MediaType)>, CoreError> {
        let raw_ep_ids: Vec<i64> = ep_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if raw_ep_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.db.read().conn();
        let mut ep_to_media: Vec<(i64, i64)> = Vec::new();
        for chunk in raw_ep_ids.chunks(BATCH_CHUNK_SIZE) {
            let batch: Vec<(i64, i64)> = episodes::Entity::find()
                .select_only()
                .column(episodes::Column::Id)
                .column(episodes::Column::MediaItemId)
                .filter(episodes::Column::Id.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await?;
            ep_to_media.extend(batch);
        }
        if ep_to_media.is_empty() {
            return Ok(Vec::new());
        }
        let media_ids: Vec<i64> = ep_to_media
            .iter()
            .map(|&(_, mid)| mid)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut media_types: HashMap<i64, MediaType> = HashMap::with_capacity(media_ids.len());
        let mut targets_by_media: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();
        for chunk in media_ids.chunks(BATCH_CHUNK_SIZE) {
            let mt_batch: Vec<(i64, String)> = media_items::Entity::find()
                .select_only()
                .column(media_items::Column::Id)
                .column(media_items::Column::MediaType)
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await?;
            for (mid, mt) in mt_batch {
                if let Ok(parsed) = mt.parse::<MediaType>() {
                    media_types.insert(mid, parsed);
                }
            }

            let mut tq = version_targets::Entity::find()
                .select_only()
                .column(version_targets::Column::Id)
                .column(version_targets::Column::MediaItemId)
                .column(version_targets::Column::LibraryId)
                .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
                .order_by_asc(version_targets::Column::Id);
            if let Some(lib_id) = library_id {
                tq = tq.filter(version_targets::Column::LibraryId.eq(lib_id.as_i64()));
            }
            let t_batch: Vec<(i64, i64, i64)> = tq.into_tuple().all(conn).await?;
            for (tid, mid, lid) in t_batch {
                targets_by_media.entry(mid).or_default().push((tid, lid));
            }
        }
        ep_to_media.sort_by_key(|&(eid, _)| eid);
        let mut out = Vec::new();
        for (eid, mid) in ep_to_media {
            let Some(&mt) = media_types.get(&mid) else {
                continue;
            };
            if let Some(targets) = targets_by_media.get(&mid) {
                for &(tid, lid) in targets {
                    out.push((
                        EpisodeId::new(eid),
                        VersionTargetId::new(tid),
                        LibraryId::new(lid),
                        mt,
                    ));
                }
            }
        }
        Ok(out)
    }

    /// Batch-loads `episode_id -> season_number` in chunked `IN` queries.
    pub async fn episode_seasons_batch(
        &self,
        ep_ids: &[EpisodeId],
    ) -> Result<HashMap<EpisodeId, i32>, CoreError> {
        let raw_ids: Vec<i64> = ep_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if raw_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.db.read().conn();
        let mut out = HashMap::with_capacity(raw_ids.len());
        for chunk in raw_ids.chunks(BATCH_CHUNK_SIZE) {
            let rows: Vec<(i64, i32)> = episodes::Entity::find()
                .select_only()
                .column(episodes::Column::Id)
                .column(episodes::Column::SeasonNumber)
                .filter(episodes::Column::Id.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await?;
            for (eid, sn) in rows {
                out.insert(EpisodeId::new(eid), sn);
            }
        }
        Ok(out)
    }

    /// Batch-loads `(version_target_id, episode_id) -> cutoff_met` for Arr v3 `/episodefile` listings.
    pub async fn target_episode_cutoffs_batch(
        &self,
        target_ids: &[VersionTargetId],
    ) -> Result<HashMap<(VersionTargetId, EpisodeId), bool>, CoreError> {
        let raw_ids: Vec<i64> = target_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if raw_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.db.read().conn();
        let mut out = HashMap::new();
        for chunk in raw_ids.chunks(BATCH_CHUNK_SIZE) {
            let rows: Vec<(i64, i64, bool)> = version_target_episodes::Entity::find()
                .select_only()
                .column(version_target_episodes::Column::VersionTargetId)
                .column(version_target_episodes::Column::EpisodeId)
                .column(version_target_episodes::Column::CutoffMet)
                .filter(version_target_episodes::Column::VersionTargetId.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await?;
            for (tid, eid, cutoff_met) in rows {
                out.insert((VersionTargetId::new(tid), EpisodeId::new(eid)), cutoff_met);
            }
        }
        Ok(out)
    }

    /// Batch-loads `media_item_id -> original_language` in chunked `IN` queries for Arr v3 CF scoring.
    pub async fn original_languages_for_media_ids(
        &self,
        media_ids: &[MediaItemId],
    ) -> Result<HashMap<MediaItemId, String>, CoreError> {
        let raw_ids: Vec<i64> = media_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if raw_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.db.read().conn();
        let mut out = HashMap::with_capacity(raw_ids.len());
        for chunk in raw_ids.chunks(BATCH_CHUNK_SIZE) {
            let rows: Vec<(i64, Option<String>)> = media_items::Entity::find()
                .select_only()
                .column(media_items::Column::Id)
                .column(media_items::Column::OriginalLanguage)
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await?;
            for (mid, lang_opt) in rows {
                if let Some(lang) = lang_opt {
                    out.insert(MediaItemId::new(mid), lang);
                }
            }
        }
        Ok(out)
    }

    /// Batch-loads `(VersionTargetDetail, MediaItemDetail)` pairs for Arr v3 list/projection routes,
    /// skipping unused credits, aliases, ratings, and routing-suggestion evaluations.
    pub async fn load_arr_targets_batch(
        &self,
        target_ids: &[VersionTargetId],
        include_episodes: bool,
    ) -> Result<Vec<(VersionTargetDetail, MediaItemDetail)>, CoreError> {
        let ordered_ids: Vec<i64> = target_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if ordered_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.db.read().conn();

        let mut target_rows: Vec<version_targets::Model> = Vec::with_capacity(ordered_ids.len());
        for chunk in ordered_ids.chunks(BATCH_CHUNK_SIZE) {
            let batch = version_targets::Entity::find()
                .filter(version_targets::Column::Id.is_in(chunk.to_vec()))
                .order_by_asc(version_targets::Column::Id)
                .all(conn)
                .await?;
            target_rows.extend(batch);
        }
        if target_rows.is_empty() {
            return Ok(Vec::new());
        }

        let mut tags_map = load_targets_tags_map(conn, &target_rows).await?;

        // Batch load media_files + media_file_episodes
        let mut files_by_target: HashMap<i64, Vec<MediaFileView>> = HashMap::new();
        let mut all_files: Vec<media_files::Model> = Vec::new();
        for chunk in ordered_ids.chunks(BATCH_CHUNK_SIZE) {
            let batch = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                .order_by_asc(media_files::Column::RelativePath)
                .all(conn)
                .await?;
            all_files.extend(batch);
        }
        if !all_files.is_empty() {
            let file_ids: Vec<i64> = all_files.iter().map(|f| f.id).collect();
            let mut file_ep_map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
            for chunk in file_ids.chunks(BATCH_CHUNK_SIZE) {
                let joins = media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?;
                for j in joins {
                    file_ep_map
                        .entry(j.media_file_id)
                        .or_default()
                        .push(EpisodeId::new(j.episode_id));
                }
            }
            for eps in file_ep_map.values_mut() {
                eps.sort_by_key(|e| e.as_i64());
            }
            for f in all_files {
                let tid = f.version_target_id;
                let eps = file_ep_map.remove(&f.id).unwrap_or_default();
                files_by_target
                    .entry(tid)
                    .or_default()
                    .push(model_to_media_file_view(f, eps));
            }
        }

        // Batch load media items and related tables
        let media_ids: Vec<i64> = target_rows
            .iter()
            .map(|t| t.media_item_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut items_map: HashMap<i64, media_items::Model> = HashMap::with_capacity(media_ids.len());
        let mut movie_map: HashMap<i64, movie_details::Model> = HashMap::new();
        let mut series_map: HashMap<i64, series_details::Model> = HashMap::new();
        let mut ext_map: HashMap<i64, Vec<ExternalIdView>> = HashMap::new();
        let mut genre_ids_by_item: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut all_genre_ids: BTreeSet<i64> = BTreeSet::new();
        let mut collection_ids: BTreeSet<i64> = BTreeSet::new();

        for chunk in media_ids.chunks(BATCH_CHUNK_SIZE) {
            let chunk_vec = chunk.to_vec();
            for row in media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(chunk_vec.clone()))
                .all(conn)
                .await?
            {
                if let Some(cid) = row.collection_id {
                    collection_ids.insert(cid);
                }
                items_map.insert(row.id, row);
            }
            for m in movie_details::Entity::find()
                .filter(movie_details::Column::MediaItemId.is_in(chunk_vec.clone()))
                .all(conn)
                .await?
            {
                movie_map.insert(m.media_item_id, m);
            }
            for s in series_details::Entity::find()
                .filter(series_details::Column::MediaItemId.is_in(chunk_vec.clone()))
                .all(conn)
                .await?
            {
                series_map.insert(s.media_item_id, s);
            }
            for ext in media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk_vec.clone()))
                .order_by_asc(media_external_ids::Column::Provider)
                .all(conn)
                .await?
            {
                if let Ok(provider) = ext.provider.parse::<ExternalIdProvider>() {
                    ext_map.entry(ext.media_item_id).or_default().push(ExternalIdView {
                        provider,
                        external_id: ext.external_id,
                    });
                }
            }
            for link in media_item_genres::Entity::find()
                .filter(media_item_genres::Column::MediaItemId.is_in(chunk_vec))
                .all(conn)
                .await?
            {
                all_genre_ids.insert(link.genre_id);
                genre_ids_by_item
                    .entry(link.media_item_id)
                    .or_default()
                    .push(link.genre_id);
            }
        }

        let mut genre_names: HashMap<i64, GenreView> = HashMap::with_capacity(all_genre_ids.len());
        let g_vec: Vec<i64> = all_genre_ids.into_iter().collect();
        for chunk in g_vec.chunks(BATCH_CHUNK_SIZE) {
            for g in genres::Entity::find()
                .filter(genres::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                genre_names.insert(
                    g.id,
                    GenreView {
                        id: GenreId::new(g.id),
                        name: g.name,
                    },
                );
            }
        }

        let mut collection_names: HashMap<i64, String> = HashMap::with_capacity(collection_ids.len());
        let c_vec: Vec<i64> = collection_ids.into_iter().collect();
        for chunk in c_vec.chunks(BATCH_CHUNK_SIZE) {
            for c in collections::Entity::find()
                .filter(collections::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                collection_names.insert(c.id, c.title);
            }
        }

        let artwork_revs = crate::artwork::load_media_artwork_revs_conn(conn, &media_ids)
            .await
            .unwrap_or_default();

        // Batch load seasons, episodes, and VTEs only when requested (series/episodes).
        let mut seasons_by_media: HashMap<i64, Vec<SeasonWithEpisodesView>> = HashMap::new();
        let mut ep_coords: HashMap<i64, (i32, i32)> = HashMap::new();
        let mut vtes_by_target: HashMap<i64, Vec<TargetEpisodeView>> = HashMap::new();

        if include_episodes {
            let mut all_seasons: Vec<seasons::Model> = Vec::new();
            let mut all_episodes: Vec<episodes::Model> = Vec::new();
            for chunk in media_ids.chunks(BATCH_CHUNK_SIZE) {
                let cv = chunk.to_vec();
                all_seasons.extend(
                    seasons::Entity::find()
                        .filter(seasons::Column::MediaItemId.is_in(cv.clone()))
                        .order_by_asc(seasons::Column::SeasonNumber)
                        .all(conn)
                        .await?,
                );
                all_episodes.extend(
                    episodes::Entity::find()
                        .filter(episodes::Column::MediaItemId.is_in(cv))
                        .order_by_asc(episodes::Column::SeasonNumber)
                        .order_by_asc(episodes::Column::EpisodeNumber)
                        .all(conn)
                        .await?,
                );
            }
            let season_ids: Vec<i64> = all_seasons.iter().map(|s| s.id).collect();
            let season_revs = crate::artwork::load_season_poster_revs_conn(conn, &season_ids)
                .await
                .unwrap_or_default();
            let mut eps_by_season: HashMap<i64, Vec<EpisodeView>> = HashMap::new();
            for ep in all_episodes {
                ep_coords.insert(ep.id, (ep.season_number, ep.episode_number));
                eps_by_season
                    .entry(ep.season_id)
                    .or_default()
                    .push(EpisodeView {
                        id: EpisodeId::new(ep.id),
                        season_id: SeasonId::new(ep.season_id),
                        season_number: ep.season_number,
                        episode_number: ep.episode_number,
                        tvdb_id: ep.tvdb_id,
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
            for s in all_seasons {
                let eps = eps_by_season.remove(&s.id).unwrap_or_default();
                let poster_rev = season_revs.get(&s.id).map(|r| r.poster_rev.clone());
                seasons_by_media
                    .entry(s.media_item_id)
                    .or_default()
                    .push(SeasonWithEpisodesView {
                        id: SeasonId::new(s.id),
                        season_number: s.season_number,
                        name: s.name,
                        overview: s.overview,
                        poster_url: s.poster_url,
                        poster_rev,
                        air_date: s.air_date,
                        episodes: eps,
                    });
            }

            for chunk in ordered_ids.chunks(BATCH_CHUNK_SIZE) {
                for v in version_target_episodes::Entity::find()
                    .filter(version_target_episodes::Column::VersionTargetId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?
                {
                    if let Some(&(sn, en)) = ep_coords.get(&v.episode_id) {
                        vtes_by_target
                            .entry(v.version_target_id)
                            .or_default()
                            .push(TargetEpisodeView {
                                episode_id: EpisodeId::new(v.episode_id),
                                season_number: sn,
                                episode_number: en,
                                monitored: v.monitored,
                                has_file: v.has_file,
                                cutoff_met: v.cutoff_met,
                            });
                    }
                }
            }
            for vtes in vtes_by_target.values_mut() {
                vtes.sort_by_key(|v| (v.season_number, v.episode_number));
            }
        }

        let mut out = Vec::with_capacity(target_rows.len());
        for t in target_rows {
            let Some(item_row) = items_map.get(&t.media_item_id) else {
                continue;
            };
            let media_type = item_row.media_type.parse::<MediaType>().unwrap_or(MediaType::Movie);
            let rev_opt = artwork_revs.get(&item_row.id);
            let artwork_updated_at = rev_opt.and_then(|r| {
                [
                    r.poster_updated_at,
                    r.backdrop_updated_at,
                    r.banner_updated_at,
                    r.clearlogo_updated_at,
                ]
                .into_iter()
                .flatten()
                .max()
            });
            let mut g_views: Vec<GenreView> = genre_ids_by_item
                .get(&item_row.id)
                .into_iter()
                .flatten()
                .filter_map(|gid| genre_names.get(gid).cloned())
                .collect();
            g_views.sort_by(|a, b| a.name.cmp(&b.name));

            let movie_details_view = movie_map.get(&item_row.id).map(|md| MovieDetailsView {
                in_cinemas_date: md.in_cinemas_date.clone(),
                digital_release_date: md.digital_release_date.clone(),
                physical_release_date: md.physical_release_date.clone(),
                studio: md.studio.clone(),
                popularity: md.popularity,
                youtube_trailer_id: md.youtube_trailer_id.clone(),
            });
            let series_details_view = series_map.get(&item_row.id).map(|sd| SeriesDetailsView {
                series_type: sd.series_type.parse::<SeriesType>().unwrap_or(SeriesType::Standard),
                broadcast_type: sd.broadcast_type.clone(),
                network_name: sd.network_name.clone(),
                air_time: sd.air_time.clone(),
                episode_ordering: sd
                    .episode_ordering
                    .parse::<EpisodeOrdering>()
                    .unwrap_or(EpisodeOrdering::TmdbAired),
                tmdb_episode_group_id: sd.tmdb_episode_group_id.clone(),
            });

            let media_detail = MediaItemDetail {
                id: MediaItemId::new(item_row.id),
                media_type,
                title: item_row.title.clone(),
                original_title: item_row.original_title.clone(),
                sort_title: item_row.sort_title.clone(),
                year: item_row.year,
                overview: item_row.overview.clone(),
                status: item_row.status.clone(),
                poster_url: item_row.poster_url.clone(),
                backdrop_url: item_row.backdrop_url.clone(),
                banner_url: rev_opt.and_then(|r| r.banner_url.clone()),
                clearlogo_url: rev_opt.and_then(|r| r.clearlogo_url.clone()),
                poster_rev: rev_opt.and_then(|r| r.poster_rev.clone()),
                backdrop_rev: rev_opt.and_then(|r| r.backdrop_rev.clone()),
                banner_rev: rev_opt.and_then(|r| r.banner_rev.clone()),
                clearlogo_rev: rev_opt.and_then(|r| r.clearlogo_rev.clone()),
                artwork_updated_at,
                runtime_mins: item_row.runtime_mins,
                content_rating: item_row.content_rating.clone(),
                tmdb_rating: item_row.tmdb_rating,
                tmdb_votes: item_row.tmdb_votes,
                imdb_rating: item_row.imdb_rating,
                imdb_votes: item_row.imdb_votes,
                original_language: item_row.original_language.clone(),
                collection_id: item_row.collection_id.map(CollectionId::new),
                collection_name: item_row
                    .collection_id
                    .and_then(|cid| collection_names.get(&cid).cloned()),
                last_metadata_sync_at: item_row
                    .last_metadata_sync_at
                    .map(|ts| ts.with_timezone(&Utc)),
                movie_details: movie_details_view,
                series_details: series_details_view,
                external_ids: ext_map.get(&item_row.id).cloned().unwrap_or_default(),
                aliases: Vec::new(),
                genres: g_views,
                ratings: Vec::new(),
                credits: Vec::new(),
                seasons: seasons_by_media.remove(&item_row.id).unwrap_or_default(),
                created_at: item_row.created_at.with_timezone(&Utc),
                updated_at: item_row.updated_at.with_timezone(&Utc),
            };

            let tag_ids = tags_map.remove(&t.id).unwrap_or_default();
            let tid = t.id;
            let summary = model_to_target_summary(t, tag_ids);
            let target_detail = VersionTargetDetail {
                summary,
                files: files_by_target.remove(&tid).unwrap_or_default(),
                episodes: vtes_by_target.remove(&tid).unwrap_or_default(),
                routing_suggestion: None,
            };
            out.push((target_detail, media_detail));
        }

        Ok(out)
    }
}

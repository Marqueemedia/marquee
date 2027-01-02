//! Unified watchlist auto-request engine shared by Plex, MDBList, and Trakt watchlist syncs.
//!
//! Owns checking request-system enablement, resolving active (non-disabled) principals via Core
//! `IamService::load_active_principal_conn`, batching `media_external_ids` / `media_requests`
//! existence lookups in 500-item chunks, honoring cancellation and per-media-type quotas, and
//! invoking `RequestService::create_request`.
//! Does *not* fetch external watchlists (`watchlist::{plex_sync,mdblist_sync,trakt_sync}`) or
//! query Core auth tables directly.

use std::collections::HashSet;
use std::str::FromStr;

use marquee_db::entities::{media_external_ids, media_requests};
use marquee_domain::{ExternalIdProvider, MediaType, RequestSource, TvQuotaMode, UserId};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::iam::IamService;
use crate::requests::CreateRequestInput;

use super::WatchlistService;

const LOOKUP_CHUNK_SIZE: usize = 500;

/// Provider-agnostic watchlist entry eligible for automatic media request creation.
pub(super) struct AutoRequestCandidate {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
}

impl WatchlistService {
    /// Creates media requests on behalf of `user_id` for eligible watchlist entries that are not
    /// already in the catalog and have not previously been requested by the user.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn process_auto_requests(
        &self,
        user_id: UserId,
        candidates: &[AutoRequestCandidate],
        auto_request_movies: bool,
        auto_request_tv: bool,
        source: RequestSource,
        note: Option<&str>,
        cancel: &CancellationToken,
    ) -> usize {
        if candidates.is_empty() || (!auto_request_movies && !auto_request_tv) {
            return 0;
        }
        let Ok(req_settings) = self.requests.get_settings().await else {
            return 0;
        };
        if !req_settings.enabled {
            return 0;
        }

        let conn = self.db.read().conn();
        let Ok(Some(principal)) = IamService::load_active_principal_conn(conn, user_id).await
        else {
            return 0;
        };
        if !principal.has_permission("requests.create")
            && !principal.has_permission("requests.manage")
        {
            return 0;
        }

        let movie_profile_id = if auto_request_movies {
            self.default_granted_profile_id(&principal, MediaType::Movie)
                .await
        } else {
            None
        };
        let tv_profile_id = if auto_request_tv {
            self.default_granted_profile_id(&principal, MediaType::Series)
                .await
        } else {
            None
        };
        let anime_profile_id = if auto_request_tv {
            self.default_granted_profile_id(&principal, MediaType::Anime)
                .await
        } else {
            None
        };
        if movie_profile_id.is_none() && tv_profile_id.is_none() && anime_profile_id.is_none() {
            return 0;
        }

        let uid_str = user_id.to_string();
        let tmdb_strings: Vec<String> = candidates.iter().map(|r| r.tmdb_id.to_string()).collect();
        let tmdb_ints: Vec<i32> = candidates.iter().map(|r| r.tmdb_id).collect();

        let mut catalog_keys: HashSet<(String, String)> = HashSet::new();
        for chunk in tmdb_strings.chunks(LOOKUP_CHUNK_SIZE) {
            let rows: Vec<(String, String)> = match media_external_ids::Entity::find()
                .select_only()
                .column(media_external_ids::Column::Provider)
                .column(media_external_ids::Column::ExternalId)
                .filter(media_external_ids::Column::Provider.is_in([
                    ExternalIdProvider::TmdbMovie.as_str(),
                    ExternalIdProvider::TmdbTv.as_str(),
                ]))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await
            {
                Ok(rows) => rows,
                Err(err) => {
                    tracing::warn!(
                        user_id = %uid_str,
                        source = source.as_str(),
                        error = %err,
                        "Aborting watchlist auto-requests because catalog lookup failed"
                    );
                    return 0;
                }
            };
            catalog_keys.extend(rows);
        }

        let mut prior_user_reqs: HashSet<(MediaType, i32)> = HashSet::new();
        for chunk in tmdb_ints.chunks(LOOKUP_CHUNK_SIZE) {
            let rows: Vec<(String, i32)> = match media_requests::Entity::find()
                .select_only()
                .column(media_requests::Column::MediaType)
                .column(media_requests::Column::TmdbId)
                .filter(media_requests::Column::UserId.eq(&uid_str))
                .filter(media_requests::Column::TmdbId.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await
            {
                Ok(rows) => rows,
                Err(err) => {
                    tracing::warn!(
                        user_id = %uid_str,
                        source = source.as_str(),
                        error = %err,
                        "Aborting watchlist auto-requests because prior request lookup failed"
                    );
                    return 0;
                }
            };
            for (mt_raw, tid) in rows {
                if let Ok(mt) = MediaType::from_str(&mt_raw) {
                    prior_user_reqs.insert((mt, tid));
                }
            }
        }

        let mut movie_quota_exhausted = false;
        let mut tv_quota_exhausted = false;
        let mut created_count = 0usize;

        for item in candidates {
            if cancel.is_cancelled() {
                break;
            }
            let (profile_id, quota_exhausted) = match item.media_type {
                MediaType::Movie => (movie_profile_id, &mut movie_quota_exhausted),
                MediaType::Series => (tv_profile_id, &mut tv_quota_exhausted),
                MediaType::Anime => (anime_profile_id, &mut tv_quota_exhausted),
            };
            let Some(quality_profile_id) = profile_id else {
                continue;
            };
            if *quota_exhausted {
                continue;
            }
            let provider = ExternalIdProvider::tmdb_for(item.media_type);
            if catalog_keys.contains(&(provider.as_str().to_string(), item.tmdb_id.to_string())) {
                continue;
            }
            if prior_user_reqs.contains(&(item.media_type, item.tmdb_id)) {
                continue;
            }

            let is_tv = matches!(item.media_type, MediaType::Series | MediaType::Anime);
            let input = CreateRequestInput {
                media_type: item.media_type,
                tmdb_id: item.tmdb_id,
                tvdb_id: item.tvdb_id,
                imdb_id: item.imdb_id.clone(),
                title: Some(item.title.clone()),
                year: item.year,
                poster_url: item.poster_url.clone(),
                quality_profile_id,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: is_tv,
                monitor_future_seasons: is_tv,
                note: note.map(ToString::to_string),
                source,
                also_request_prequel_tmdb_ids: Vec::new(),
                on_behalf_of_user_id: None,
            };

            match self.requests.create_request(&principal, input).await {
                Ok(_) => {
                    created_count += 1;
                    prior_user_reqs.insert((item.media_type, item.tmdb_id));
                }
                Err(CoreError::TooManyRequests(_)) => {
                    if !is_tv || req_settings.tv_quota_mode == TvQuotaMode::Series {
                        *quota_exhausted = true;
                    }
                }
                Err(CoreError::Conflict(_)) => {}
                Err(err) => {
                    tracing::debug!(
                        user_id = %uid_str,
                        source = source.as_str(),
                        tmdb_id = item.tmdb_id,
                        media_type = item.media_type.as_str(),
                        error = %err,
                        "Skipped watchlist auto-request"
                    );
                }
            }
        }

        created_count
    }
}

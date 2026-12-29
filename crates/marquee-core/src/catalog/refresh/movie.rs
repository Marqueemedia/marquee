//! Movie metadata refresh and collection-part linking inside `CatalogService`.
//!
//! Owns applying refreshed TMDB movie metadata, release dates, genres, aliases, credits, and
//! `collection_parts` links in a single write transaction. Does *not* own series/episode refresh
//! (`refresh::series`) or rematch orchestration (`refresh::mod`).
//! Invariant: external TMDB fetches occur prior to calling into this module's TX apply helpers.

use std::collections::BTreeSet;

use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::entities::{
    collection_parts, media_aliases, media_items, movie_details, version_targets,
};
use marquee_domain::{ExternalIdProvider, MediaItemId, VersionTargetId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::metadata::{TmdbClient, TmdbMovieDetails};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};

use crate::catalog::CatalogService;
use crate::catalog::types::{AnimeMappingQuery, MediaItemDetail};
use crate::catalog::validation::{
    MAX_CONTENT_RATING_CHARS, MAX_DATE_CHARS, MAX_IMAGE_URL_CHARS, MAX_LANGUAGE_CHARS,
    clean_opt_len, clean_opt_text, clean_status, compute_sort_title, normalize_aliases,
    normalize_external_ids, normalize_genres, sanitize_title_for_sync, sync_aliases, sync_credits,
    sync_genres, upsert_external_ids,
};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::quality::QualityService;

use super::{
    RefreshedMediaFields, apply_refreshed_media_item_fields, collect_primary_external_id_owners,
    collect_tmdb_aliases, filter_colliding_secondary_external_ids_tx,
    maybe_merge_rematch_owner_in_tx, reclaim_orphaned_external_id_owners_in_tx,
    rescore_item_targets_in_tx,
};

impl CatalogService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn refresh_movie_from_tmdb(
        &self,
        id: MediaItemId,
        existing: &MediaItemDetail,
        tmdb: &TmdbClient,
        tmdb_id: i32,
        is_rematch: bool,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        now_utc: DateTime<Utc>,
        now: DateTime<FixedOffset>,
    ) -> Result<MediaItemId, CoreError> {
        let details = tmdb
            .movie_details(tmdb_id)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
        self.apply_tmdb_movie_details(
            id,
            existing,
            tmdb,
            details,
            is_rematch,
            merge_if_exists,
            quality,
            now_utc,
            now,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn apply_tmdb_movie_details(
        &self,
        id: MediaItemId,
        existing: &MediaItemDetail,
        tmdb: &TmdbClient,
        details: TmdbMovieDetails,
        is_rematch: bool,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        now_utc: DateTime<Utc>,
        now: DateTime<FixedOffset>,
    ) -> Result<MediaItemId, CoreError> {
        let mut raw_ext_ids = vec![(ExternalIdProvider::TmdbMovie, details.tmdb_id.to_string())];
        if let Some(ref imdb) = details.imdb_id {
            raw_ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
        }
        let title = sanitize_title_for_sync(&details.title, &existing.title);
        let original_title = clean_opt_len(details.original_title.clone(), 512);
        let sort_title = compute_sort_title(&title);
        let status = clean_status(Some(&details.status));
        let overview = clean_opt_text(details.overview.clone());
        let poster_url = clean_opt_len(details.poster_url.clone(), MAX_IMAGE_URL_CHARS);
        let backdrop_url = clean_opt_len(details.backdrop_url.clone(), MAX_IMAGE_URL_CHARS);
        let clearlogo_url = clean_opt_len(details.clearlogo_url.clone(), MAX_IMAGE_URL_CHARS);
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
        let studio = clean_opt_len(details.studio.clone(), 255);
        let popularity = details.popularity.filter(|&p| p.is_finite() && p >= 0.0);
        let youtube_trailer_id = clean_opt_len(details.youtube_trailer_id.clone(), 64);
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

        let raw_aliases = collect_tmdb_aliases(
            &title,
            details.original_title.as_deref(),
            &original_language,
            &details.alternative_titles,
        );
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

        let _target_guards = if is_rematch
            && merge_if_exists
            && let Some(ref tl) = self.target_locks
        {
            let merge_keys = [(ExternalIdProvider::TmdbMovie, new_tmdb_id.to_string())];
            let owners =
                collect_primary_external_id_owners(self.db.read().conn(), id.as_i64(), &merge_keys)
                    .await?;
            if owners.is_empty() {
                None
            } else {
                let mut media_ids: Vec<i64> = owners.into_iter().collect();
                media_ids.push(id.as_i64());
                let tids: Vec<VersionTargetId> = version_targets::Entity::find()
                    .select_only()
                    .column(version_targets::Column::Id)
                    .filter(version_targets::Column::MediaItemId.is_in(media_ids))
                    .into_tuple::<i64>()
                    .all(self.db.read().conn())
                    .await?
                    .into_iter()
                    .map(VersionTargetId::new)
                    .collect();
                Some(tl.lock_targets(tids).await)
            }
        } else {
            None
        };

        let (surviving_id, hook_events, reclaimed_ids) = self
            .db
            .write_tx_retry(|tx| {
                let title = title.clone();
                let original_title = original_title.clone();
                let sort_title = sort_title.clone();
                let status = status.clone();
                let overview = overview.clone();
                let poster_url = poster_url.clone();
                let backdrop_url = backdrop_url.clone();
                let clearlogo_url = clearlogo_url.clone();
                let content_rating = content_rating.clone();
                let original_language = original_language.clone();
                let in_cinemas_date = in_cinemas_date.clone();
                let digital_release_date = digital_release_date.clone();
                let physical_release_date = physical_release_date.clone();
                let studio = studio.clone();
                let youtube_trailer_id = youtube_trailer_id.clone();
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genres = genres.clone();
                let credits = details.credits.clone();
                let preloaded_ruleset = preloaded_ruleset.clone();
                let target_hooks = self.target_hooks.clone();
                let year = details.year;
                let tmdb_rating = details.vote_average;
                let tmdb_votes = details.vote_count;
                Box::pin(async move {
                    // Single upfront advisory lock batch covering `id`, any candidate rematch
                    // merge owner, and any candidate orphan-reclaim owner (+ artwork slots).
                    let mut prelocked_media_ids = BTreeSet::new();
                    prelocked_media_ids.insert(id.as_i64());
                    if is_rematch {
                        let reclaim_owners =
                            collect_primary_external_id_owners(tx, id.as_i64(), &ext_ids).await?;
                        prelocked_media_ids.extend(reclaim_owners);
                    }
                    if is_rematch && merge_if_exists {
                        let merge_keys = [(ExternalIdProvider::TmdbMovie, new_tmdb_id.to_string())];
                        let merge_owners =
                            collect_primary_external_id_owners(tx, id.as_i64(), &merge_keys)
                                .await?;
                        prelocked_media_ids.extend(merge_owners);
                    }
                    let mut advisory_keys = Vec::with_capacity(prelocked_media_ids.len() * 2);
                    for &mid in &prelocked_media_ids {
                        advisory_keys.push(format!("catalog:media:{mid}"));
                        advisory_keys.push(crate::artwork::media_artwork_lock_key(mid));
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    marquee_db::acquire_tx_advisory_locks(tx, &advisory_refs).await?;

                    if let Some((dest_id, hook_events)) = maybe_merge_rematch_owner_in_tx(
                        tx,
                        id,
                        ExternalIdProvider::TmdbMovie,
                        new_tmdb_id,
                        is_rematch && merge_if_exists,
                        &prelocked_media_ids,
                        preloaded_ruleset.clone(),
                        now_utc,
                        &target_hooks,
                    )
                    .await?
                    {
                        return Ok::<(MediaItemId, Vec<DomainEvent>, Vec<i64>), CoreError>((
                            dest_id,
                            hook_events,
                            Vec::new(),
                        ));
                    }

                    let mut tx_events = Vec::new();
                    let reclaimed_ids = if is_rematch {
                        let (ids, evs) = reclaim_orphaned_external_id_owners_in_tx(
                            tx,
                            id.as_i64(),
                            &ext_ids,
                            &prelocked_media_ids,
                            &target_hooks,
                        )
                        .await?;
                        tx_events.extend(evs);
                        ids
                    } else {
                        Vec::new()
                    };
                    let effective_ext_ids =
                        filter_colliding_secondary_external_ids_tx(tx, id.as_i64(), ext_ids)
                            .await?;

                    let artwork_lock = crate::artwork::MediaArtworkLock::from_acquired_keys(
                        tx,
                        id.as_i64(),
                        &advisory_keys,
                    );
                    let current_collection_id = apply_refreshed_media_item_fields(
                        tx,
                        &artwork_lock,
                        RefreshedMediaFields {
                            title,
                            original_title,
                            sort_title,
                            year,
                            overview,
                            status,
                            poster_url,
                            backdrop_url,
                            banner_url: None,
                            clearlogo_url,
                            runtime_mins,
                            content_rating,
                            tmdb_rating,
                            tmdb_votes,
                            original_language,
                        },
                        is_rematch,
                        true,
                        now,
                    )
                    .await?;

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

                    // Only stamp `collection_checked_at` inside write_tx when TMDB reports no
                    // collection; otherwise stamp after `sync_collection_from_tmdb` succeeds.
                    let checked_at = details.collection_tmdb_id.is_none().then_some(now);
                    let has_trailer = youtube_trailer_id.is_some();
                    let md = movie_details::ActiveModel {
                        media_item_id: Set(id.as_i64()),
                        in_cinemas_date: Set(in_cinemas_date),
                        digital_release_date: Set(digital_release_date),
                        physical_release_date: Set(physical_release_date),
                        collection_checked_at: Set(checked_at),
                        studio: Set(studio),
                        popularity: Set(popularity),
                        youtube_trailer_id: Set(youtube_trailer_id),
                    };
                    let mut update_cols = vec![
                        movie_details::Column::InCinemasDate,
                        movie_details::Column::DigitalReleaseDate,
                        movie_details::Column::PhysicalReleaseDate,
                        movie_details::Column::Studio,
                        movie_details::Column::Popularity,
                    ];
                    if checked_at.is_some() {
                        update_cols.push(movie_details::Column::CollectionCheckedAt);
                    }
                    // Preserve a previously fetched trailer ID when relay mode omits `videos`.
                    if has_trailer || is_rematch {
                        update_cols.push(movie_details::Column::YoutubeTrailerId);
                    }
                    movie_details::Entity::insert(md)
                        .on_conflict(
                            OnConflict::column(movie_details::Column::MediaItemId)
                                .update_columns(update_cols)
                                .to_owned(),
                        )
                        .exec(tx)
                        .await?;

                    upsert_external_ids(tx, id.as_i64(), &effective_ext_ids, is_rematch).await?;
                    sync_aliases(tx, id.as_i64(), &aliases).await?;
                    sync_genres(tx, id.as_i64(), &genres).await?;
                    if !credits.is_empty() || is_rematch {
                        sync_credits(tx, id.as_i64(), &credits).await?;
                    }

                    // Link any already-known local collection_parts for the resolved TMDB ID in one UPDATE.
                    if new_tmdb_id > 0 {
                        collection_parts::Entity::update_many()
                            .col_expr(
                                collection_parts::Column::MediaItemId,
                                Expr::value(Some(id.as_i64())),
                            )
                            .filter(collection_parts::Column::TmdbMovieId.eq(new_tmdb_id))
                            .exec(tx)
                            .await?;
                        if current_collection_id.is_none()
                            && let Some(cid) = collection_parts::Entity::find()
                                .select_only()
                                .column(collection_parts::Column::CollectionId)
                                .filter(collection_parts::Column::TmdbMovieId.eq(new_tmdb_id))
                                .order_by_asc(collection_parts::Column::CollectionId)
                                .into_tuple::<i64>()
                                .one(tx)
                                .await?
                        {
                            media_items::Entity::update_many()
                                .col_expr(
                                    media_items::Column::CollectionId,
                                    Expr::value(Some(cid)),
                                )
                                .filter(media_items::Column::Id.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                        }
                    }

                    if rescore_files {
                        rescore_item_targets_in_tx(tx, id, preloaded_ruleset, true).await?;
                    }

                    if is_rematch {
                        let new_tmdb_opt = (new_tmdb_id > 0).then_some(new_tmdb_id);
                        for hook in &target_hooks {
                            tx_events.extend(
                                hook.on_media_rematched_tx(tx, id, new_tmdb_opt, None)
                                    .await?,
                            );
                        }
                    }

                    Ok::<(MediaItemId, Vec<DomainEvent>, Vec<i64>), CoreError>((
                        id,
                        tx_events,
                        reclaimed_ids,
                    ))
                })
            })
            .await?;

        for ev in hook_events {
            self.events.publish(ev);
        }
        if surviving_id != id
            && let Some(ref art) = self.artwork
        {
            art.remove_media_dir(id.as_i64()).await;
        }
        for oid in reclaimed_ids {
            if let Some(ref art) = self.artwork {
                art.remove_media_dir(oid).await;
            }
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: MediaItemId::new(oid),
                reason: "reclaimed".to_string(),
            });
        }
        self.notify_artwork_pending();

        if surviving_id == id
            && let Some(col_tmdb_id) = details.collection_tmdb_id
        {
            match self.sync_collection_from_tmdb(tmdb, col_tmdb_id).await {
                Ok(_) => {
                    let _ = self.mark_movies_collection_checked(&[id]).await;
                }
                Err(err) => {
                    tracing::warn!(
                        media_item_id = %id,
                        collection_tmdb_id = col_tmdb_id,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "failed syncing movie collection during metadata refresh"
                    );
                }
            }
        }

        Ok(surviving_id)
    }
}

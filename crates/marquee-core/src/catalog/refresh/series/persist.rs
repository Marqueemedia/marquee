//! Transactional persistence for refreshed series/anime metadata, details, and episodes.
//!
//! Owns `CatalogService::persist_refreshed_series`, handling rematch merges, orphan reclaim,
//! `series_details` upsert, episode sync, anime correlation, and target rescoring.
//! Does *not* fetch remote TMDB/TVDB/TVMaze/AniList payloads (`series::{tmdb,tvdb}`).
//! Invariant: publishes merge hook events strictly after `write_tx` commits.


use std::collections::HashSet;

use marquee_db::entities::{episodes, media_aliases, media_external_ids, seasons, series_details};
use marquee_domain::{ExternalIdProvider, MediaItemId, MediaType, SeriesType};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set};

use crate::catalog::CatalogService;
use crate::catalog::episodes::{
    apply_anime_episode_correlation_in_tx, sync_deferred_season_artwork,
    sync_seasons_and_episodes_unlocked_tx,
};
use crate::catalog::validation::{
    sync_aliases, sync_credits,
    sync_genres, upsert_external_ids,
};
use crate::error::CoreError;
use crate::events::DomainEvent;

use crate::catalog::refresh::{
    apply_refreshed_media_item_fields, maybe_merge_rematch_owner_in_tx,
    reclaim_orphaned_external_id_owners_in_tx, rescore_item_targets_in_tx,
};


use super::SeriesRefreshPersistInput;

impl CatalogService {
    pub(super) async fn persist_refreshed_series(
        &self,
        input: SeriesRefreshPersistInput,
    ) -> Result<MediaItemId, CoreError> {
        let target_hooks = self.target_hooks.clone();
        let original_id = input.id;
        let persist_now = input.now;
        let (surviving_id, hook_events, deferred_season_artwork) = self
            .db
            .write_tx_retry(move |tx| {
                let target_hooks = target_hooks.clone();
                let id = input.id;
                let existing_mt = input.existing_media_type;
                let rematch_merge_keys = input.rematch_merge_keys.clone();
                let fields = input.fields.clone();
                let ext_ids = input.ext_ids.clone();
                let aliases = input.aliases.clone();
                let genres = input.genres.clone();
                let credits = input.credits.clone();
                let seasons_input = input.seasons_input.clone();
                let xem_mappings = input.xem_mappings.clone();
                let cour_contexts = input.cour_contexts.clone();
                let cleaned_network = input.cleaned_network.clone();
                let air_time = input.air_time.clone();
                let tvmaze_broadcast_type = input.tvmaze_broadcast_type.clone();
                let auto_daily = input.auto_daily;
                let always_upsert_series_details = input.always_upsert_series_details;
                let rematch_ordering = input.rematch_ordering;
                let correlation_ordering = input.correlation_ordering;
                let is_rematch = input.is_rematch;
                let merge_if_exists = input.merge_if_exists;
                let full_sync_succeeded = input.full_sync_succeeded;
                let rescore_files = input.rescore_files;
                let preloaded_ruleset = input.preloaded_ruleset.clone();
                let now_utc = input.now_utc;
                let now = input.now;
                Box::pin(async move {
                    for (provider, ext_id) in rematch_merge_keys {
                        if let Some((dest_id, hook_events)) = maybe_merge_rematch_owner_in_tx(
                            tx,
                            id,
                            provider,
                            ext_id,
                            is_rematch,
                            merge_if_exists,
                            preloaded_ruleset.clone(),
                            now_utc,
                            &target_hooks,
                        )
                        .await?
                        {
                            return Ok::<
                                (MediaItemId, Vec<DomainEvent>, Vec<(i64, Option<String>)>),
                                CoreError,
                            >((dest_id, hook_events, Vec::new()));
                        }
                    }

                    // Single upfront advisory lock batch for media item, its artwork slots, and
                    // all pre-existing committed season artwork slots (after rematch merge check).
                    let existing_season_ids: Vec<i64> = seasons::Entity::find()
                        .select_only()
                        .column(seasons::Column::Id)
                        .filter(seasons::Column::MediaItemId.eq(id.as_i64()))
                        .into_tuple::<i64>()
                        .all(tx)
                        .await?;
                    let mut advisory_keys = Vec::with_capacity(2 + existing_season_ids.len());
                    advisory_keys.push(format!("catalog:media:{}", id.as_i64()));
                    advisory_keys.push(crate::artwork::media_artwork_lock_key(id.as_i64()));
                    for &sid in &existing_season_ids {
                        advisory_keys.push(crate::artwork::season_artwork_lock_key(sid));
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    marquee_db::acquire_tx_advisory_locks(tx, &advisory_refs).await?;
                    let prelocked_season_ids: HashSet<i64> =
                        existing_season_ids.into_iter().collect();

                    // Only reclaim 0-target ghost owners during explicit rematches so normal
                    // refreshes never delete freshly-upserted or requested 0-target items.
                    if is_rematch {
                        reclaim_orphaned_external_id_owners_in_tx(
                            tx,
                            id.as_i64(),
                            &ext_ids,
                            &target_hooks,
                        )
                        .await?;
                    }

                    // On non-rematch refreshes, skip secondary enrichment IDs already owned by
                    // another active media item instead of failing the whole metadata refresh.
                    let mut effective_ext_ids = ext_ids;
                    if !is_rematch {
                        let mut filtered = Vec::with_capacity(effective_ext_ids.len());
                        for (prov, val) in effective_ext_ids {
                            let is_secondary = matches!(
                                prov,
                                ExternalIdProvider::Imdb
                                    | ExternalIdProvider::Tvmaze
                                    | ExternalIdProvider::Anilist
                                    | ExternalIdProvider::Anidb
                                    | ExternalIdProvider::Mal
                            );
                            if is_secondary
                                && let Some(other) = media_external_ids::Entity::find()
                                    .filter(media_external_ids::Column::Provider.eq(prov.as_str()))
                                    .filter(media_external_ids::Column::ExternalId.eq(&val))
                                    .one(tx)
                                    .await?
                                && other.media_item_id != id.as_i64()
                            {
                                tracing::debug!(
                                    media_item_id = %id,
                                    provider = prov.as_str(),
                                    other_media_item_id = other.media_item_id,
                                    "skipping secondary external ID already owned by another active item"
                                );
                                continue;
                            }
                            filtered.push((prov, val));
                        }
                        effective_ext_ids = filtered;
                    }

                    apply_refreshed_media_item_fields(tx, id, fields, is_rematch, false, now)
                        .await?;

                    if always_upsert_series_details
                        || is_rematch
                        || cleaned_network.is_some()
                        || air_time.is_some()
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
                            let next_air_time = if is_rematch {
                                air_time
                            } else {
                                air_time.or(existing_sd.air_time.clone())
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
                            sd_am.air_time = Set(next_air_time);
                            sd_am.broadcast_type = Set(next_broadcast);
                            if is_rematch {
                                sd_am.series_type = Set(detected_series_type.as_str().to_string());
                                sd_am.episode_ordering =
                                    Set(rematch_ordering.as_str().to_string());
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
                                air_time: Set(air_time),
                                episode_ordering: Set(rematch_ordering.as_str().to_string()),
                                tmdb_episode_group_id: Set(None),
                            }
                            .insert(tx)
                            .await?;
                        }
                    }

                    upsert_external_ids(tx, id.as_i64(), &effective_ext_ids, is_rematch).await?;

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

                    let mut deferred_season_artwork = Vec::new();
                    if !seasons_input.is_empty() || is_rematch {
                        let (_, deferred) = sync_seasons_and_episodes_unlocked_tx(
                            tx,
                            id,
                            seasons_input,
                            preloaded_ruleset.clone(),
                            now_utc,
                            full_sync_succeeded && !is_rematch,
                            rescore_files,
                            &prelocked_season_ids,
                        )
                        .await?;
                        deferred_season_artwork = deferred;
                    } else if rescore_files {
                        rescore_item_targets_in_tx(tx, id, preloaded_ruleset.clone(), true).await?;
                    }

                    if !xem_mappings.is_empty() || !cour_contexts.is_empty() {
                        let (_, air_ts_changed) = apply_anime_episode_correlation_in_tx(
                            tx,
                            id,
                            &xem_mappings,
                            &cour_contexts,
                            Some(correlation_ordering),
                        )
                        .await?;
                        if air_ts_changed > 0 {
                            rescore_item_targets_in_tx(tx, id, preloaded_ruleset, false).await?;
                        }
                    }

                    Ok::<(MediaItemId, Vec<DomainEvent>, Vec<(i64, Option<String>)>), CoreError>((
                        id,
                        Vec::new(),
                        deferred_season_artwork,
                    ))
                })
            })
            .await?;
        sync_deferred_season_artwork(&self.db, deferred_season_artwork, persist_now).await?;
        for ev in hook_events {
            self.events.publish(ev);
        }
        if surviving_id != original_id
            && let Some(ref art) = self.artwork
        {
            art.remove_media_dir(original_id.as_i64()).await;
        }
        self.notify_artwork_pending();
        Ok(surviving_id)
    }
}



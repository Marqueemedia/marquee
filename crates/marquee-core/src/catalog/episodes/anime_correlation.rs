//! Anime episode numbering correlation persistence (XEM/AniList scene & cour metadata).
//!
//! Owns `CatalogService::apply_anime_episode_correlation*` and `apply_anime_episode_correlation_in_tx`.
//! Does *not* own remote XEM/AniList HTTP fetching (`catalog::refresh::enrich`).
//! Invariant: updates scene/absolute/air-time fields transactionally and rescores affected targets.

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use marquee_db::entities::{
    episodes, media_items, series_details,
};
use marquee_domain::{
    EpisodeOrdering, MediaItemId,
};
use marquee_integrations::metadata::{
    AnimeCourAiring, AnimeCourContext, ShowEpisodeContext, XemEpisodeMapping,
    correlate_anime_episodes_detailed,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait,
    QueryFilter, QueryOrder, Set,
};

use crate::catalog::CatalogService;
use crate::error::CoreError;
use crate::events::DomainEvent;


impl CatalogService {
    pub async fn apply_anime_episode_correlation(
        &self,
        media_item_id: MediaItemId,
        xem_mappings: &[XemEpisodeMapping],
        cours: &[AnimeCourAiring],
    ) -> Result<usize, CoreError> {
        let single_seasonless = cours.len() == 1
            && cours[0].season_tmdb.is_none()
            && cours[0].season_tvdb.is_none();
        let cour_contexts: Vec<AnimeCourContext> = cours
            .iter()
            .map(|c| AnimeCourContext {
                anilist_id: c.anilist_id,
                season_tmdb: c.season_tmdb,
                season_tvdb: c.season_tvdb,
                episode_count: None,
                next_airing: c.next_airing.clone(),
                verified_season_one: single_seasonless,
            })
            .collect();
        self.apply_anime_episode_correlation_detailed(
            media_item_id,
            xem_mappings,
            &cour_contexts,
            None,
        )
        .await
    }

    pub async fn apply_anime_episode_correlation_detailed(
        &self,
        media_item_id: MediaItemId,
        xem_mappings: &[XemEpisodeMapping],
        cours: &[AnimeCourContext],
        ordering_override: Option<EpisodeOrdering>,
    ) -> Result<usize, CoreError> {
        let updated_count = self
            .db
            .write_tx(|tx| {
                let xem_mappings = xem_mappings.to_vec();
                let cours = cours.to_vec();
                Box::pin(async move {
                    let (updates, _) = apply_anime_episode_correlation_in_tx(
                        tx,
                        media_item_id,
                        &xem_mappings,
                        &cours,
                        ordering_override,
                    )
                    .await?;
                    Ok::<_, CoreError>(updates)
                })
            })
            .await?;

        if updated_count > 0 {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id,
                reason: "catalog.anime_correlated".to_string(),
            });
        }
        Ok(updated_count)
    }

}

pub(in crate::catalog) async fn apply_anime_episode_correlation_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: MediaItemId,
    xem_mappings: &[XemEpisodeMapping],
    cours: &[AnimeCourContext],
    ordering_override: Option<EpisodeOrdering>,
) -> Result<(usize, usize), CoreError> {
    let Some(_item) = media_items::Entity::find_by_id(media_item_id.as_i64())
        .one(tx)
        .await?
    else {
        return Err(CoreError::NotFound(format!(
            "Media item {} not found",
            media_item_id.as_i64()
        )));
    };
    let ep_rows = episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(tx)
        .await?;
    if ep_rows.is_empty() {
        return Ok((0, 0));
    }

    let ordering = match ordering_override {
        Some(ord) => ord,
        None => series_details::Entity::find_by_id(media_item_id.as_i64())
            .one(tx)
            .await?
            .and_then(|sd| sd.episode_ordering.parse::<EpisodeOrdering>().ok())
            .unwrap_or(EpisodeOrdering::TmdbAired),
    };

    let regular_seasons: BTreeSet<i32> = ep_rows
        .iter()
        .map(|e| e.season_number)
        .filter(|&s| s > 0)
        .collect();
    let adjusted_cours: Vec<AnimeCourContext> = cours
        .iter()
        .map(|c| {
            let mut cloned = c.clone();
            if cloned.verified_season_one && regular_seasons.len() > 1 {
                cloned.verified_season_one = false;
            }
            cloned
        })
        .collect();

    let contexts: Vec<ShowEpisodeContext> = ep_rows
        .iter()
        .map(|e| ShowEpisodeContext {
            season_number: e.season_number,
            episode_number: e.episode_number,
            existing_absolute: e.absolute_number,
            air_date: e.air_date.clone(),
            existing_air_timestamp: e.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
        })
        .collect();

    let correlated =
        correlate_anime_episodes_detailed(&contexts, xem_mappings, &adjusted_cours, ordering);
    let mut by_pair: HashMap<(i32, i32), &episodes::Model> =
        HashMap::with_capacity(ep_rows.len());
    for row in &ep_rows {
        by_pair.insert((row.season_number, row.episode_number), row);
    }

    // Clear stale scene_* fields whenever a fresh non-empty XEM mapping set is applied.
    let replace_scene = !xem_mappings.is_empty();
    let mut updates = 0usize;
    let mut air_ts_changed = 0usize;
    for upd in correlated {
        let Some(&orig) = by_pair.get(&(upd.season_number, upd.episode_number)) else {
            continue;
        };
        let next_abs = upd.absolute_number.or(orig.absolute_number);
        let next_scene_s = if replace_scene {
            upd.scene_season
        } else {
            upd.scene_season.or(orig.scene_season_number)
        };
        let next_scene_e = if replace_scene {
            upd.scene_episode
        } else {
            upd.scene_episode.or(orig.scene_episode_number)
        };
        let next_scene_abs = if replace_scene {
            upd.scene_absolute
        } else {
            upd.scene_absolute.or(orig.scene_absolute_number)
        };
        let next_air = upd
            .air_timestamp
            .map(|ts| ts.fixed_offset())
            .or(orig.air_timestamp);

        if (
            orig.absolute_number,
            orig.scene_season_number,
            orig.scene_episode_number,
            orig.scene_absolute_number,
            orig.air_timestamp,
        ) != (
            next_abs,
            next_scene_s,
            next_scene_e,
            next_scene_abs,
            next_air,
        ) {
            if orig.air_timestamp != next_air {
                air_ts_changed += 1;
            }
            let mut active: episodes::ActiveModel = orig.clone().into();
            active.absolute_number = Set(next_abs);
            active.scene_season_number = Set(next_scene_s);
            active.scene_episode_number = Set(next_scene_e);
            active.scene_absolute_number = Set(next_scene_abs);
            active.air_timestamp = Set(next_air);
            active.update(tx).await?;
            updates += 1;
        }
    }

    Ok((updates, air_ts_changed))
}

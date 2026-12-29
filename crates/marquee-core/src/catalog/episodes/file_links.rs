//! Media file to episode linkage (`assign_file_episodes`) inside `CatalogService`.
//!
//! Owns transactional updates to `media_file_episodes` and target rollup recomputation when
//! files are linked or relinked to episodes. Does *not* own episode syncing (`episodes::sync`).
//! Invariant: validates target/episode ownership inside `write_tx` and publishes `MediaUpdated` post-commit.

use std::collections::BTreeSet;

use marquee_db::PgLockExt;
use marquee_db::entities::{
    episodes, media_file_episodes, media_files, media_items, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups,
};
use marquee_domain::{
    EpisodeId, MediaFileId, MediaItemId, MediaType,
    QualityProfileId, VersionTargetId,
};
use sea_orm::{
    ColumnTrait, EntityTrait,
    QueryFilter, Set,
};

use crate::catalog::CatalogService;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::quality::load_compiled_ruleset_from_db;


impl CatalogService {
    pub async fn assign_file_episodes(
        &self,
        file_id: MediaFileId,
        episode_ids: Vec<EpisodeId>,
    ) -> Result<(), CoreError> {
        if episode_ids.len() > 50 {
            return Err(CoreError::validation(
                "Cannot assign more than 50 episodes to a single file",
                Some("episode_ids"),
            ));
        }

        let unique_ep_ids: Vec<i64> = episode_ids
            .into_iter()
            .map(EpisodeId::as_i64)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let media_item_id = self
            .db
            .write_tx_retry(|tx| {
                let unique_ep_ids = unique_ep_ids.clone();
                Box::pin(async move {
                    let file = media_files::Entity::find_by_id(file_id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Media file {file_id} not found"))
                        })?;
                    let target = version_targets::Entity::find_by_id(file.version_target_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Version target {} not found",
                                file.version_target_id
                            ))
                        })?;
                    let item = media_items::Entity::find_by_id(target.media_item_id)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Media item {} not found",
                                target.media_item_id
                            ))
                        })?;
                    if item.media_type == MediaType::Movie.as_str() {
                        return Err(CoreError::validation(
                            "Cannot assign episodes to a movie file",
                            Some("file_id"),
                        ));
                    }

                    if !unique_ep_ids.is_empty() {
                        let eps = episodes::Entity::find()
                            .filter(episodes::Column::Id.is_in(unique_ep_ids.clone()))
                            .filter(episodes::Column::MediaItemId.eq(target.media_item_id))
                            .all(tx)
                            .await?;
                        if eps.len() != unique_ep_ids.len() {
                            return Err(CoreError::validation(
                                "One or more episodes do not belong to this media item",
                                Some("episode_ids"),
                            ));
                        }
                    }

                    media_file_episodes::Entity::delete_many()
                        .filter(media_file_episodes::Column::MediaFileId.eq(file.id))
                        .exec(tx)
                        .await?;

                    if !unique_ep_ids.is_empty() {
                        let links: Vec<media_file_episodes::ActiveModel> = unique_ep_ids
                            .into_iter()
                            .map(|ep_id| media_file_episodes::ActiveModel {
                                media_file_id: Set(file.id),
                                episode_id: Set(ep_id),
                            })
                            .collect();
                        media_file_episodes::Entity::insert_many(links)
                            .exec(tx)
                            .await?;
                    }

                    let (profile, ruleset) = if let Some(pid) = target.quality_profile_id {
                        let profile =
                            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                .await?;
                        let ruleset = if profile.is_some() {
                            Some(load_compiled_ruleset_from_db(tx).await?)
                        } else {
                            None
                        };
                        (profile, ruleset)
                    } else {
                        (None, None)
                    };
                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(target.id),
                        profile.as_ref(),
                        ruleset.as_ref(),
                    )
                    .await?;

                    Ok::<i64, CoreError>(target.media_item_id)
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(media_item_id),
            reason: "file_episodes_assigned".to_string(),
        });

        Ok(())
    }

}

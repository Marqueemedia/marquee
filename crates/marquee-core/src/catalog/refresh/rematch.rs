//! Catalog media item rematching, conflict detection, and post-rematch rescan scheduling.
//!
//! Owns `rematch_media_item*`, `check_pre_fetch_rematch_conflict`, and rescan enqueueing on rematch.
//! Does *not* own conditional ETag refresh (`refresh::conditional`) or movie/series TX apply helpers.
//! Invariant: verifies external-ID conflicts before fetching remote metadata and keeps all remote
//! TMDB/TVDB calls strictly outside DB write transactions.

use chrono::Utc;
use marquee_db::entities::{media_external_ids, media_items, version_targets};
use marquee_domain::{
    ExternalIdProvider, MediaItemId, MediaType, QueueClass, UserId, VersionTargetId,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::metadata::TmdbClient;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QuerySelect};

use crate::catalog::CatalogService;
use crate::catalog::merge::merge_media_items_if_still_owner_in_tx;
use crate::catalog::types::MediaItemDetail;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::jobs::EnqueueJobRequest;
use crate::quality::QualityService;
use crate::scanner::JOB_LIBRARY_RESCAN;
use crate::settings::SettingsService;

impl CatalogService {
    pub async fn rematch_media_item(
        &self,
        id: MediaItemId,
        tmdb_id: i32,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: &SettingsService,
        created_by_user_id: Option<UserId>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.rematch_media_item_by_external_id(
            id,
            Some(tmdb_id),
            None,
            merge_if_exists,
            quality,
            settings,
            created_by_user_id,
        )
        .await
    }

    /// Re-matches a media item by `tmdb_id` and/or `tvdb_id`, scheduling a post-rematch rescan.
    ///
    /// Movies require `tmdb_id`. Series and Anime prefer TVDB v4 when available and `tvdb_id` is
    /// provided or resolvable, falling back cleanly to TMDB.
    #[allow(clippy::too_many_arguments)]
    pub async fn rematch_media_item_by_external_id(
        &self,
        id: MediaItemId,
        tmdb_id: Option<i32>,
        tvdb_id: Option<i32>,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: &SettingsService,
        created_by_user_id: Option<UserId>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.rematch_media_item_by_external_id_inner(
            id,
            tmdb_id,
            tvdb_id,
            merge_if_exists,
            quality,
            settings,
            created_by_user_id,
            true,
        )
        .await
    }

    /// Re-matches a media item by `tmdb_id` and/or `tvdb_id` without enqueueing a follow-up
    /// `JOB_LIBRARY_RESCAN` (used by `ScannerService`, which immediately scans the target inline).
    #[allow(clippy::too_many_arguments)]
    pub async fn rematch_media_item_by_external_id_without_rescan(
        &self,
        id: MediaItemId,
        tmdb_id: Option<i32>,
        tvdb_id: Option<i32>,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: &SettingsService,
    ) -> Result<MediaItemDetail, CoreError> {
        self.rematch_media_item_by_external_id_inner(
            id,
            tmdb_id,
            tvdb_id,
            merge_if_exists,
            quality,
            settings,
            None,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn rematch_media_item_by_external_id_inner(
        &self,
        id: MediaItemId,
        tmdb_id: Option<i32>,
        tvdb_id: Option<i32>,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: &SettingsService,
        created_by_user_id: Option<UserId>,
        schedule_rescan: bool,
    ) -> Result<MediaItemDetail, CoreError> {
        let existing = self.get_item(id).await?;
        let clean_tmdb = tmdb_id.filter(|&v| v > 0);
        let clean_tvdb = tvdb_id.filter(|&v| v > 0);
        if clean_tmdb.is_none() && clean_tvdb.is_none() {
            return Err(CoreError::validation(
                "Either tmdb_id or tvdb_id must be a positive integer",
                Some("tmdb_id"),
            ));
        }

        if existing.media_type == MediaType::Movie {
            let Some(tid) = clean_tmdb else {
                return Err(CoreError::validation(
                    "Movies must be re-matched with a positive tmdb_id",
                    Some("tmdb_id"),
                ));
            };
            let tmdb = settings.tmdb_client().await?;
            return self
                .rematch_media_item_and_schedule_rescan(
                    id,
                    &tmdb,
                    tid,
                    merge_if_exists,
                    quality,
                    Some(settings),
                    created_by_user_id,
                )
                .await;
        }

        let tvdb_opt = settings.tvdb_client().await.ok();
        let tmdb_opt = settings.tmdb_client().await.ok();

        if let Some(ref tvdb) = tvdb_opt {
            let mut target_tvdb = clean_tvdb;
            if target_tvdb.is_none()
                && let Some(tid) = clean_tmdb
            {
                if let Some(ref tmdb) = tmdb_opt
                    && let Ok(details) = tmdb.tv_details(tid).await
                {
                    target_tvdb = details.tvdb_id;
                }
                if target_tvdb.is_none()
                    && let Ok(hits) = tvdb.find_all_series_by_remote_id(&tid.to_string()).await
                {
                    for hit in hits.into_iter().take(5) {
                        if let Ok(Some(ext)) = tvdb.series_extended(hit.tvdb_id).await
                            && ext.tmdb_id == Some(tid)
                        {
                            target_tvdb = Some(hit.tvdb_id);
                            break;
                        }
                    }
                }
            }

            if let Some(target_tvdb_id) = target_tvdb {
                let existing_tvdb_id = existing
                    .external_ids
                    .iter()
                    .find(|e| e.provider == ExternalIdProvider::Tvdb)
                    .and_then(|e| e.external_id.parse::<i32>().ok())
                    .filter(|&n| n > 0);
                let existing_tmdb_id = existing
                    .external_ids
                    .iter()
                    .find(|e| e.provider == ExternalIdProvider::TmdbTv)
                    .and_then(|e| e.external_id.parse::<i32>().ok())
                    .filter(|&n| n > 0);
                // Linking a missing `tmdb_id` onto an already-matched TVDB series must NOT trigger
                // a destructive rematch wipe of episodes, custom monitoring, or file links.
                let primary_changed = (existing_tvdb_id.is_some()
                    && existing_tvdb_id != Some(target_tvdb_id))
                    || (existing_tvdb_id.is_none()
                        && existing_tmdb_id.is_some()
                        && clean_tmdb.is_some()
                        && existing_tmdb_id != clean_tmdb);
                let unmatched_initial_tvdb =
                    existing_tvdb_id.is_none() && existing_tmdb_id.is_none();
                let tmdb_changed = clean_tmdb.is_some() && existing_tmdb_id != clean_tmdb;
                let is_rematch = primary_changed || unmatched_initial_tvdb;

                let conflict_check = if is_rematch {
                    self.check_pre_fetch_rematch_conflict(
                        id,
                        ExternalIdProvider::Tvdb,
                        target_tvdb_id,
                        merge_if_exists,
                        quality,
                    )
                    .await?
                } else if tmdb_changed && let Some(tid) = clean_tmdb {
                    self.check_pre_fetch_rematch_conflict(
                        id,
                        ExternalIdProvider::TmdbTv,
                        tid,
                        merge_if_exists,
                        quality,
                    )
                    .await?
                } else {
                    None
                };

                if let Some(merged) = conflict_check {
                    // Merge clears `media_file_episodes` for moved targets, so enqueue a rescan unless
                    // caller (e.g. inline library scanner) is scanning this target immediately.
                    if schedule_rescan
                        && let Some(ref jobs) = self.jobs
                        && let Err(err) = jobs
                            .enqueue(EnqueueJobRequest {
                                kind: JOB_LIBRARY_RESCAN.to_string(),
                                queue_class: QueueClass::DiskIo,
                                dedup_key: Some(format!("rescan:media:{}", merged.id)),
                                priority: 5,
                                payload: serde_json::json!({ "media_item_id": merged.id }),
                                max_attempts: 1,
                                created_by_user_id,
                            })
                            .await
                    {
                        tracing::warn!(
                            media_item_id = %merged.id,
                            error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                            "failed enqueuing post-merge library rescan job"
                        );
                    }
                    return Ok(merged);
                }

                let now_utc = Utc::now();
                let now = now_utc.fixed_offset();
                match self
                    .refresh_series_from_tvdb(
                        id,
                        &existing,
                        clean_tmdb,
                        None,
                        tvdb,
                        target_tvdb_id,
                        tmdb_opt.as_ref(),
                        is_rematch,
                        merge_if_exists,
                        quality,
                        Some(settings),
                        now_utc,
                        now,
                    )
                    .await
                {
                    Ok(surviving_id) => {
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
                                reason: "rematched".to_string(),
                            });
                        }

                        if schedule_rescan
                            && let Some(ref jobs) = self.jobs
                            && let Err(err) = jobs
                                .enqueue(EnqueueJobRequest {
                                    kind: JOB_LIBRARY_RESCAN.to_string(),
                                    queue_class: QueueClass::DiskIo,
                                    dedup_key: Some(format!("rescan:media:{surviving_id}")),
                                    priority: 5,
                                    payload: serde_json::json!({ "media_item_id": surviving_id }),
                                    max_attempts: 1,
                                    created_by_user_id,
                                })
                                .await
                        {
                            tracing::warn!(
                                media_item_id = %surviving_id,
                                error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                                "failed enqueuing post-rematch library rescan job"
                            );
                        }

                        return self.get_item(surviving_id).await;
                    }
                    Err(err @ (CoreError::External(_) | CoreError::NotFound(_)))
                        if tmdb_opt.is_some() =>
                    {
                        tracing::warn!(
                            media_item_id = %id,
                            tvdb_id = target_tvdb_id,
                            error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                            "TVDB rematch failed; falling back to TMDB"
                        );
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        // Fall back to TMDB rematch (resolving TMDB ID from TVDB ID if needed).
        let tmdb = settings.tmdb_client().await?;
        let target_tmdb = match clean_tmdb {
            Some(tid) => tid,
            None => {
                let tvdb_val = clean_tvdb.expect("checked above");
                tmdb.find_tv_by_tvdb_id(tvdb_val)
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?
                    .map(|h| h.tmdb_id)
                    .filter(|&v| v > 0)
                    .ok_or_else(|| {
                        CoreError::NotFound(format!(
                            "Could not resolve TMDB ID for TVDB series #{tvdb_val}"
                        ))
                    })?
            }
        };
        if schedule_rescan {
            self.rematch_media_item_and_schedule_rescan(
                id,
                &tmdb,
                target_tmdb,
                merge_if_exists,
                quality,
                Some(settings),
                created_by_user_id,
            )
            .await
        } else {
            self.rematch_media_item_with_settings(
                id,
                &tmdb,
                target_tmdb,
                merge_if_exists,
                quality,
                Some(settings),
            )
            .await
        }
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

    /// Re-match a media item to `tmdb_id` and, for non-movie items, enqueue a deduplicated
    /// post-rematch library rescan job so episode file linkages catch up with the new episode tree.
    #[allow(clippy::too_many_arguments)]
    pub async fn rematch_media_item_and_schedule_rescan(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        tmdb_id: i32,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
        settings: Option<&SettingsService>,
        created_by_user_id: Option<UserId>,
    ) -> Result<MediaItemDetail, CoreError> {
        let updated = self
            .rematch_media_item_with_settings(
                id,
                tmdb,
                tmdb_id,
                merge_if_exists,
                quality,
                settings,
            )
            .await?;
        let surviving_id = updated.id;
        if updated.media_type != MediaType::Movie
            && let Some(ref jobs) = self.jobs
            && let Err(err) = jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_LIBRARY_RESCAN.to_string(),
                    queue_class: QueueClass::DiskIo,
                    dedup_key: Some(format!("rescan:media:{surviving_id}")),
                    priority: 5,
                    payload: serde_json::json!({ "media_item_id": surviving_id }),
                    max_attempts: 1,
                    created_by_user_id,
                })
                .await
        {
            tracing::warn!(
                media_item_id = %surviving_id,
                error = %redact_secrets_in_text(&err.to_string()),
                "failed enqueuing post-rematch library rescan job"
            );
        }
        Ok(updated)
    }


    pub(super) async fn check_pre_fetch_rematch_conflict(
        &self,
        id: MediaItemId,
        provider: ExternalIdProvider,
        tmdb_id: i32,
        merge_if_exists: bool,
        quality: Option<&QualityService>,
    ) -> Result<Option<MediaItemDetail>, CoreError> {
        let Some(owner) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
            .one(self.db.read().conn())
            .await?
        else {
            return Ok(None);
        };
        if owner.media_item_id == id.as_i64() {
            return Ok(None);
        }
        let owner_target_count = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(owner.media_item_id))
            .count(self.db.read().conn())
            .await?;
        if owner_target_count == 0 {
            return Ok(None);
        }

        let dest_id = MediaItemId::new(owner.media_item_id);
        let provider_label = match provider {
            ExternalIdProvider::Tvdb => "TVDB ID",
            _ => "TMDB ID",
        };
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
                "Another media item in your library ({owner_desc}) already uses this {provider_label}"
            )));
        }

        let preloaded_ruleset = match quality {
            Some(qs) => Some(qs.compiled_ruleset().await?),
            None => None,
        };
        let _target_guards = if let Some(ref tl) = self.target_locks {
            let tids: Vec<VersionTargetId> = version_targets::Entity::find()
                .select_only()
                .column(version_targets::Column::Id)
                .filter(version_targets::Column::MediaItemId.is_in([id.as_i64(), dest_id.as_i64()]))
                .into_tuple::<i64>()
                .all(self.db.read().conn())
                .await?
                .into_iter()
                .map(VersionTargetId::new)
                .collect();
            Some(tl.lock_targets(tids).await)
        } else {
            None
        };
        let now_utc = Utc::now();
        let target_hooks = self.target_hooks.clone();
        let ext_str = tmdb_id.to_string();
        let merged_events = self
            .db
            .write_tx_retry(|tx| {
                let preloaded_ruleset = preloaded_ruleset.clone();
                let target_hooks = target_hooks.clone();
                let ext_str = ext_str.clone();
                Box::pin(async move {
                    let res = merge_media_items_if_still_owner_in_tx(
                        tx,
                        id,
                        dest_id,
                        (provider, ext_str),
                        preloaded_ruleset,
                        now_utc,
                        &target_hooks,
                    )
                    .await?;
                    Ok::<_, CoreError>(res.map(|(_, evs)| evs))
                })
            })
            .await?;
        let Some(hook_events) = merged_events else {
            return Ok(None);
        };
        if let Some(ref art) = self.artwork {
            art.remove_media_dir(id.as_i64()).await;
        }
        for ev in hook_events {
            self.events.publish(ev);
        }
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: id,
            reason: "merged".to_string(),
        });
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: dest_id,
            reason: "merged".to_string(),
        });
        Ok(Some(self.get_item(dest_id).await?))
    }

}

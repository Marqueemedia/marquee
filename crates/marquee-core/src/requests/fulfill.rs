//! Request fulfillment orchestration bridging approved requests to catalog targets and search jobs.
//!
//! Owns `fulfill_approved_request`: upserting catalog media items, evaluating routing rules,
//! creating/updating `version_targets`, and enqueueing `JOB_TARGET_SEARCH`. Does *not* own
//! request approval/policy checks (`requests::service`) or post-import status reconciliation
//! (`requests::reconcile`).
//! Invariant: external TMDB fetches happen outside DB write transactions; target locks guard mutations.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{
    libraries, media_request_seasons, media_requests, quality_profiles, root_folders,
    version_targets,
};
use marquee_domain::{
    LibraryId, MediaItemId, MediaRequestId, MediaType, MinimumAvailability, MonitorPreset,
    QualityProfileId, QueueClass, RequestStatus, RootFolderId, RoutingMode, RoutingRuleId,
    RoutingStage, SourceKind, UserId, VersionTargetId,
};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::json;

use super::RequestService;
use super::reconcile::reconcile_requests_for_target_tx;
use super::service::update_request_seasons_status_tx;
use super::types::MediaRequestView;
use crate::acquisition::JOB_TARGET_SEARCH;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::jobs::{EnqueueJobRequest, target_search_dedup_key};
use crate::routing::EvaluateRoutingInput;
use crate::targets::CreateVersionTargetInput;

fn sanitize_folder_segment(title: &str, year: Option<i32>) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let collapsed = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches('.')
        .trim()
        .to_string();
    let mut base = if collapsed.is_empty() {
        "Requested Media".to_string()
    } else {
        collapsed
    };
    let year_suffix = match year {
        Some(y) if y > 1800 && y < 2200 => Some(format!(" ({y})")),
        _ => None,
    };
    let max_base_bytes = 200usize.saturating_sub(year_suffix.as_deref().map_or(0, str::len));
    if base.len() > max_base_bytes {
        let mut end = max_base_bytes;
        while end > 0 && !base.is_char_boundary(end) {
            end -= 1;
        }
        base.truncate(end);
        base = base.trim_end().to_string();
        if base.is_empty() {
            base = "Requested Media".to_string();
        }
    }
    match year_suffix {
        Some(suffix) => format!("{base}{suffix}"),
        None => base,
    }
}

fn pick_non_colliding_label(preferred: &str, existing_labels: &BTreeSet<String>) -> String {
    let base = preferred.trim();
    let base = if base.is_empty() { "Default" } else { base };
    if !existing_labels.contains(base) {
        return base.to_string();
    }
    for idx in 2..=99 {
        let candidate = format!("{base} ({idx})");
        if !existing_labels.contains(&candidate) {
            return candidate;
        }
    }
    format!("{base}-{}", Utc::now().timestamp())
}

struct DestinationResolution {
    library_id: LibraryId,
    library_name: String,
    root_folder_id: RootFolderId,
    default_minimum_availability: MinimumAvailability,
    default_use_season_folders: bool,
    explicit_rule_label: Option<String>,
    library_fallback_label: Option<String>,
    routing_mode: RoutingMode,
    routed_by_rule_id: Option<RoutingRuleId>,
}

impl RequestService {
    /// Fulfills an approved (or retryable failed) request by upserting catalog metadata,
    /// routing/creating or reusing the matching `version_target`, enabling requested seasons,
    /// reconciling immediate availability, and enqueuing an automatic search when configured.
    ///
    /// External HTTP calls (TMDB) are strictly performed outside DB write transactions.
    /// Any fulfillment failure marks the request `status = 'failed'` with `failure_reason`
    /// so admins can inspect and retry it later.
    pub async fn fulfill_approved_request(
        &self,
        request_id: MediaRequestId,
    ) -> Result<MediaRequestView, CoreError> {
        let (req_row, season_rows) = {
            let conn = self.db.read().conn();
            let Some(req) = media_requests::Entity::find_by_id(request_id.as_i64())
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound(format!(
                    "Request {} not found",
                    request_id.as_i64()
                )));
            };
            let seasons = media_request_seasons::Entity::find()
                .filter(media_request_seasons::Column::RequestId.eq(req.id))
                .order_by_asc(media_request_seasons::Column::SeasonNumber)
                .all(conn)
                .await?;
            (req, seasons)
        };

        let status = RequestStatus::from_str(&req_row.status)?;
        if !matches!(
            status,
            RequestStatus::Approved | RequestStatus::Processing | RequestStatus::Failed
        ) {
            return Err(CoreError::Conflict(format!(
                "Request {} is in status '{}' and cannot be fulfilled",
                request_id.as_i64(),
                status.as_str()
            )));
        }

        let media_type = MediaType::from_str(&req_row.media_type)?;
        let quality_profile_id = QualityProfileId::new(req_row.quality_profile_id);
        let requested_seasons: Vec<i32> = season_rows.iter().map(|s| s.season_number).collect();

        match self
            .run_fulfillment_pipeline(&req_row, media_type, quality_profile_id, &requested_seasons)
            .await
        {
            Ok((media_item_id, target_id, final_status, sibling_events)) => {
                let settings = self.get_settings().await?;
                if settings.auto_search_on_approve
                    && matches!(
                        final_status,
                        RequestStatus::Processing | RequestStatus::PartiallyAvailable
                    )
                    && let Err(err) = self
                        .jobs
                        .enqueue(EnqueueJobRequest {
                            kind: JOB_TARGET_SEARCH.to_string(),
                            queue_class: QueueClass::ExternalApi,
                            dedup_key: Some(target_search_dedup_key(target_id.as_i64())),
                            priority: 5,
                            payload: json!({
                                "version_target_id": target_id.as_i64(),
                                "media_item_id": media_item_id.as_i64(),
                                "request_id": request_id.as_i64(),
                            }),
                            max_attempts: 1,
                            created_by_user_id: req_row.user_id.parse::<UserId>().ok(),
                        })
                        .await
                {
                    tracing::warn!(
                        request_id = request_id.as_i64(),
                        target_id = target_id.as_i64(),
                        error = %redact_secrets_in_text(&err.to_string()),
                        "Failed to enqueue auto-search job after request fulfillment"
                    );
                }

                for (ev_req_id, ev_uid, ev_status) in sibling_events {
                    self.events.publish(DomainEvent::RequestUpdated {
                        request_id: ev_req_id,
                        user_id: ev_uid,
                        status: ev_status,
                    });
                }
                if let Ok(uid) = req_row.user_id.parse::<UserId>() {
                    self.events.publish(DomainEvent::RequestUpdated {
                        request_id,
                        user_id: uid,
                        status: final_status,
                    });
                }
                self.load_request_view_by_id(request_id).await
            }
            Err(err) => {
                let reason = redact_secrets_in_text(&err.to_string());
                let now = Utc::now().fixed_offset();
                let transitioned_to_failed = self
                    .db
                    .write_tx_retry(|tx| {
                        let reason = reason.clone();
                        Box::pin(async move {
                            let lock_key = format!("marquee:req:id:{}", request_id.as_i64());
                            marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;
                            if let Some(row) =
                                media_requests::Entity::find_by_id(request_id.as_i64())
                                    .lock_exclusive_pg(tx)
                                    .one(tx)
                                    .await?
                            {
                                let current = RequestStatus::from_str(&row.status)?;
                                // Never clobber a concurrent worker that already progressed to Processing/Available.
                                if !matches!(
                                    current,
                                    RequestStatus::Approved | RequestStatus::Failed
                                ) {
                                    return Ok::<_, CoreError>(false);
                                }
                                let mut active: media_requests::ActiveModel = row.into();
                                active.status = Set(RequestStatus::Failed.as_str().to_string());
                                active.failure_reason = Set(Some(reason));
                                active.updated_at = Set(now);
                                active.update(tx).await?;

                                update_request_seasons_status_tx(
                                    tx,
                                    request_id.as_i64(),
                                    RequestStatus::Failed,
                                    now,
                                )
                                .await?;
                                return Ok::<_, CoreError>(true);
                            }
                            Ok::<_, CoreError>(false)
                        })
                    })
                    .await?;
                if transitioned_to_failed
                    && let Ok(uid) = req_row.user_id.parse::<UserId>()
                {
                    self.events.publish(DomainEvent::RequestUpdated {
                        request_id,
                        user_id: uid,
                        status: RequestStatus::Failed,
                    });
                }
                self.load_request_view_by_id(request_id).await
            }
        }
    }

    async fn run_fulfillment_pipeline(
        &self,
        req: &media_requests::Model,
        media_type: MediaType,
        quality_profile_id: QualityProfileId,
        requested_seasons: &[i32],
    ) -> Result<
        (
            MediaItemId,
            VersionTargetId,
            RequestStatus,
            Vec<(MediaRequestId, UserId, RequestStatus)>,
        ),
        CoreError,
    > {
        // 0. Re-verify the request is still fulfillable before catalog/target side effects.
        let req_id = req.id;
        {
            let conn = self.db.read().conn();
            let Some(cur_row) = media_requests::Entity::find_by_id(req_id).one(conn).await? else {
                return Err(CoreError::NotFound(format!("Request {req_id} not found")));
            };
            let current = RequestStatus::from_str(&cur_row.status)?;
            if !matches!(
                current,
                RequestStatus::Approved | RequestStatus::Processing | RequestStatus::Failed
            ) {
                return Err(CoreError::Conflict(format!(
                    "Request {req_id} is in status '{}' and cannot be fulfilled",
                    current.as_str()
                )));
            }
        }

        // 1. Resolve or create the catalog media item (TMDB fetches strictly outside write_tx).
        //    If the item already exists (e.g. an `anime` show requested via Discover/Plex as `series`),
        //    use the catalog row's actual `media_type` so routing matches the item's library type.
        let (media_item_id, effective_media_type) = self
            .ensure_catalog_item_for_request(req, media_type, requested_seasons)
            .await?;

        // 2. Look for an existing version target on this media item with the same quality profile
        //    (and matching target_library_id when explicitly pinned).
        let existing_target = self
            .find_matching_target(media_item_id, quality_profile_id, req.target_library_id)
            .await?;

        let target_id = if let Some(vt) = existing_target {
            let tid = VersionTargetId::new(vt.id);
            self.enable_requested_monitoring(
                tid,
                &vt,
                effective_media_type,
                req.monitor_future_seasons,
                requested_seasons,
            )
            .await?;
            tid
        } else {
            // 3. Resolve destination library + root folder via RoutingService or fallback.
            let dest = self
                .resolve_destination_for_request(
                    media_item_id,
                    effective_media_type,
                    quality_profile_id,
                    req.target_library_id.map(LibraryId::new),
                )
                .await?;

            // Compute non-colliding label & clean folder_path.
            let (profile_name, profile_default_label, existing_labels) = {
                let conn = self.db.read().conn();
                let prof = quality_profiles::Entity::find_by_id(quality_profile_id.as_i64())
                    .one(conn)
                    .await?;
                let pname = prof.as_ref().map(|p| p.name.clone());
                let pdef = prof
                    .and_then(|p| p.default_label)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let labels: BTreeSet<String> = version_targets::Entity::find()
                    .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
                    .filter(version_targets::Column::LibraryId.eq(dest.library_id.as_i64()))
                    .all(conn)
                    .await?
                    .into_iter()
                    .map(|t| t.label)
                    .collect();
                (pname, pdef, labels)
            };

            let preferred_label = dest
                .explicit_rule_label
                .as_deref()
                .or(profile_default_label.as_deref())
                .or(dest.library_fallback_label.as_deref())
                .or(profile_name.as_deref())
                .unwrap_or(&dest.library_name);
            let label = pick_non_colliding_label(preferred_label, &existing_labels);
            let folder_path = sanitize_folder_segment(&req.title, req.year);

            let monitor_preset = match effective_media_type {
                MediaType::Movie => MonitorPreset::All,
                MediaType::Series | MediaType::Anime => {
                    if requested_seasons.is_empty() {
                        MonitorPreset::All
                    } else if req.monitor_future_seasons {
                        MonitorPreset::Future
                    } else {
                        MonitorPreset::None
                    }
                }
            };

            match self
                .targets
                .create_target_with_routing(
                    CreateVersionTargetInput {
                        media_item_id,
                        library_id: dest.library_id,
                        root_folder_id: dest.root_folder_id,
                        label,
                        folder_path,
                        quality_profile_id: Some(quality_profile_id),
                        monitored: true,
                        monitor_preset,
                        monitor_new_items: marquee_domain::MonitorNewItems::All,
                        edition: None,
                        preferred_language: None,
                        minimum_availability: dest.default_minimum_availability,
                        use_season_folders: dest.default_use_season_folders,
                        source_kind: SourceKind::Manual,
                        tag_ids: Vec::new(),
                        inherit_library_defaults: true,
                        inherit_library_default_tags: None,
                    },
                    dest.routing_mode,
                    dest.routed_by_rule_id,
                )
                .await
            {
                Ok(created) => {
                    let tid = created.summary.id;
                    if matches!(effective_media_type, MediaType::Series | MediaType::Anime)
                        && !requested_seasons.is_empty()
                    {
                        self.targets
                            .set_seasons_monitoring(tid, requested_seasons, true)
                            .await?;
                    }
                    tid
                }
                Err(CoreError::Conflict(_)) => {
                    // Concurrent fulfillment created the target first — adopt the winning target!
                    let winner = self
                        .find_matching_target(
                            media_item_id,
                            quality_profile_id,
                            req.target_library_id,
                        )
                        .await?
                        .ok_or_else(|| {
                            CoreError::Conflict(
                                "Concurrent version target creation conflicted; please retry"
                                    .to_string(),
                            )
                        })?;
                    let tid = VersionTargetId::new(winner.id);
                    self.enable_requested_monitoring(
                        tid,
                        &winner,
                        effective_media_type,
                        req.monitor_future_seasons,
                        requested_seasons,
                    )
                    .await?;
                    tid
                }
                Err(err) => return Err(err),
            }
        };

        // 4. Link request to media_item_id + version_target_id, transition to `processing`,
        //    and immediately reconcile in case files already satisfy the request.
        let now = Utc::now().fixed_offset();
        let (final_status, sibling_events) = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let lock_key = format!("marquee:req:id:{req_id}");
                    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    // Canonical PG lock order: advisory lock -> version_targets (FOR SHARE) ->
                    // media_requests (ORDER BY id ASC FOR UPDATE) BEFORE updating req_id & reconciling.
                    let _ = version_targets::Entity::find_by_id(target_id.as_i64())
                        .lock_shared_pg(tx)
                        .one(tx)
                        .await?;
                    let locked_requests = media_requests::Entity::find()
                        .filter(
                            sea_orm::Condition::any()
                                .add(media_requests::Column::Id.eq(req_id))
                                .add(
                                    media_requests::Column::VersionTargetId.eq(target_id.as_i64()),
                                ),
                        )
                        .order_by_asc(media_requests::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;
                    let Some(row) = locked_requests.into_iter().find(|r| r.id == req_id) else {
                        return Err(CoreError::NotFound(format!("Request {req_id} not found")));
                    };
                    let current = RequestStatus::from_str(&row.status)?;
                    if !matches!(
                        current,
                        RequestStatus::Approved | RequestStatus::Processing | RequestStatus::Failed
                    ) {
                        return Err(CoreError::Conflict(format!(
                            "Request {req_id} transitioned to '{}' during fulfillment",
                            current.as_str()
                        )));
                    }

                    let mut active: media_requests::ActiveModel = row.into();
                    active.media_item_id = Set(Some(media_item_id.as_i64()));
                    active.version_target_id = Set(Some(target_id.as_i64()));
                    active.status = Set(RequestStatus::Processing.as_str().to_string());
                    active.failure_reason = Set(None);
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    update_request_seasons_status_tx(tx, req_id, RequestStatus::Processing, now)
                        .await?;

                    let changed = reconcile_requests_for_target_tx(tx, target_id).await?;
                    let mut final_st = RequestStatus::Processing;
                    let mut siblings = Vec::new();
                    for (cid, cuid, cst) in changed {
                        if cid.as_i64() == req_id {
                            final_st = cst;
                        } else {
                            siblings.push((cid, cuid, cst));
                        }
                    }
                    Ok::<_, CoreError>((final_st, siblings))
                })
            })
            .await?;

        Ok((media_item_id, target_id, final_status, sibling_events))
    }

    async fn find_matching_target(
        &self,
        media_item_id: MediaItemId,
        quality_profile_id: QualityProfileId,
        target_library_id: Option<i64>,
    ) -> Result<Option<version_targets::Model>, CoreError> {
        let conn = self.db.read().conn();
        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
            .filter(version_targets::Column::QualityProfileId.eq(quality_profile_id.as_i64()))
            .order_by_asc(version_targets::Column::Id)
            .all(conn)
            .await?;
        Ok(if let Some(pin_lib) = target_library_id {
            targets.into_iter().find(|t| t.library_id == pin_lib)
        } else {
            targets.into_iter().next()
        })
    }

    async fn enable_requested_monitoring(
        &self,
        tid: VersionTargetId,
        vt: &version_targets::Model,
        effective_media_type: MediaType,
        monitor_future_seasons: bool,
        requested_seasons: &[i32],
    ) -> Result<(), CoreError> {
        match effective_media_type {
            MediaType::Movie => {
                if !vt.monitored && vt.file_count == 0 {
                    let _ = self
                        .targets
                        .update_target(
                            tid,
                            crate::targets::UpdateVersionTargetInput {
                                monitored: Some(true),
                                suppress_auto_move: true,
                                ..Default::default()
                            },
                        )
                        .await?;
                }
            }
            MediaType::Series | MediaType::Anime => {
                if monitor_future_seasons && vt.monitor_preset == MonitorPreset::None.as_str() {
                    let _ = self
                        .targets
                        .update_target(
                            tid,
                            crate::targets::UpdateVersionTargetInput {
                                monitor_preset: Some(MonitorPreset::Future),
                                suppress_auto_move: true,
                                ..Default::default()
                            },
                        )
                        .await?;
                }
                if !requested_seasons.is_empty() {
                    self.targets
                        .set_seasons_monitoring(tid, requested_seasons, true)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn resolve_destination_for_request(
        &self,
        media_item_id: MediaItemId,
        media_type: MediaType,
        quality_profile_id: QualityProfileId,
        explicit_library_id: Option<LibraryId>,
    ) -> Result<DestinationResolution, CoreError> {
        let conn = self.db.read().conn();

        if let Some(lib_id) = explicit_library_id {
            let Some(lib) = libraries::Entity::find_by_id(lib_id.as_i64())
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound(format!(
                    "Target library {} not found",
                    lib_id.as_i64()
                )));
            };
            if lib.media_type != media_type.as_str() {
                return Err(CoreError::validation(
                    format!(
                        "Library '{}' is for '{}', cannot fulfill '{}' request",
                        lib.name,
                        lib.media_type,
                        media_type.as_str()
                    ),
                    Some("target_library_id"),
                ));
            }
            let rf = pick_default_root_folder(conn, lib.id).await?.ok_or_else(|| {
                CoreError::Conflict(format!(
                    "Library '{}' has no root folders configured",
                    lib.name
                ))
            })?;
            return Ok(DestinationResolution {
                library_id: LibraryId::new(lib.id),
                library_name: lib.name,
                root_folder_id: RootFolderId::new(rf.id),
                default_minimum_availability: MinimumAvailability::from_str(
                    &lib.default_minimum_availability,
                )
                .unwrap_or(MinimumAvailability::Released),
                default_use_season_folders: lib.default_use_season_folders,
                explicit_rule_label: None,
                library_fallback_label: None,
                routing_mode: RoutingMode::Pinned,
                routed_by_rule_id: None,
            });
        }

        // Evaluate RoutingService first (`ReadDb`).
        let routing_out = self
            .routing
            .evaluate_for_context(EvaluateRoutingInput {
                stage: RoutingStage::Add,
                media_type,
                media_item_id: Some(media_item_id),
                moving_target_id: None,
                tag_ids: Vec::new(),
                genre_ids: Vec::new(),
                quality_profile_id: Some(quality_profile_id),
                has_file: false,
                file_resolution: None,
                file_hdr_format: None,
                content_rating: None,
                original_language: None,
                edition: None,
                proposed_folder_path: None,
                proposed_label: None,
            })
            .await?;

        if let (Some(lib_id), Some(rf_id)) = (
            routing_out.evaluation.target_library_id,
            routing_out.evaluation.target_root_folder_id,
        ) && let Some(lib) = libraries::Entity::find_by_id(lib_id.as_i64())
            .one(conn)
            .await?
        {
            return Ok(DestinationResolution {
                library_id: lib_id,
                library_name: lib.name,
                root_folder_id: rf_id,
                default_minimum_availability: MinimumAvailability::from_str(
                    &lib.default_minimum_availability,
                )
                .unwrap_or(MinimumAvailability::Released),
                default_use_season_folders: lib.default_use_season_folders,
                explicit_rule_label: routing_out.evaluation.default_label,
                library_fallback_label: routing_out.resolved_label,
                routing_mode: RoutingMode::Auto,
                routed_by_rule_id: routing_out.evaluation.matched_rule_id,
            });
        }

        // Fallback: pick an enabled library matching `media_type` that has at least one root folder,
        // preferring a library whose default quality profile matches the requested profile.
        let matching_libs = libraries::Entity::find()
            .filter(libraries::Column::MediaType.eq(media_type.as_str()))
            .filter(libraries::Column::Enabled.eq(true))
            .order_by_desc(libraries::Column::IsDefault)
            .order_by_asc(libraries::Column::Id)
            .all(conn)
            .await?;

        let lib_ids: Vec<i64> = matching_libs.iter().map(|l| l.id).collect();
        let default_rfs = pick_default_root_folders(conn, &lib_ids).await?;

        let mut preferred_match = None;
        let mut first_valid = None;
        for lib in matching_libs {
            let Some(rf) = default_rfs.get(&lib.id) else {
                continue;
            };
            let res = DestinationResolution {
                library_id: LibraryId::new(lib.id),
                library_name: lib.name,
                root_folder_id: RootFolderId::new(rf.id),
                default_minimum_availability: MinimumAvailability::from_str(
                    &lib.default_minimum_availability,
                )
                .unwrap_or(MinimumAvailability::Released),
                default_use_season_folders: lib.default_use_season_folders,
                explicit_rule_label: None,
                library_fallback_label: None,
                routing_mode: RoutingMode::Auto,
                routed_by_rule_id: None,
            };
            if lib.default_quality_profile_id == Some(quality_profile_id.as_i64())
                || lib.default_daily_quality_profile_id == Some(quality_profile_id.as_i64())
            {
                preferred_match = Some(res);
                break;
            }
            if first_valid.is_none() {
                first_valid = Some(res);
            }
        }

        preferred_match.or(first_valid).ok_or_else(|| {
            CoreError::Conflict(format!(
                "No enabled '{}' library with a root folder is configured to fulfill this request",
                media_type.as_str()
            ))
        })
    }
}

async fn pick_default_root_folders(
    conn: &sea_orm::DatabaseConnection,
    library_ids: &[i64],
) -> Result<HashMap<i64, root_folders::Model>, CoreError> {
    if library_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out: HashMap<i64, root_folders::Model> = HashMap::new();
    for chunk in library_ids.chunks(500) {
        let folders = root_folders::Entity::find()
            .filter(root_folders::Column::LibraryId.is_in(chunk.to_vec()))
            .order_by_asc(root_folders::Column::Id)
            .all(conn)
            .await?;
        for f in folders {
            let replace = match out.get(&f.library_id) {
                None => true,
                Some(existing) => !existing.is_default && f.is_default,
            };
            if replace {
                out.insert(f.library_id, f);
            }
        }
    }
    Ok(out)
}

async fn pick_default_root_folder(
    conn: &sea_orm::DatabaseConnection,
    library_id: i64,
) -> Result<Option<root_folders::Model>, CoreError> {
    Ok(pick_default_root_folders(conn, &[library_id])
        .await?
        .remove(&library_id))
}

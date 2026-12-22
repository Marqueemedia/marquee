//! Core media request lifecycle service (`create`, `approve`, `decline`, `cancel`, `retry`, `list`).
//!
//! Owns user/admin request state transitions, duplicate/quota checks, and summary aggregations.
//! Does *not* own fulfillment target provisioning (`requests::fulfill`), availability reconciliation
//! (`requests::reconcile`), or options projection (`requests::options`).
//! Invariants: holds per-request/user checks inside short write transactions and publishes
//! `DomainEvent::RequestUpdated` + outbox notifications only after DB commit.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::entities::{
    episodes, libraries, media_external_ids, media_items, media_request_seasons, media_requests,
    quality_profiles, seasons, version_target_episodes, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    ExternalIdProvider, LibraryId, MediaItemId, MediaRequestId, MediaRequestSeasonId, MediaType,
    QualityProfileId, RequestSource, RequestStatus, TvQuotaMode, UserId, VersionTargetId,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde_json::json;

use super::RequestService;
use super::policy::{
    compute_user_quota_conn, is_unrestricted_manager, profile_matches_media_type,
    resolve_principal_profile_grants_conn,
};
use super::types::{
    ApproveRequestInput, CreateRequestInput, DeclineRequestInput, MediaRequestView, RequestFilter,
    RequestSeasonView, RequestSummaryView,
};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::iam::IamService;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OUTBOX_TOPIC_EMAIL_SEND, OutboxDispatcher, OutboxEventInput};
use crate::sanitize_poster_url;

const MAX_NOTE_CHARS: usize = 500;
const MAX_DECLINE_REASON_CHARS: usize = 500;
const MAX_TITLE_CHARS: usize = 512;
const MAX_IMDB_CHARS: usize = 32;

fn clean_opt_chars(raw: Option<&str>, max_chars: usize) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(max_chars).collect())
}

fn normalize_seasons(raw: &[i32]) -> Result<Vec<i32>, CoreError> {
    let mut set = BTreeSet::new();
    for &sn in raw {
        if sn < 0 {
            return Err(CoreError::validation(
                "season_number must be >= 0",
                Some("seasons"),
            ));
        }
        set.insert(sn);
    }
    Ok(set.into_iter().collect())
}

fn tally_status(summary: &mut RequestSummaryView, status: &str) {
    summary.total += 1;
    match RequestStatus::from_str(status) {
        Ok(RequestStatus::Pending) => summary.pending += 1,
        Ok(RequestStatus::Approved) => summary.approved += 1,
        Ok(RequestStatus::Processing) => summary.processing += 1,
        Ok(RequestStatus::PartiallyAvailable) => summary.partially_available += 1,
        Ok(RequestStatus::Available) => summary.available += 1,
        Ok(RequestStatus::Declined) => summary.declined += 1,
        Ok(RequestStatus::Cancelled) => summary.cancelled += 1,
        Ok(RequestStatus::Failed) => summary.failed += 1,
        Err(_) => {}
    }
}

pub(super) async fn update_request_seasons_status_tx<C: ConnectionTrait>(
    conn: &C,
    request_id: i64,
    status: RequestStatus,
    now: DateTime<FixedOffset>,
) -> Result<(), CoreError> {
    let srows = media_request_seasons::Entity::find()
        .filter(media_request_seasons::Column::RequestId.eq(request_id))
        .all(conn)
        .await?;
    for srow in srows {
        let mut sa: media_request_seasons::ActiveModel = srow.into();
        sa.status = Set(status.as_str().to_string());
        sa.updated_at = Set(now);
        sa.update(conn).await?;
    }
    Ok(())
}

async fn validate_target_library_tx<C: ConnectionTrait>(
    conn: &C,
    lib_id: i64,
    media_type: MediaType,
) -> Result<(), CoreError> {
    let Some(lib) = libraries::Entity::find_by_id(lib_id).one(conn).await? else {
        return Err(CoreError::validation(
            format!("Target library {lib_id} does not exist"),
            Some("target_library_id"),
        ));
    };
    if lib.media_type != media_type.as_str() {
        return Err(CoreError::validation(
            format!(
                "Target library '{}' expects '{}', incompatible with '{}'",
                lib.name,
                lib.media_type,
                media_type.as_str()
            ),
            Some("target_library_id"),
        ));
    }
    Ok(())
}

async fn validate_quality_profile_tx<C: ConnectionTrait>(
    conn: &C,
    pid: QualityProfileId,
    media_type: MediaType,
) -> Result<(), CoreError> {
    let Some(prof) = quality_profiles::Entity::find_by_id(pid.as_i64())
        .one(conn)
        .await?
    else {
        return Err(CoreError::validation(
            format!("Quality profile {} does not exist", pid.as_i64()),
            Some("quality_profile_id"),
        ));
    };
    if !profile_matches_media_type(&prof.media_type, media_type) {
        return Err(CoreError::validation(
            format!(
                "Quality profile '{}' ({}) is incompatible with '{}'",
                prof.name,
                prof.media_type,
                media_type.as_str()
            ),
            Some("quality_profile_id"),
        ));
    }
    Ok(())
}

async fn ensure_no_conflict_or_already_available_tx<C: ConnectionTrait>(
    conn: &C,
    media_type: MediaType,
    tmdb_id: i32,
    profile_id: QualityProfileId,
    existing_media_item_id: Option<i64>,
    resolved_seasons: &[i32],
) -> Result<(), CoreError> {
    let active_same_profile = media_requests::Entity::find()
        .filter(media_requests::Column::MediaType.eq(media_type.as_str()))
        .filter(media_requests::Column::TmdbId.eq(tmdb_id))
        .filter(media_requests::Column::QualityProfileId.eq(profile_id.as_i64()))
        .filter(media_requests::Column::Status.is_in([
            RequestStatus::Pending.as_str(),
            RequestStatus::Approved.as_str(),
            RequestStatus::Processing.as_str(),
            RequestStatus::PartiallyAvailable.as_str(),
            RequestStatus::Available.as_str(),
        ]))
        .all(conn)
        .await?;

    match media_type {
        MediaType::Movie => {
            if let Some(mid) = existing_media_item_id {
                let available = version_targets::Entity::find()
                    .filter(version_targets::Column::MediaItemId.eq(mid))
                    .filter(version_targets::Column::QualityProfileId.eq(profile_id.as_i64()))
                    .all(conn)
                    .await?
                    .into_iter()
                    .any(|t| t.file_count > 0);
                if available {
                    return Err(CoreError::Conflict(
                        "This movie is already available in the selected quality profile"
                            .to_string(),
                    ));
                }
            }
            if !active_same_profile.is_empty() {
                return Err(CoreError::Conflict(
                    "An active request already exists for this movie and quality profile"
                        .to_string(),
                ));
            }
        }
        MediaType::Series | MediaType::Anime => {
            let req_ids: Vec<i64> = active_same_profile.iter().map(|r| r.id).collect();
            if !req_ids.is_empty() {
                let existing_seasons: HashSet<i32> = media_request_seasons::Entity::find()
                    .filter(media_request_seasons::Column::RequestId.is_in(req_ids))
                    .all(conn)
                    .await?
                    .into_iter()
                    .map(|s| s.season_number)
                    .collect();
                let overlap: Vec<i32> = resolved_seasons
                    .iter()
                    .copied()
                    .filter(|sn| existing_seasons.contains(sn))
                    .collect();
                if !overlap.is_empty() {
                    let joined = overlap
                        .iter()
                        .map(|n| n.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(CoreError::Conflict(format!(
                        "Season(s) {joined} already have an active request for this quality profile"
                    )));
                }
            }

            // Reject if any requested season is already 100% available across any target with this profile.
            if let Some(mid) = existing_media_item_id {
                let matching_targets = version_targets::Entity::find()
                    .filter(version_targets::Column::MediaItemId.eq(mid))
                    .filter(version_targets::Column::QualityProfileId.eq(profile_id.as_i64()))
                    .all(conn)
                    .await?;
                if !matching_targets.is_empty() {
                    let target_ids: Vec<i64> = matching_targets.iter().map(|t| t.id).collect();
                    let all_eps = episodes::Entity::find()
                        .filter(episodes::Column::MediaItemId.eq(mid))
                        .all(conn)
                        .await?;
                    let vtes = version_target_episodes::Entity::find()
                        .filter(version_target_episodes::Column::VersionTargetId.is_in(target_ids))
                        .filter(version_target_episodes::Column::HasFile.eq(true))
                        .all(conn)
                        .await?;
                    let mut have_by_target: HashMap<i64, HashSet<i64>> = HashMap::new();
                    for v in vtes {
                        have_by_target
                            .entry(v.version_target_id)
                            .or_default()
                            .insert(v.episode_id);
                    }
                    let mut already_avail = Vec::new();
                    for &sn in resolved_seasons {
                        let s_eps: Vec<i64> = all_eps
                            .iter()
                            .filter(|e| e.season_number == sn)
                            .map(|e| e.id)
                            .collect();
                        if !s_eps.is_empty()
                            && matching_targets.iter().any(|vt| {
                                have_by_target
                                    .get(&vt.id)
                                    .is_some_and(|have| s_eps.iter().all(|id| have.contains(id)))
                            })
                        {
                            already_avail.push(sn);
                        }
                    }
                    if !already_avail.is_empty() {
                        let joined = already_avail
                            .iter()
                            .map(|n| n.to_string())
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Err(CoreError::Conflict(format!(
                            "Season(s) {joined} are already available in the selected quality profile"
                        )));
                    }
                }
            }
        }
    }

    Ok(())
}

struct MetadataSnapshot {
    title: Option<String>,
    year: Option<i32>,
    poster_url: Option<String>,
    tvdb_id: Option<i32>,
    imdb_id: Option<String>,
    tmdb_seasons: Vec<(i32, Option<String>, Option<String>)>,
}

impl RequestService {
    /// Creates a new media request, validating RBAC permissions, granted quality profile,
    /// duplicate/availability conflicts, and rolling-window quotas atomically inside `write_tx`.
    /// Auto-approved requests are fulfilled immediately after the initial commit.
    pub async fn create_request(
        &self,
        principal: &AuthPrincipal,
        input: CreateRequestInput,
    ) -> Result<MediaRequestView, CoreError> {
        if !principal.has_permission("requests.create")
            && !principal.has_permission("requests.manage")
        {
            return Err(CoreError::Forbidden(
                "Missing required permission 'requests.create'".to_string(),
            ));
        }
        if input.tmdb_id <= 0 {
            return Err(CoreError::validation(
                "tmdb_id must be a positive integer",
                Some("tmdb_id"),
            ));
        }

        let settings = self.get_settings().await?;
        if !settings.enabled {
            return Err(CoreError::Forbidden(
                "Media requests are currently disabled".to_string(),
            ));
        }

        let note = if settings.allow_requester_note || principal.has_permission("requests.manage") {
            clean_opt_chars(input.note.as_deref(), MAX_NOTE_CHARS)
        } else {
            None
        };

        // Only managers may pin a specific destination library override.
        let target_library_id = if principal.has_permission("requests.manage") {
            input.target_library_id.map(LibraryId::as_i64)
        } else {
            None
        };

        // Resolve optional metadata snapshot outside the DB write transaction.
        let snapshot = self
            .fetch_metadata_snapshot_outside_tx(
                input.media_type,
                input.tmdb_id,
                input.title.as_deref(),
                input.year,
                input.poster_url.as_deref(),
                input.tvdb_id,
                input.imdb_id.as_deref(),
                input.all_seasons,
            )
            .await?;

        let resolved_title = snapshot.title.ok_or_else(|| {
            CoreError::validation(
                "title is required when TMDB metadata cannot be resolved",
                Some("title"),
            )
        })?;

        let resolved_seasons = match input.media_type {
            MediaType::Movie => Vec::new(),
            MediaType::Series | MediaType::Anime => {
                let mut list = normalize_seasons(&input.seasons)?;
                if list.is_empty() && input.all_seasons {
                    list = snapshot
                        .tmdb_seasons
                        .iter()
                        .map(|(sn, _, _)| *sn)
                        .filter(|&sn| sn > 0)
                        .collect();
                    list.sort_unstable();
                    list.dedup();
                }
                if list.is_empty() {
                    return Err(CoreError::validation(
                        "At least one season must be selected for series or anime requests",
                        Some("seasons"),
                    ));
                }
                list
            }
        };

        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();
        let principal_clone = principal.clone();
        let settings_clone = settings.clone();
        let profile_id = input.quality_profile_id;
        let media_type = input.media_type;
        let tmdb_id = input.tmdb_id;
        let source = input.source;
        let monitor_future = if media_type == MediaType::Movie {
            false
        } else {
            input.monitor_future_seasons
        };

        let (request_id, auto_approve) = self
            .db
            .write_tx(|tx| {
                let principal = principal_clone.clone();
                let settings = settings_clone.clone();
                let resolved_title = resolved_title.clone();
                let poster_url = snapshot.poster_url.clone();
                let imdb_id = snapshot.imdb_id.clone();
                let resolved_seasons = resolved_seasons.clone();
                let note = note.clone();
                Box::pin(async move {
                    // 0. On PostgreSQL, serialize concurrent requests per user (quota) and per
                    //    (media_type, tmdb_id, quality_profile_id) target (duplicate check).
                    let user_lock = format!("marquee:req:user:{}", principal.user_id);
                    let target_lock = format!(
                        "marquee:req:target:{}:{}:{}",
                        media_type.as_str(),
                        tmdb_id,
                        profile_id.as_i64()
                    );
                    marquee_db::acquire_tx_advisory_locks(
                        tx,
                        &[user_lock.as_str(), target_lock.as_str()],
                    )
                    .await?;

                    // 1. Validate quality profile access grant.
                    let (grants, _) =
                        resolve_principal_profile_grants_conn(tx, &principal, media_type).await?;
                    let Some(grant) = grants
                        .iter()
                        .find(|g| g.quality_profile_id == profile_id)
                    else {
                        return Err(CoreError::Forbidden(format!(
                            "You do not have permission to request quality profile {}",
                            profile_id.as_i64()
                        )));
                    };

                    if let Some(lib_id) = target_library_id {
                        validate_target_library_tx(tx, lib_id, media_type).await?;
                    }

                    // 2. Duplicate / already-available checks.
                    let provider = ExternalIdProvider::tmdb_for(media_type);
                    let existing_media_item_id = media_external_ids::Entity::find()
                        .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
                        .filter(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
                        .one(tx)
                        .await?
                        .map(|r| r.media_item_id);

                    ensure_no_conflict_or_already_available_tx(
                        tx,
                        media_type,
                        tmdb_id,
                        profile_id,
                        existing_media_item_id,
                        &resolved_seasons,
                    )
                    .await?;

                    // 3. Enforce rolling-window quota atomically inside write_tx.
                    let quota = compute_user_quota_conn(tx, &principal, &settings, now_utc).await?;
                    let (bucket, cost, label) = match media_type {
                        MediaType::Movie => (&quota.movie, 1i32, "movie"),
                        MediaType::Series | MediaType::Anime => {
                            let c = match settings.tv_quota_mode {
                                TvQuotaMode::Series => 1i32,
                                TvQuotaMode::Season => {
                                    i32::try_from(resolved_seasons.len()).unwrap_or(i32::MAX)
                                }
                            };
                            (&quota.tv, c, "TV")
                        }
                    };
                    if !bucket.unlimited && bucket.used.saturating_add(cost) > bucket.limit {
                        return Err(CoreError::TooManyRequests(format!(
                            "You have reached your {label} request limit ({}/{} per {} days)",
                            bucket.used, bucket.limit, bucket.window_days
                        )));
                    }

                    // 4. Insert request + season rows.
                    let initial_status = if grant.auto_approve {
                        RequestStatus::Approved
                    } else {
                        RequestStatus::Pending
                    };
                    let inserted = media_requests::ActiveModel {
                        user_id: Set(principal.user_id.to_string()),
                        media_type: Set(media_type.as_str().to_string()),
                        tmdb_id: Set(tmdb_id),
                        tvdb_id: Set(snapshot.tvdb_id),
                        imdb_id: Set(imdb_id),
                        title: Set(resolved_title.clone()),
                        year: Set(snapshot.year),
                        poster_url: Set(poster_url),
                        quality_profile_id: Set(profile_id.as_i64()),
                        target_library_id: Set(target_library_id),
                        media_item_id: Set(existing_media_item_id),
                        version_target_id: Set(None),
                        status: Set(initial_status.as_str().to_string()),
                        source: Set(source.as_str().to_string()),
                        monitor_future_seasons: Set(monitor_future),
                        note: Set(note),
                        reviewed_by: Set(if grant.auto_approve {
                            Some(principal.user_id.to_string())
                        } else {
                            None
                        }),
                        reviewed_at: Set(if grant.auto_approve { Some(now) } else { None }),
                        decline_reason: Set(None),
                        failure_reason: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    for sn in &resolved_seasons {
                        media_request_seasons::ActiveModel {
                            request_id: Set(inserted.id),
                            season_number: Set(*sn),
                            status: Set(initial_status.as_str().to_string()),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }

                    // 5. Enqueue admin notification when manual approval is required.
                    if !grant.auto_approve {
                        OutboxDispatcher::enqueue_in_tx(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                dedup_key: Some(format!("request_pending:{}", inserted.id)),
                                payload: json!({
                                    "event": "request_pending",
                                    "request_id": inserted.id,
                                    "user_id": principal.user_id.to_string(),
                                    "username": principal.username,
                                    "media_type": media_type.as_str(),
                                    "title": format!("New Request: {resolved_title}"),
                                    "message": format!("{} requested '{}'", principal.username, resolved_title),
                                }),
                            },
                        )
                        .await?;
                    }

                    Ok::<_, CoreError>((MediaRequestId::new(inserted.id), grant.auto_approve))
                })
            })
            .await?;

        self.events.publish(DomainEvent::RequestCreated {
            request_id,
            user_id: principal.user_id,
        });

        if auto_approve {
            return self.fulfill_approved_request(request_id).await;
        }

        self.load_request_view_by_id(request_id).await
    }

    /// Paginated list of media requests (`ReadDb` only). Non-managers are strictly scoped to
    /// their own requests.
    pub async fn list_requests(
        &self,
        principal: &AuthPrincipal,
        filter: RequestFilter,
        page: PageRequest,
    ) -> Result<Paginated<MediaRequestView>, CoreError> {
        let can_manage = principal.has_permission("requests.manage");
        if !can_manage && !principal.has_permission("requests.create") {
            return Err(CoreError::Forbidden(
                "Missing required permission 'requests.create'".to_string(),
            ));
        }

        let conn = self.db.read().conn();
        let page = page.normalized();
        let mut cond = Condition::all();

        if !can_manage || filter.mine {
            cond = cond.add(media_requests::Column::UserId.eq(principal.user_id.to_string()));
        } else if let Some(uid) = filter.user_id {
            cond = cond.add(media_requests::Column::UserId.eq(uid.to_string()));
        }

        if let Some(status) = filter.status {
            cond = cond.add(media_requests::Column::Status.eq(status.as_str()));
        }
        if let Some(mt) = filter.media_type {
            cond = cond.add(media_requests::Column::MediaType.eq(mt.as_str()));
        }
        if let Some(tmdb_id) = filter.tmdb_id {
            cond = cond.add(media_requests::Column::TmdbId.eq(tmdb_id));
        }

        let paginator = media_requests::Entity::find()
            .filter(cond)
            .order_by_desc(media_requests::Column::CreatedAt)
            .order_by_desc(media_requests::Column::Id)
            .paginate(conn, page.page_size);
        let total = paginator.num_items().await?;
        let rows = paginator.fetch_page(page.page.saturating_sub(1)).await?;

        let views = hydrate_request_views(conn, rows).await?;
        Ok(Paginated::new(views, page, total))
    }

    pub async fn get_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
    ) -> Result<MediaRequestView, CoreError> {
        let view = self.load_request_view_by_id(id).await?;
        if view.user_id != principal.user_id && !principal.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "You do not have permission to view this request".to_string(),
            ));
        }
        Ok(view)
    }

    /// Status counts for dashboard / navigation badges (`ReadDb` only).
    /// Queries only `(status, user_id)` in a single pass.
    pub async fn summary(
        &self,
        principal: &AuthPrincipal,
        mine_only: bool,
    ) -> Result<RequestSummaryView, CoreError> {
        let (scope, mine) = self.summary_with_mine(principal).await?;
        Ok(if mine_only { mine } else { scope })
    }

    /// Computes both the principal's visible scope summary and their own (`mine`) summary in a
    /// single lightweight `ReadDb` query selecting only `(status, user_id)`.
    pub async fn summary_with_mine(
        &self,
        principal: &AuthPrincipal,
    ) -> Result<(RequestSummaryView, RequestSummaryView), CoreError> {
        let can_manage = principal.has_permission("requests.manage");
        if !can_manage && !principal.has_permission("requests.create") {
            return Err(CoreError::Forbidden(
                "Missing required permission 'requests.create'".to_string(),
            ));
        }

        let conn = self.db.read().conn();
        let uid_str = principal.user_id.to_string();
        let mut query = media_requests::Entity::find()
            .select_only()
            .column(media_requests::Column::Status)
            .column(media_requests::Column::UserId);
        if !can_manage {
            query = query.filter(media_requests::Column::UserId.eq(&uid_str));
        }
        let rows: Vec<(String, String)> = query.into_tuple().all(conn).await?;

        let mut scope = RequestSummaryView::default();
        let mut mine = RequestSummaryView::default();
        for (status, row_uid) in rows {
            tally_status(&mut scope, &status);
            if !can_manage || row_uid == uid_str {
                tally_status(&mut mine, &status);
            }
        }
        Ok((scope, mine))
    }

    /// Approves a `pending` request (with optional profile/library/season overrides) and
    /// fulfills it into `CatalogService` + `TargetService`.
    pub async fn approve_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
        input: ApproveRequestInput,
    ) -> Result<MediaRequestView, CoreError> {
        principal.require_permission("requests.manage")?;
        let now = Utc::now().fixed_offset();
        let reviewer_id = principal.user_id.to_string();

        let override_seasons = match input.seasons {
            Some(ref s) => Some(normalize_seasons(s)?),
            None => None,
        };

        self.db
            .write_tx(|tx| {
                let reviewer_id = reviewer_id.clone();
                let override_seasons = override_seasons.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:req:id:{}", id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Request {} not found",
                            id.as_i64()
                        )));
                    };
                    let current = RequestStatus::from_str(&row.status)?;
                    if current != RequestStatus::Pending {
                        return Err(CoreError::Conflict(format!(
                            "Only pending requests can be approved (current status: '{}')",
                            current.as_str()
                        )));
                    }

                    let media_type = MediaType::from_str(&row.media_type)?;

                    if let Some(pid) = input.quality_profile_id {
                        validate_quality_profile_tx(tx, pid, media_type).await?;
                    }
                    if let Some(lib_id) = input.target_library_id {
                        validate_target_library_tx(tx, lib_id.as_i64(), media_type).await?;
                    }

                    let req_title = row.title.clone();
                    let req_uid = row.user_id.clone();

                    let mut active: media_requests::ActiveModel = row.into();
                    if let Some(pid) = input.quality_profile_id {
                        active.quality_profile_id = Set(pid.as_i64());
                    }
                    if let Some(lib_id) = input.target_library_id {
                        active.target_library_id = Set(Some(lib_id.as_i64()));
                    }
                    if let Some(mf) = input.monitor_future_seasons
                        && media_type != MediaType::Movie
                    {
                        active.monitor_future_seasons = Set(mf);
                    }
                    active.status = Set(RequestStatus::Approved.as_str().to_string());
                    active.reviewed_by = Set(Some(reviewer_id));
                    active.reviewed_at = Set(Some(now));
                    active.decline_reason = Set(None);
                    active.failure_reason = Set(None);
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    if let Some(new_seasons) = override_seasons
                        && media_type != MediaType::Movie
                    {
                        if new_seasons.is_empty() {
                            return Err(CoreError::validation(
                                "At least one season must be selected",
                                Some("seasons"),
                            ));
                        }
                        media_request_seasons::Entity::delete_many()
                            .filter(media_request_seasons::Column::RequestId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                        for sn in new_seasons {
                            media_request_seasons::ActiveModel {
                                request_id: Set(id.as_i64()),
                                season_number: Set(sn),
                                status: Set(RequestStatus::Approved.as_str().to_string()),
                                created_at: Set(now),
                                updated_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                        }
                    } else {
                        update_request_seasons_status_tx(
                            tx,
                            id.as_i64(),
                            RequestStatus::Approved,
                            now,
                        )
                        .await?;
                    }

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: Some(format!("request_approved:{}", id.as_i64())),
                            payload: json!({
                                "event": "request_approved",
                                "request_id": id.as_i64(),
                                "user_id": req_uid,
                                "title": format!("Request Approved: {req_title}"),
                                "message": format!("Your request for '{req_title}' has been approved."),
                            }),
                        },
                    )
                    .await?;

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_EMAIL_SEND.to_string(),
                            dedup_key: Some(format!("email:request_approved:{}", id.as_i64())),
                            payload: json!({
                                "kind": "user_notification",
                                "event": "request_approved",
                                "request_id": id.as_i64(),
                                "user_id": req_uid,
                                "title": format!("Request Approved: {req_title}"),
                                "message": format!("Your request for '{req_title}' has been approved."),
                            }),
                        },
                    )
                    .await?;

                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.fulfill_approved_request(id).await
    }

    /// Declines a `pending` or `failed` request, freeing the requester's rolling quota immediately.
    pub async fn decline_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
        input: DeclineRequestInput,
    ) -> Result<MediaRequestView, CoreError> {
        principal.require_permission("requests.manage")?;
        let now = Utc::now().fixed_offset();
        let reviewer_id = principal.user_id.to_string();
        let reason = clean_opt_chars(input.reason.as_deref(), MAX_DECLINE_REASON_CHARS);

        let owner_uid = self
            .db
            .write_tx(|tx| {
                let reviewer_id = reviewer_id.clone();
                let reason = reason.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:req:id:{}", id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Request {} not found",
                            id.as_i64()
                        )));
                    };
                    let current = RequestStatus::from_str(&row.status)?;
                    if !matches!(current, RequestStatus::Pending | RequestStatus::Failed) {
                        return Err(CoreError::Conflict(format!(
                            "Only pending or failed requests can be declined (current status: '{}')",
                            current.as_str()
                        )));
                    }

                    let req_title = row.title.clone();
                    let req_uid = row.user_id.clone();

                    let mut active: media_requests::ActiveModel = row.into();
                    active.status = Set(RequestStatus::Declined.as_str().to_string());
                    active.reviewed_by = Set(Some(reviewer_id));
                    active.reviewed_at = Set(Some(now));
                    active.decline_reason = Set(reason.clone());
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    update_request_seasons_status_tx(tx, id.as_i64(), RequestStatus::Declined, now)
                        .await?;

                    let declined_msg = match reason {
                        Some(ref r) => format!("Your request for '{req_title}' was declined: {r}"),
                        None => format!("Your request for '{req_title}' was declined."),
                    };
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: Some(format!("request_declined:{}", id.as_i64())),
                            payload: json!({
                                "event": "request_declined",
                                "request_id": id.as_i64(),
                                "user_id": req_uid,
                                "title": format!("Request Declined: {req_title}"),
                                "message": declined_msg,
                            }),
                        },
                    )
                    .await?;

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_EMAIL_SEND.to_string(),
                            dedup_key: Some(format!("email:request_declined:{}", id.as_i64())),
                            payload: json!({
                                "kind": "user_notification",
                                "event": "request_declined",
                                "request_id": id.as_i64(),
                                "user_id": req_uid,
                                "title": format!("Request Declined: {req_title}"),
                                "message": declined_msg,
                            }),
                        },
                    )
                    .await?;

                    Ok::<_, CoreError>(req_uid)
                })
            })
            .await?;

        if let Ok(uid) = owner_uid.parse::<UserId>() {
            self.events.publish(DomainEvent::RequestUpdated {
                request_id: id,
                user_id: uid,
                status: RequestStatus::Declined,
            });
        }

        self.load_request_view_by_id(id).await
    }

    /// Cancels the requester's own `pending` request (freeing quota) or, for `requests.manage`,
    /// deletes any request outright.
    pub async fn cancel_or_delete_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
    ) -> Result<(), CoreError> {
        let can_manage = principal.has_permission("requests.manage");
        let now = Utc::now().fixed_offset();
        let principal_uid_str = principal.user_id.to_string();

        let (owner_uid_str, new_status) = self
            .db
            .write_tx(|tx| {
                let principal_uid_str = principal_uid_str.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:req:id:{}", id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Request {} not found",
                            id.as_i64()
                        )));
                    };
                    let owner = row.user_id.clone();
                    let status = RequestStatus::from_str(&row.status)?;

                    if can_manage {
                        media_requests::Entity::delete_by_id(id.as_i64())
                            .exec(tx)
                            .await?;
                        return Ok::<_, CoreError>((owner, RequestStatus::Cancelled));
                    }

                    if owner != principal_uid_str {
                        return Err(CoreError::Forbidden(
                            "You can only cancel your own pending requests".to_string(),
                        ));
                    }
                    if status != RequestStatus::Pending {
                        return Err(CoreError::Conflict(format!(
                            "Only pending requests can be cancelled (current status: '{}')",
                            status.as_str()
                        )));
                    }

                    let mut active: media_requests::ActiveModel = row.into();
                    active.status = Set(RequestStatus::Cancelled.as_str().to_string());
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    update_request_seasons_status_tx(
                        tx,
                        id.as_i64(),
                        RequestStatus::Cancelled,
                        now,
                    )
                    .await?;

                    Ok::<_, CoreError>((owner, RequestStatus::Cancelled))
                })
            })
            .await?;

        if let Ok(uid) = owner_uid_str.parse::<UserId>() {
            self.events.publish(DomainEvent::RequestUpdated {
                request_id: id,
                user_id: uid,
                status: new_status,
            });
        }

        Ok(())
    }

    /// Retries fulfillment for a `failed` (or stalled `approved`) request.
    pub async fn retry_request(
        &self,
        principal: &AuthPrincipal,
        id: MediaRequestId,
    ) -> Result<MediaRequestView, CoreError> {
        principal.require_permission("requests.manage")?;
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let lock_key = format!("marquee:req:id:{}", id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Request {} not found",
                            id.as_i64()
                        )));
                    };
                    let current = RequestStatus::from_str(&row.status)?;
                    if !matches!(current, RequestStatus::Failed | RequestStatus::Approved) {
                        return Err(CoreError::Conflict(format!(
                            "Only failed or approved requests can be retried (current status: '{}')",
                            current.as_str()
                        )));
                    }
                    let mut active: media_requests::ActiveModel = row.into();
                    active.status = Set(RequestStatus::Approved.as_str().to_string());
                    active.failure_reason = Set(None);
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    update_request_seasons_status_tx(tx, id.as_i64(), RequestStatus::Approved, now)
                        .await?;

                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.fulfill_approved_request(id).await
    }

    pub(super) async fn load_request_view_by_id(
        &self,
        id: MediaRequestId,
    ) -> Result<MediaRequestView, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = media_requests::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Request {} not found",
                id.as_i64()
            )));
        };
        let mut views = hydrate_request_views(conn, vec![row]).await?;
        views.pop().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!("Failed to hydrate request {}", id.as_i64()))
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_metadata_snapshot_outside_tx(
        &self,
        media_type: MediaType,
        tmdb_id: i32,
        input_title: Option<&str>,
        input_year: Option<i32>,
        input_poster: Option<&str>,
        input_tvdb: Option<i32>,
        input_imdb: Option<&str>,
        need_seasons: bool,
    ) -> Result<MetadataSnapshot, CoreError> {
        let mut snap = MetadataSnapshot {
            title: clean_opt_chars(input_title, MAX_TITLE_CHARS),
            year: input_year,
            poster_url: sanitize_poster_url(input_poster),
            tvdb_id: input_tvdb,
            imdb_id: clean_opt_chars(input_imdb, MAX_IMDB_CHARS),
            tmdb_seasons: Vec::new(),
        };

        let needs_tmdb = snap.title.is_none()
            || snap.poster_url.is_none()
            || snap.year.is_none()
            || (need_seasons && matches!(media_type, MediaType::Series | MediaType::Anime));

        if needs_tmdb && let Ok(client) = self.settings.tmdb_client().await {
            match media_type {
                MediaType::Movie => {
                    if let Ok(d) = client.movie_details(tmdb_id).await {
                        if snap.title.is_none() {
                            snap.title = clean_opt_chars(Some(&d.title), MAX_TITLE_CHARS);
                        }
                        if snap.year.is_none() {
                            snap.year = d.year;
                        }
                        if let Some(tmdb_poster) = sanitize_poster_url(d.poster_url.as_deref()) {
                            snap.poster_url = Some(tmdb_poster);
                        }
                        if snap.imdb_id.is_none() {
                            snap.imdb_id = clean_opt_chars(d.imdb_id.as_deref(), MAX_IMDB_CHARS);
                        }
                    }
                }
                MediaType::Series | MediaType::Anime => {
                    if let Ok(d) = client.tv_details(tmdb_id).await {
                        if snap.title.is_none() {
                            snap.title = clean_opt_chars(Some(&d.title), MAX_TITLE_CHARS);
                        }
                        if snap.year.is_none() {
                            snap.year = d.year;
                        }
                        if let Some(tmdb_poster) = sanitize_poster_url(d.poster_url.as_deref()) {
                            snap.poster_url = Some(tmdb_poster);
                        }
                        if snap.tvdb_id.is_none() {
                            snap.tvdb_id = d.tvdb_id;
                        }
                        if snap.imdb_id.is_none() {
                            snap.imdb_id = clean_opt_chars(d.imdb_id.as_deref(), MAX_IMDB_CHARS);
                        }
                        snap.tmdb_seasons = d
                            .seasons
                            .into_iter()
                            .map(|s| (s.season_number, s.name, s.air_date))
                            .collect();
                    }
                }
            }
        }

        // Fall back to local catalog if item already exists.
        if snap.title.is_none()
            || (need_seasons
                && snap.tmdb_seasons.is_empty()
                && matches!(media_type, MediaType::Series | MediaType::Anime))
        {
            let conn = self.db.read().conn();
            let provider = ExternalIdProvider::tmdb_for(media_type);
            if let Some(ext) = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
                .one(conn)
                .await?
            {
                if snap.title.is_none()
                    && let Some(item) = media_items::Entity::find_by_id(ext.media_item_id)
                        .one(conn)
                        .await?
                {
                    snap.title = Some(item.title);
                    if snap.year.is_none() {
                        snap.year = item.year;
                    }
                    if snap.poster_url.is_none() {
                        snap.poster_url = item.poster_url;
                    }
                }
                if need_seasons && snap.tmdb_seasons.is_empty() {
                    let local_s = seasons::Entity::find()
                        .filter(seasons::Column::MediaItemId.eq(ext.media_item_id))
                        .order_by_asc(seasons::Column::SeasonNumber)
                        .all(conn)
                        .await?;
                    snap.tmdb_seasons = local_s
                        .into_iter()
                        .map(|s| (s.season_number, s.name, s.air_date))
                        .collect();
                }
            }
        }

        Ok(snap)
    }

    /// Returns whether `principal` is an unrestricted manager (`Admin` or `requests.manage` +
    /// `library.manage`). Exposed for UI/API capability checks.
    pub fn is_unrestricted_manager(principal: &AuthPrincipal) -> bool {
        is_unrestricted_manager(principal)
    }
}

async fn hydrate_request_views<C: ConnectionTrait>(
    conn: &C,
    rows: Vec<media_requests::Model>,
) -> Result<Vec<MediaRequestView>, CoreError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let req_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let user_ids: Vec<String> = rows
        .iter()
        .flat_map(|r| std::iter::once(r.user_id.clone()).chain(r.reviewed_by.clone()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let profile_ids: Vec<i64> = rows
        .iter()
        .map(|r| r.quality_profile_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let usernames = IamService::batch_usernames_conn(conn, &user_ids).await?;

    let profile_names: HashMap<i64, String> = if profile_ids.is_empty() {
        HashMap::new()
    } else {
        quality_profiles::Entity::find()
            .filter(quality_profiles::Column::Id.is_in(profile_ids))
            .all(conn)
            .await?
            .into_iter()
            .map(|p| (p.id, p.name))
            .collect()
    };

    let season_rows = media_request_seasons::Entity::find()
        .filter(media_request_seasons::Column::RequestId.is_in(req_ids))
        .order_by_asc(media_request_seasons::Column::SeasonNumber)
        .all(conn)
        .await?;

    let mut seasons_by_req: HashMap<i64, Vec<RequestSeasonView>> = HashMap::new();
    for s in season_rows {
        let status = RequestStatus::from_str(&s.status).unwrap_or(RequestStatus::Pending);
        seasons_by_req
            .entry(s.request_id)
            .or_default()
            .push(RequestSeasonView {
                id: MediaRequestSeasonId::new(s.id),
                season_number: s.season_number,
                status,
            });
    }

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let user_id = row.user_id.parse::<UserId>().map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "invalid user_id '{}' on request {}: {e}",
                row.user_id,
                row.id
            ))
        })?;
        let reviewed_by = row
            .reviewed_by
            .as_deref()
            .and_then(|s| s.parse::<UserId>().ok());
        let reviewed_by_username = row
            .reviewed_by
            .as_deref()
            .and_then(|s| usernames.get(s).cloned());
        let username = usernames
            .get(&row.user_id)
            .cloned()
            .unwrap_or_else(|| "Unknown".to_string());
        let quality_profile_name = profile_names
            .get(&row.quality_profile_id)
            .cloned()
            .unwrap_or_else(|| format!("Profile #{}", row.quality_profile_id));

        out.push(MediaRequestView {
            id: MediaRequestId::new(row.id),
            user_id,
            username,
            media_type: MediaType::from_str(&row.media_type)?,
            tmdb_id: row.tmdb_id,
            tvdb_id: row.tvdb_id,
            imdb_id: row.imdb_id,
            title: row.title,
            year: row.year,
            poster_url: row.poster_url,
            quality_profile_id: QualityProfileId::new(row.quality_profile_id),
            quality_profile_name,
            target_library_id: row.target_library_id.map(LibraryId::new),
            media_item_id: row.media_item_id.map(MediaItemId::new),
            version_target_id: row.version_target_id.map(VersionTargetId::new),
            status: RequestStatus::from_str(&row.status)?,
            source: RequestSource::from_str(&row.source)?,
            monitor_future_seasons: row.monitor_future_seasons,
            note: row.note,
            reviewed_by,
            reviewed_by_username,
            reviewed_at: row.reviewed_at.map(|ts| ts.with_timezone(&Utc)),
            decline_reason: row.decline_reason,
            failure_reason: row.failure_reason,
            seasons: seasons_by_req.remove(&row.id).unwrap_or_default(),
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
        });
    }

    Ok(out)
}

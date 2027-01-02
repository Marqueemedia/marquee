//! Media request creation, pre-TMDB eligibility check, and metadata snapshot loading.
//!
//! Owns `RequestService::create_request` and external TMDB/local catalog snapshot resolution.
//! Does *not* own approval/decline/cancel/retry moderation (`moderation`) or fulfillment (`fulfill`).
//! Invariants: runs a cheap `ReadDb` pre-check before calling TMDB, reloads the live actor
//! principal inside `write_tx` (`IamService::resolve_live_principal_tx`), and holds normalized
//! target advisory locks covering both `series` and `anime`.

use chrono::Utc;
use marquee_db::entities::{media_items, media_request_seasons, media_requests, seasons};
use marquee_domain::{
    LibraryId, MediaRequestId, MediaType, RequestStatus, TvQuotaMode,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use super::super::RequestService;
use super::super::policy::{
    compute_user_quota_conn, is_unlimited_quota, resolve_principal_profile_grants_conn,
};
use super::super::types::{CreateRequestInput, MediaRequestView};
use super::{
    MAX_NOTE_CHARS, MAX_TITLE_CHARS, clean_opt_multiline, clean_opt_single_line,
    ensure_no_conflict_or_already_available_tx, normalize_seasons, request_target_lock_key,
    resolve_existing_media_item_id_conn, validate_optional_imdb_id, validate_optional_tvdb_id,
    validate_optional_year, validate_target_library_tx,
};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::iam::IamService;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use crate::sanitize_poster_url;

struct MetadataSnapshot {
    title: Option<String>,
    year: Option<i32>,
    poster_url: Option<String>,
    tvdb_id: Option<i32>,
    imdb_id: Option<String>,
    tmdb_seasons: Vec<(i32, Option<String>, Option<String>)>,
}

impl RequestService {
    /// Creates a new media request, validating live RBAC permissions, granted quality profile,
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
        validate_optional_year(input.year)?;
        validate_optional_tvdb_id(input.tvdb_id)?;
        let validated_imdb = validate_optional_imdb_id(input.imdb_id.as_deref())?;
        let validated_title =
            clean_opt_single_line(input.title.as_deref(), MAX_TITLE_CHARS, "title")?;
        let validated_note =
            clean_opt_multiline(input.note.as_deref(), MAX_NOTE_CHARS, "note")?;
        let prequel_ids = if input.also_request_prequel_tmdb_ids.is_empty() {
            Vec::new()
        } else {
            if !matches!(input.media_type, MediaType::Movie | MediaType::Anime) {
                return Err(CoreError::validation(
                    "also_request_prequel_tmdb_ids is only supported for movie and anime requests",
                    Some("also_request_prequel_tmdb_ids"),
                ));
            }
            if input.also_request_prequel_tmdb_ids.len() > 10 {
                return Err(CoreError::validation(
                    "also_request_prequel_tmdb_ids cannot exceed 10 items",
                    Some("also_request_prequel_tmdb_ids"),
                ));
            }
            let mut seen = std::collections::HashSet::new();
            for &pid in &input.also_request_prequel_tmdb_ids {
                if pid <= 0 {
                    return Err(CoreError::validation(
                        "also_request_prequel_tmdb_ids entries must be positive integers",
                        Some("also_request_prequel_tmdb_ids"),
                    ));
                }
                if pid == input.tmdb_id {
                    return Err(CoreError::validation(
                        "also_request_prequel_tmdb_ids cannot include the primary tmdb_id",
                        Some("also_request_prequel_tmdb_ids"),
                    ));
                }
                if !seen.insert(pid) {
                    return Err(CoreError::validation(
                        "also_request_prequel_tmdb_ids contains duplicate IDs",
                        Some("also_request_prequel_tmdb_ids"),
                    ));
                }
            }
            input.also_request_prequel_tmdb_ids.clone()
        };
        let pre_seasons = match input.media_type {
            MediaType::Movie => Vec::new(),
            MediaType::Series | MediaType::Anime => normalize_seasons(&input.seasons)?,
        };

        let settings = self.get_settings().await?;
        if !settings.enabled {
            return Err(CoreError::Forbidden(
                "Media requests are currently disabled".to_string(),
            ));
        }

        let delegated_target_uid = input
            .on_behalf_of_user_id
            .filter(|&uid| uid != principal.user_id);
        let is_delegated = delegated_target_uid.is_some();

        // Cheap ReadDb pre-check before hitting external TMDB endpoints so disabled, revoked,
        // unauthorized, or quota-exhausted callers cannot burn external API quota.
        {
            let conn = self.db.read().conn();
            let Some(mut pre_live) =
                IamService::load_active_principal_conn(conn, principal.user_id).await?
            else {
                return Err(CoreError::Forbidden("Acting user is disabled".to_string()));
            };
            if matches!(
                principal.auth_method,
                crate::auth::AuthMethod::ApiKey { scoped: true }
            ) {
                pre_live
                    .permissions
                    .retain(|p| principal.permissions.contains(p));
            }
            if !pre_live.has_permission("requests.create")
                && !pre_live.has_permission("requests.manage")
            {
                return Err(CoreError::Forbidden(
                    "Missing required permission 'requests.create'".to_string(),
                ));
            }
            let pre_owner = if let Some(target_uid) = delegated_target_uid {
                if !pre_live.has_permission("requests.manage") {
                    return Err(CoreError::Forbidden(
                        "Only request managers can submit requests on behalf of another user"
                            .to_string(),
                    ));
                }
                let Some(target_pre) =
                    IamService::load_active_principal_conn(conn, target_uid).await?
                else {
                    return Err(CoreError::validation(
                        "Selected user does not exist or is disabled",
                        Some("on_behalf_of_user_id"),
                    ));
                };
                if target_pre.is_effective_admin() && !pre_live.is_effective_admin() {
                    return Err(CoreError::Forbidden(
                        "Only Admins can submit requests on behalf of an Admin user".to_string(),
                    ));
                }
                target_pre
            } else {
                pre_live.clone()
            };
            let (pre_grants, _) =
                resolve_principal_profile_grants_conn(conn, &pre_live, input.media_type).await?;
            if !pre_grants
                .iter()
                .any(|g| g.quality_profile_id == input.quality_profile_id)
            {
                return Err(CoreError::Forbidden(format!(
                    "You do not have permission to request quality profile {}",
                    input.quality_profile_id.as_i64()
                )));
            }
            let skip_quota_precheck = is_delegated
                && (is_unlimited_quota(&pre_live) || is_unlimited_quota(&pre_owner));
            if !skip_quota_precheck {
                let pre_quota =
                    compute_user_quota_conn(conn, &pre_owner, &settings, Utc::now()).await?;
                let (bucket, min_cost, label) = match input.media_type {
                    MediaType::Movie => (
                        &pre_quota.movie,
                        1i32.saturating_add(i32::try_from(prequel_ids.len()).unwrap_or(0)),
                        "movie",
                    ),
                    MediaType::Series | MediaType::Anime => {
                        let c = match settings.tv_quota_mode {
                            TvQuotaMode::Series => {
                                1i32.saturating_add(i32::try_from(prequel_ids.len()).unwrap_or(0))
                            }
                            TvQuotaMode::Season => {
                                i32::try_from(pre_seasons.len().max(1)).unwrap_or(i32::MAX)
                            }
                        };
                        (&pre_quota.tv, c, "TV")
                    }
                };
                if !bucket.unlimited && bucket.used.saturating_add(min_cost) > bucket.limit {
                    return Err(CoreError::TooManyRequests(format!(
                        "You have reached your {label} request limit ({}/{} per {} days)",
                        bucket.used, bucket.limit, bucket.window_days
                    )));
                }
            }
        }

        // Resolve optional metadata snapshot outside the DB write transaction.
        let snapshot = self
            .fetch_metadata_snapshot_outside_tx(
                input.media_type,
                input.tmdb_id,
                validated_title.as_deref(),
                input.year,
                input.poster_url.as_deref(),
                input.tvdb_id,
                validated_imdb.as_deref(),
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
                let mut list = pre_seasons;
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
        let tvdb_id = snapshot.tvdb_id;
        let source = input.source;
        let monitor_future = if media_type == MediaType::Movie {
            false
        } else {
            input.monitor_future_seasons
        };
        let requested_target_lib = input.target_library_id.map(LibraryId::as_i64);
        let prequel_count_for_quota = i32::try_from(prequel_ids.len()).unwrap_or(0);

        let (request_id, auto_approve, actor_user_id) = self
            .db
            .write_tx(|tx| {
                let principal = principal_clone.clone();
                let settings = settings_clone.clone();
                let resolved_title = resolved_title.clone();
                let poster_url = snapshot.poster_url.clone();
                let imdb_id = snapshot.imdb_id.clone();
                let resolved_seasons = resolved_seasons.clone();
                let validated_note = validated_note.clone();
                Box::pin(async move {
                    // 0. Serialize concurrent requests per actor/owner (quota) and normalized target scope.
                    let actor_user_lock = format!("marquee:req:user:{}", principal.user_id);
                    let owner_user_lock =
                        delegated_target_uid.map(|uid| format!("marquee:req:user:{uid}"));
                    let target_lock = request_target_lock_key(media_type, tmdb_id);
                    let mut lock_refs = vec![actor_user_lock.as_str(), target_lock.as_str()];
                    if let Some(ref ol) = owner_user_lock {
                        lock_refs.push(ol.as_str());
                    }
                    marquee_db::acquire_tx_advisory_locks(tx, &lock_refs).await?;

                    // 1. Re-verify live `!user.disabled` and live permissions inside write_tx.
                    let live_principal =
                        IamService::resolve_live_principal_tx(tx, &principal).await?;
                    let can_manage = live_principal.has_permission("requests.manage");
                    if !can_manage && !live_principal.has_permission("requests.create") {
                        return Err(CoreError::Forbidden(
                            "Missing required permission 'requests.create'".to_string(),
                        ));
                    }
                    let owner_principal = if let Some(target_uid) = delegated_target_uid {
                        if !can_manage {
                            return Err(CoreError::Forbidden(
                                "Only request managers can submit requests on behalf of another user"
                                    .to_string(),
                            ));
                        }
                        let Some(target_live) =
                            IamService::load_active_principal_conn(tx, target_uid).await?
                        else {
                            return Err(CoreError::validation(
                                "Selected user does not exist or is disabled",
                                Some("on_behalf_of_user_id"),
                            ));
                        };
                        if target_live.is_effective_admin() && !live_principal.is_effective_admin()
                        {
                            return Err(CoreError::Forbidden(
                                "Only Admins can submit requests on behalf of an Admin user"
                                    .to_string(),
                            ));
                        }
                        target_live
                    } else {
                        live_principal.clone()
                    };
                    let note = if settings.allow_requester_note || can_manage {
                        validated_note
                    } else {
                        None
                    };
                    let target_library_id = if can_manage {
                        requested_target_lib
                    } else {
                        None
                    };

                    // 2. Validate quality profile access grant against live acting principal.
                    let (grants, _) =
                        resolve_principal_profile_grants_conn(tx, &live_principal, media_type)
                            .await?;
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

                    // 3. Duplicate / already-available checks (with TVDB fallback for TV/Anime).
                    let existing_media_item_id =
                        resolve_existing_media_item_id_conn(tx, media_type, tmdb_id, tvdb_id)
                            .await?;
                    ensure_no_conflict_or_already_available_tx(
                        tx,
                        media_type,
                        tmdb_id,
                        profile_id,
                        existing_media_item_id,
                        &resolved_seasons,
                        None,
                    )
                    .await?;

                    // 4. Enforce rolling-window quota atomically inside write_tx.
                    let bypass_quota = is_delegated && is_unlimited_quota(&live_principal);
                    if !bypass_quota {
                        let quota = compute_user_quota_conn(
                            tx,
                            &owner_principal,
                            &settings,
                            now_utc,
                        )
                        .await?;
                        let (bucket, cost, label) = match media_type {
                            MediaType::Movie => (
                                &quota.movie,
                                1i32.saturating_add(prequel_count_for_quota),
                                "movie",
                            ),
                            MediaType::Series | MediaType::Anime => {
                                let c = match settings.tv_quota_mode {
                                    TvQuotaMode::Series => {
                                        1i32.saturating_add(prequel_count_for_quota)
                                    }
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
                    }

                    // 5. Insert request + season rows.
                    let initial_status = if grant.auto_approve {
                        RequestStatus::Approved
                    } else {
                        RequestStatus::Pending
                    };
                    let inserted = media_requests::ActiveModel {
                        user_id: Set(owner_principal.user_id.to_string()),
                        media_type: Set(media_type.as_str().to_string()),
                        tmdb_id: Set(tmdb_id),
                        tvdb_id: Set(tvdb_id),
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
                            Some(live_principal.user_id.to_string())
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

                    // 6. Enqueue admin notification when manual approval is required.
                    if !grant.auto_approve {
                        OutboxDispatcher::enqueue_in_tx(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                dedup_key: Some(format!("request_pending:{}", inserted.id)),
                                payload: json!({
                                    "event": "request_pending",
                                    "request_id": inserted.id,
                                    "user_id": owner_principal.user_id.to_string(),
                                    "username": owner_principal.username,
                                    "media_type": media_type.as_str(),
                                    "title": format!("New Request: {resolved_title}"),
                                    "message": format!("{} requested '{}'", owner_principal.username, resolved_title),
                                }),
                            },
                        )
                        .await?;
                        let _ = crate::mobile_push::enqueue_mobile_notification_for_permission_tx(
                            tx,
                            "requests.manage",
                            &crate::mobile_push::MobileNotificationInput {
                                category: "request_pending".to_string(),
                                title: format!("New Request: {resolved_title}"),
                                body: format!("{} requested '{resolved_title}'", owner_principal.username),
                                deep_link: Some(format!("marquee://request/{}", inserted.id)),
                                metadata: crate::mobile_push::MobileNotificationMetadata {
                                    request_id: Some(inserted.id),
                                    actions: vec!["approve".to_string(), "decline".to_string()],
                                    ..Default::default()
                                },
                            },
                        )
                        .await?;
                    }

                    Ok::<_, CoreError>((
                        MediaRequestId::new(inserted.id),
                        grant.auto_approve,
                        owner_principal.user_id,
                    ))
                })
            })
            .await?;

        self.events.publish(DomainEvent::RequestCreated {
            request_id,
            user_id: actor_user_id,
        });

        // Batch-create opted-in missing prequels (best-effort lookup from local `collection_parts`
        // first; swallow Conflict if a prequel raced into already-requested/available).
        if !prequel_ids.is_empty() {
            let local_parts: std::collections::HashMap<i32, (String, Option<i32>, Option<String>)> =
                if media_type == MediaType::Movie {
                    marquee_db::entities::collection_parts::Entity::find()
                        .filter(
                            marquee_db::entities::collection_parts::Column::TmdbMovieId
                                .is_in(prequel_ids.clone()),
                        )
                        .all(self.db.read().conn())
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|p| (p.tmdb_movie_id, (p.title, p.year, p.poster_url)))
                        .collect()
                } else {
                    std::collections::HashMap::new()
                };
            for pid in prequel_ids {
                let (p_title, p_year, p_poster) = match local_parts.get(&pid) {
                    Some((t, y, p)) => (Some(t.clone()), *y, p.clone()),
                    None => (None, None, None),
                };
                let prequel_input = CreateRequestInput {
                    media_type,
                    tmdb_id: pid,
                    tvdb_id: None,
                    imdb_id: None,
                    title: p_title,
                    year: p_year,
                    poster_url: p_poster,
                    quality_profile_id: profile_id,
                    target_library_id: input.target_library_id,
                    seasons: Vec::new(),
                    all_seasons: media_type == MediaType::Anime,
                    monitor_future_seasons: false,
                    note: validated_note.clone(),
                    source,
                    also_request_prequel_tmdb_ids: Vec::new(),
                    on_behalf_of_user_id: input.on_behalf_of_user_id,
                };
                match Box::pin(self.create_request(principal, prequel_input)).await {
                    Ok(_) | Err(CoreError::Conflict(_)) => {}
                    Err(err) => {
                        tracing::debug!(
                            primary_tmdb_id = tmdb_id,
                            prequel_tmdb_id = pid,
                            error = %err,
                            "Prequel batch request skipped"
                        );
                    }
                }
            }
        }

        if auto_approve {
            return self.fulfill_approved_request(request_id).await;
        }

        self.load_request_view_by_id(request_id).await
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
            title: input_title.map(ToString::to_string),
            year: input_year,
            poster_url: sanitize_poster_url(input_poster),
            tvdb_id: input_tvdb,
            imdb_id: input_imdb.map(ToString::to_string),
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
                            snap.title = clean_opt_single_line(
                                Some(&d.title),
                                MAX_TITLE_CHARS,
                                "title",
                            )
                            .ok()
                            .flatten();
                        }
                        if snap.year.is_none() {
                            snap.year = d.year;
                        }
                        if let Some(tmdb_poster) = sanitize_poster_url(d.poster_url.as_deref()) {
                            snap.poster_url = Some(tmdb_poster);
                        }
                        if snap.imdb_id.is_none() {
                            snap.imdb_id = d
                                .imdb_id
                                .as_deref()
                                .and_then(|s| validate_optional_imdb_id(Some(s)).ok().flatten());
                        }
                    }
                }
                MediaType::Series | MediaType::Anime => {
                    if let Ok(d) = client.tv_details(tmdb_id).await {
                        if snap.title.is_none() {
                            snap.title = clean_opt_single_line(
                                Some(&d.title),
                                MAX_TITLE_CHARS,
                                "title",
                            )
                            .ok()
                            .flatten();
                        }
                        if snap.year.is_none() {
                            snap.year = d.year;
                        }
                        if let Some(tmdb_poster) = sanitize_poster_url(d.poster_url.as_deref()) {
                            snap.poster_url = Some(tmdb_poster);
                        }
                        if snap.tvdb_id.is_none() {
                            snap.tvdb_id = d.tvdb_id.filter(|&v| v > 0);
                        }
                        if snap.imdb_id.is_none() {
                            snap.imdb_id = d
                                .imdb_id
                                .as_deref()
                                .and_then(|s| validate_optional_imdb_id(Some(s)).ok().flatten());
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

        // Fall back to local catalog (TMDB ID, then TVDB ID for TV/Anime).
        if snap.title.is_none()
            || (need_seasons
                && snap.tmdb_seasons.is_empty()
                && matches!(media_type, MediaType::Series | MediaType::Anime))
        {
            let conn = self.db.read().conn();
            if let Some(mid) =
                resolve_existing_media_item_id_conn(conn, media_type, tmdb_id, snap.tvdb_id).await?
            {
                if snap.title.is_none()
                    && let Some(item) = media_items::Entity::find_by_id(mid).one(conn).await?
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
                        .filter(seasons::Column::MediaItemId.eq(mid))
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
}

//! `CreateRequest` principal resolution and request dispatch for import list syncs.
//!
//! Owns [`RequestDispatchContext`] resolving the target requester, graceful personal-list
//! degradation, per-`MediaType` profile grant caching, and `RequestService::create_request`.
//! Does *not* own provider fetching (`sync::mod`) or `AddToLibrary` (`sync::library_add`).
//! Invariant: caches profile grants per `MediaType` (at most 3 queries) and redacts error logs.

use std::collections::HashMap;

use marquee_domain::{MediaType, QualityProfileId, RequestSource};
use marquee_integrations::http::redact_secrets_in_text;

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::iam::IamService;
use crate::import_lists::ImportListService;
use crate::import_lists::resolve::ResolvedListItem;
use crate::import_lists::types::{ImportListSyncOutcome, ImportListView};
use crate::requests::CreateRequestInput;

pub(super) enum RequestPrepOutcome {
    Ready(Box<RequestDispatchContext>),
    Degraded(String),
    Fatal(String),
}

pub(super) struct RequestDispatchContext {
    principal: AuthPrincipal,
    profile_cache: HashMap<MediaType, Option<QualityProfileId>>,
}

impl RequestDispatchContext {
    pub(super) async fn prepare(
        service: &ImportListService,
        list: &ImportListView,
        is_personal: bool,
    ) -> Result<RequestPrepOutcome, CoreError> {
        let Some(uid) = list.request_user_id.or(list.owner_user_id) else {
            return Ok(RequestPrepOutcome::Fatal(
                "Import list is missing request_user_id".to_string(),
            ));
        };
        if !is_personal && list.quality_profile_id.is_none() {
            return Ok(RequestPrepOutcome::Fatal(
                "Import list is missing quality_profile_id".to_string(),
            ));
        }
        let conn = service.db.read().conn();
        let Some(principal) = IamService::load_active_principal_conn(conn, uid).await? else {
            if is_personal {
                return Ok(RequestPrepOutcome::Degraded(
                    "Auto-request skipped: owner account is disabled (synced browse-only)"
                        .to_string(),
                ));
            }
            tracing::warn!(
                import_list_id = list.id.as_i64(),
                user_id = %uid,
                "Configured request_user_id user no longer exists or is disabled"
            );
            return Ok(RequestPrepOutcome::Fatal(
                "Configured request_user_id user no longer exists or is disabled".to_string(),
            ));
        };
        if is_personal && !principal.has_permission("lists.personal") {
            return Ok(RequestPrepOutcome::Degraded(
                "Auto-request paused: 'lists.personal' permission was revoked (synced browse-only)"
                    .to_string(),
            ));
        }
        if !principal.has_permission("requests.create")
            && !principal.has_permission("requests.manage")
        {
            if is_personal {
                return Ok(RequestPrepOutcome::Degraded(
                    "Auto-request paused: 'requests.create' permission was revoked (synced browse-only)"
                        .to_string(),
                ));
            }
            let msg = "Configured request_user_id no longer holds 'requests.create' or 'requests.manage' permission".to_string();
            tracing::warn!(import_list_id = list.id.as_i64(), user_id = %uid, "{msg}");
            return Ok(RequestPrepOutcome::Fatal(msg));
        }
        Ok(RequestPrepOutcome::Ready(Box::new(Self {
            principal,
            profile_cache: HashMap::new(),
        })))
    }

    pub(super) async fn dispatch(
        &mut self,
        service: &ImportListService,
        list: &ImportListView,
        item: &ResolvedListItem,
        outcome: &mut ImportListSyncOutcome,
    ) -> bool {
        let profile_id = if let Some(pid) = list.quality_profile_id {
            pid
        } else {
            let cached = if let Some(&existing) = self.profile_cache.get(&item.media_type) {
                existing
            } else {
                let Ok((grants, _)) = crate::requests::resolve_principal_profile_grants_conn(
                    service.db.read().conn(),
                    &self.principal,
                    item.media_type,
                )
                .await
                else {
                    outcome.errors += 1;
                    return false;
                };
                let first = grants.first().map(|g| g.quality_profile_id);
                self.profile_cache.insert(item.media_type, first);
                first
            };
            let Some(pid) = cached else {
                outcome.skipped_filtered += 1;
                return false;
            };
            pid
        };

        let is_tv = matches!(item.media_type, MediaType::Series | MediaType::Anime);
        let req_input = CreateRequestInput {
            media_type: item.media_type,
            tmdb_id: item.tmdb_id,
            tvdb_id: item.tvdb_id,
            imdb_id: item.imdb_id.clone(),
            title: Some(item.title.clone()),
            year: item.year,
            poster_url: item.poster_url.clone(),
            quality_profile_id: profile_id,
            target_library_id: list.target_library_id,
            seasons: Vec::new(),
            all_seasons: is_tv,
            monitor_future_seasons: is_tv,
            note: Some(format!("Imported from list: {}", list.name)),
            source: RequestSource::ImportList,
            also_request_prequel_tmdb_ids: Vec::new(),
            on_behalf_of_user_id: None,
        };
        match service
            .requests
            .create_request(&self.principal, req_input)
            .await
        {
            Ok(_) => {
                outcome.requests_created += 1;
                true
            }
            Err(CoreError::Conflict(_)) => {
                outcome.skipped_existing += 1;
                false
            }
            Err(err) => {
                tracing::warn!(
                    import_list_id = list.id.as_i64(),
                    tmdb_id = item.tmdb_id,
                    error = %redact_secrets_in_text(&err.to_string()),
                    "Failed creating request from import list item"
                );
                outcome.errors += 1;
                false
            }
        }
    }
}

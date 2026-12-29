//! Arr v3 route table, case-insensitive URI normalization, and router constructors.
//!
//! Owns `ArrVersionInfo`, `api_version_info`, `normalize_arr_uri`, `core_v3_routes`, `router`,
//! and `library_scoped_router`. Does *not* own authentication (`auth.rs`) or handlers.
//! Invariants: query strings (case-sensitive search terms, IMDb IDs, API keys) are preserved
//! verbatim during URI normalization.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::Request,
    http::{StatusCode, Uri},
    middleware,
    response::IntoResponse,
    routing::{delete, get, post, put},
};
use serde::Serialize;
use serde_json::{Value, json};
use tower::ServiceExt;

use marquee_core::AppRuntime;

use crate::auth::{
    ArrAuthState, FailedCredentialLimiter, arr_v3_auth_middleware, fixed_scope_middleware,
    path_library_scope_middleware,
};
use crate::extractors::ArrScope;
use crate::{activity, integrations, media, quality, system};

#[derive(Debug, Serialize)]
pub struct ArrVersionInfo {
    pub current: &'static str,
    pub deprecated: Vec<&'static str>,
}

/// Standard Radarr/Sonarr `/api` version discovery payload.
pub async fn api_version_info() -> Json<ArrVersionInfo> {
    Json(ArrVersionInfo {
        current: "v3",
        deprecated: Vec::new(),
    })
}

/// Standard Radarr/Sonarr `/ping` liveness probe payload.
pub async fn arr_ping() -> Json<Value> {
    Json(json!({ "status": "OK" }))
}

async fn arr_v3_not_found() -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "message": "NotFound" })),
    )
}

/// Normalize Arr v3 request paths to match ASP.NET Core Radarr/Sonarr routing semantics:
/// ASCII case-insensitive, collapsed repeated slashes, and optional trailing slash ignored.
fn normalize_arr_uri(uri: &Uri) -> Option<Uri> {
    let raw_path = uri.path();
    let mut normalized = String::with_capacity(raw_path.len());
    let mut prev_slash = false;
    for ch in raw_path.chars() {
        if ch == '/' {
            if !prev_slash {
                normalized.push('/');
                prev_slash = true;
            }
        } else {
            normalized.push(ch.to_ascii_lowercase());
            prev_slash = false;
        }
    }
    if normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    if normalized == raw_path {
        return None;
    }
    let path_and_query = match uri.query() {
        Some(q) => format!("{normalized}?{q}"),
        None => normalized,
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path_and_query.parse().ok()?);
    Uri::from_parts(parts).ok()
}

fn core_v3_routes_inner() -> Router<Arc<AppRuntime>> {
    Router::new()
        .route("/system/status", get(system::system_status))
        .route("/system/task", get(system::list_tasks))
        .route("/system/task/{id}", get(system::get_task))
        .route("/system/backup", get(system::list_backups))
        .route("/log", get(system::list_logs))
        .route("/log/file", get(system::list_log_files))
        .route("/log/file/{filename}", get(system::get_log_file))
        .route("/update", get(system::list_updates))
        .route("/filesystem", get(system::browse_filesystem))
        .route("/filesystem/type", get(system::filesystem_type))
        .route("/health", get(system::list_health))
        .route("/diskspace", get(system::list_diskspace))
        .route("/tag", get(system::list_tags).post(system::create_tag))
        .route("/tag/detail", get(system::list_tag_details))
        .route(
            "/tag/{id}",
            get(system::get_tag)
                .put(system::update_tag)
                .delete(system::delete_tag),
        )
        .route(
            "/rootfolder",
            get(system::list_root_folders).post(system::create_root_folder),
        )
        .route(
            "/rootfolder/{id}",
            get(system::get_root_folder).delete(system::delete_root_folder),
        )
        .route("/language", get(system::list_languages))
        .route("/language/{id}", get(system::get_language))
        .route("/languageprofile", get(system::list_language_profiles))
        .route("/languageprofile/{id}", get(system::get_language_profile))
        .route(
            "/exclusions",
            get(system::list_import_exclusions).post(system::create_import_exclusion),
        )
        .route("/exclusions/paged", get(system::list_import_exclusions_paged))
        .route(
            "/exclusions/{id}",
            get(system::get_import_exclusion).delete(system::delete_import_exclusion),
        )
        .route(
            "/importlistexclusion",
            get(system::list_import_exclusions).post(system::create_import_exclusion),
        )
        .route(
            "/importlistexclusion/paged",
            get(system::list_import_exclusions_paged),
        )
        .route(
            "/importlistexclusion/{id}",
            get(system::get_import_exclusion).delete(system::delete_import_exclusion),
        )
        .route(
            "/config/naming",
            get(system::get_naming_config).put(system::update_naming_config),
        )
        .route(
            "/config/naming/{id}",
            get(system::get_naming_config_by_id).put(system::update_naming_config_by_id),
        )
        .route(
            "/config/mediamanagement",
            get(system::get_media_management_config).put(system::update_media_management_config),
        )
        .route(
            "/config/mediamanagement/{id}",
            get(system::get_media_management_config_by_id)
                .put(system::update_media_management_config_by_id),
        )
        .route("/parse", get(system::parse_release))
        .route("/customformat/schema", get(quality::custom_format_schema))
        .route(
            "/customformat",
            get(quality::list_custom_formats).post(quality::create_custom_format),
        )
        .route(
            "/customformat/{id}",
            get(quality::get_custom_format)
                .put(quality::update_custom_format)
                .delete(quality::delete_custom_format),
        )
        .route(
            "/qualityprofile/schema",
            get(quality::quality_profile_schema),
        )
        .route(
            "/qualityprofile",
            get(quality::list_quality_profiles).post(quality::create_quality_profile),
        )
        .route(
            "/qualityprofile/{id}",
            get(quality::get_quality_profile)
                .put(quality::update_quality_profile)
                .delete(quality::delete_quality_profile),
        )
        .route("/profile", get(quality::list_quality_profiles))
        .route("/profile/{id}", get(quality::get_quality_profile))
        .route(
            "/qualitydefinition",
            get(quality::list_quality_definitions).put(quality::bulk_update_quality_definitions),
        )
        .route(
            "/qualitydefinition/update",
            put(quality::bulk_update_quality_definitions),
        )
        .route(
            "/qualitydefinition/{id}",
            get(quality::get_quality_definition).put(quality::update_quality_definition),
        )
        .route(
            "/delayprofile",
            get(quality::list_delay_profiles).post(quality::create_delay_profile),
        )
        .route(
            "/delayprofile/{id}",
            get(quality::get_delay_profile)
                .put(quality::update_delay_profile)
                .delete(quality::delete_delay_profile),
        )
        .route(
            "/releaseprofile",
            get(quality::list_release_profiles).post(quality::create_release_profile),
        )
        .route(
            "/releaseprofile/{id}",
            get(quality::get_release_profile)
                .put(quality::update_release_profile)
                .delete(quality::delete_release_profile),
        )
        .route("/movie/lookup", get(media::lookup_movies))
        .route("/movie/lookup/tmdb", get(media::lookup_movie_by_tmdb))
        .route("/movie/lookup/imdb", get(media::lookup_movie_by_imdb))
        .route(
            "/movie",
            get(media::list_movies)
                .post(media::add_movie)
                .put(media::update_movie_from_body),
        )
        .route(
            "/movie/editor",
            put(media::bulk_edit_movies).delete(media::bulk_delete_movies),
        )
        .route(
            "/movie/{id}",
            get(media::get_movie)
                .put(media::update_movie_by_path)
                .delete(media::delete_movie),
        )
        .route("/moviefile", get(media::list_movie_files))
        .route("/moviefile/bulk", delete(media::bulk_delete_movie_files))
        .route(
            "/moviefile/{id}",
            get(media::get_movie_file).delete(media::delete_movie_file),
        )
        .route("/credit", get(media::list_credits))
        .route("/extrafile", get(media::list_extra_files))
        .route("/series/lookup", get(media::lookup_series))
        .route(
            "/series",
            get(media::list_series)
                .post(media::add_series)
                .put(media::update_series_from_body),
        )
        .route(
            "/series/editor",
            put(media::bulk_edit_series).delete(media::bulk_delete_series),
        )
        .route(
            "/series/{id}",
            get(media::get_series)
                .put(media::update_series_by_path)
                .delete(media::delete_series),
        )
        .route("/episode", get(media::list_episodes))
        .route("/episode/monitor", put(media::monitor_episodes))
        .route(
            "/episode/{id}",
            get(media::get_episode).put(media::update_episode),
        )
        .route("/episodefile", get(media::list_episode_files))
        .route("/episodefile/bulk", delete(media::bulk_delete_episode_files))
        .route(
            "/episodefile/{id}",
            get(media::get_episode_file).delete(media::delete_episode_file),
        )
        .route(
            "/mediacover/collection/{id}/{filename}",
            get(media::get_collection_mediacover),
        )
        .route("/mediacover/{id}/{filename}", get(media::get_mediacover))
        .route(
            "/mediacoverproxy/{token}/{filename}",
            get(media::get_mediacover_proxy),
        )
        .route(
            "/command",
            get(activity::list_commands).post(activity::run_command),
        )
        .route(
            "/command/{id}",
            get(activity::get_command).delete(activity::cancel_command),
        )
        .route("/queue", get(activity::list_queue))
        .route("/queue/bulk", delete(activity::delete_queue_bulk))
        .route("/queue/grab/bulk", post(activity::grab_queue_bulk))
        .route("/queue/grab/{id}", post(activity::grab_queue_item))
        .route("/queue/details", get(activity::queue_details))
        .route("/queue/status", get(activity::queue_status))
        .route("/queue/{id}", delete(activity::delete_queue_item))
        .route("/blocklist", get(activity::list_blocklist))
        .route("/blocklist/bulk", delete(activity::delete_blocklist_bulk))
        .route("/blocklist/{id}", delete(activity::delete_blocklist_item))
        .route(
            "/release",
            get(activity::list_releases).post(activity::grab_release),
        )
        .route("/release/push", post(activity::push_release))
        .route("/calendar", get(activity::list_calendar))
        .route("/history", get(activity::list_history))
        .route("/history/since", get(activity::list_history_since))
        .route("/history/movie", get(activity::list_history_movie))
        .route("/history/series", get(activity::list_history_series))
        .route("/history/failed/{id}", post(activity::mark_history_failed))
        .route(
            "/manualimport",
            get(activity::manual_import_scan).post(activity::manual_import_execute),
        )
        .route("/rename", get(activity::rename_preview))
        .route("/wanted/missing", get(activity::list_wanted_missing))
        .route("/wanted/cutoff", get(activity::list_wanted_cutoff))
        .route("/indexer/schema", get(integrations::indexer_schema))
        .route("/indexer/status", get(integrations::list_indexer_statuses))
        .route("/indexerflag", get(integrations::list_indexer_flags))
        .route("/indexer/test", post(integrations::test_indexer))
        .route(
            "/indexer",
            get(integrations::list_indexers).post(integrations::create_indexer),
        )
        .route(
            "/indexer/{id}",
            get(integrations::get_indexer)
                .put(integrations::update_indexer)
                .delete(integrations::delete_indexer),
        )
        .route(
            "/downloadclient/schema",
            get(integrations::download_client_schema),
        )
        .route(
            "/downloadclient/test",
            post(integrations::test_download_client),
        )
        .route(
            "/downloadclient",
            get(integrations::list_download_clients).post(integrations::create_download_client),
        )
        .route(
            "/downloadclient/{id}",
            get(integrations::get_download_client)
                .put(integrations::update_download_client)
                .delete(integrations::delete_download_client),
        )
        .route(
            "/remotepathmapping",
            get(integrations::list_remote_path_mappings)
                .post(integrations::create_remote_path_mapping),
        )
        .route(
            "/remotepathmapping/{id}",
            put(integrations::update_remote_path_mapping)
                .delete(integrations::delete_remote_path_mapping),
        )
        .route(
            "/notification/schema",
            get(integrations::notification_schema),
        )
        .route("/notification/test", post(integrations::test_notification))
        .route(
            "/notification",
            get(integrations::list_notifications).post(integrations::create_notification),
        )
        .route(
            "/notification/{id}",
            get(integrations::get_notification)
                .put(integrations::update_notification)
                .delete(integrations::delete_notification),
        )
        .route(
            "/collection",
            get(integrations::list_collections).put(integrations::bulk_update_collections),
        )
        .route(
            "/collection/{id}",
            get(integrations::get_collection).put(integrations::update_collection),
        )
}

fn core_v3_routes(runtime: Arc<AppRuntime>) -> Router<Arc<AppRuntime>> {
    let normalized_inner: Router = core_v3_routes_inner()
        .fallback(arr_v3_not_found)
        .with_state(runtime);

    core_v3_routes_inner().fallback(move |mut req: Request| {
        let inner = normalized_inner.clone();
        async move {
            if let Some(normalized) = normalize_arr_uri(req.uri()) {
                *req.uri_mut() = normalized;
                match inner.oneshot(req).await {
                    Ok(resp) => resp,
                    Err(infallible) => match infallible {},
                }
            } else {
                arr_v3_not_found().await.into_response()
            }
        }
    })
}

/// Fixed-scope Arr v3 router for `/api/v3`, `/radarr/api/v3`, and `/sonarr/api/v3`.
pub fn router(scope: ArrScope, runtime: Arc<AppRuntime>) -> Router<Arc<AppRuntime>> {
    router_with_limiter(scope, runtime, None)
}

/// Fixed-scope Arr v3 router wired with an instance-owned failed-credential rate limiter.
pub fn router_with_limiter(
    scope: ArrScope,
    runtime: Arc<AppRuntime>,
    failure_limiter: Option<Arc<dyn FailedCredentialLimiter>>,
) -> Router<Arc<AppRuntime>> {
    let auth_state = ArrAuthState {
        runtime: runtime.clone(),
        failure_limiter,
    };
    core_v3_routes(runtime)
        .layer(middleware::from_fn_with_state(scope, fixed_scope_middleware))
        .layer(middleware::from_fn_with_state(
            auth_state,
            arr_v3_auth_middleware,
        ))
}

/// Library-scoped Arr v3 router meant to be nested at `/arr/library/{library_id}/api/v3`.
pub fn library_scoped_router(runtime: Arc<AppRuntime>) -> Router<Arc<AppRuntime>> {
    library_scoped_router_with_limiter(runtime, None)
}

/// Library-scoped Arr v3 router wired with an instance-owned failed-credential rate limiter.
pub fn library_scoped_router_with_limiter(
    runtime: Arc<AppRuntime>,
    failure_limiter: Option<Arc<dyn FailedCredentialLimiter>>,
) -> Router<Arc<AppRuntime>> {
    let auth_state = ArrAuthState {
        runtime: runtime.clone(),
        failure_limiter,
    };
    core_v3_routes(runtime.clone())
        .layer(middleware::from_fn_with_state(
            runtime,
            path_library_scope_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            auth_state,
            arr_v3_auth_middleware,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_arr_uri_handles_camel_case_slashes_and_preserves_query() {
        let u: Uri = "/qualityProfile".parse().unwrap();
        assert_eq!(normalize_arr_uri(&u).unwrap(), "/qualityprofile");

        let u: Uri = "/qualityProfile/42/?apikey=AbCdEf&term=TT12345"
            .parse()
            .unwrap();
        assert_eq!(
            normalize_arr_uri(&u).unwrap(),
            "/qualityprofile/42?apikey=AbCdEf&term=TT12345"
        );

        let u: Uri = "//rootFolder/".parse().unwrap();
        assert_eq!(normalize_arr_uri(&u).unwrap(), "/rootfolder");

        let canonical: Uri = "/qualityprofile/42?apikey=AbCdEf".parse().unwrap();
        assert!(normalize_arr_uri(&canonical).is_none());
    }
}

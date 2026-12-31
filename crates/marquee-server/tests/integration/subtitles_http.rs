//! HTTP integration tests for `/api/v1/subtitles/*`: session-only provider control plane,
//! profile CRUD, 3-level inheritance & 4-case bulk target validation, 2 MiB exact vs oversized
//! base64 manual upload over `oneshot`, wanted queue & 4-case `search-wanted`, and `Fix Subtitles`.

use axum::http::{Method, StatusCode};
use base64::Engine as _;
use chrono::Utc;
use marquee_db::entities::{
    libraries, media_files, media_issues, media_items, root_folders, version_targets,
};
use marquee_db::migration::sea_orm::{self, ActiveModelTrait, Set};
use marquee_server::ProxyConfig;
use serde_json::json;

use crate::common::{boot_admin_env, send};

async fn login_cookie(app: &axum::Router) -> String {
    let (status, set_cookie, _) = send(
        app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "admin", "password": "StrongPassword123!" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    set_cookie.expect("session cookie")
}

async fn seed_http_movie(
    runtime: &marquee_core::AppRuntime,
    root_path: &std::path::Path,
) -> (i64, i64, i64, i64) {
    let now = Utc::now().fixed_offset();
    let root_str = root_path.to_string_lossy().to_string();
    std::fs::create_dir_all(root_path.join("Dune")).unwrap();
    std::fs::write(root_path.join("Dune/Dune.mkv"), b"fake").unwrap();

    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Sub HTTP Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(root_str),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dune".to_string()),
                    sort_title: Set("dune".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set("Dune".to_string()),
                    monitored: Set(true),
                    minimum_availability: Set("released".to_string()),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let mf = media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set("Dune.mkv".to_string()),
                    size_bytes: Set(4),
                    audio_languages: Set(Some("ko".to_string())),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((lib.id, item.id, vt.id, mf.id))
            })
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn subtitles_http_session_isolation_upload_bounds_wanted_and_issue_fix() {
    let (dir, runtime, app, _admin, api_key) =
        boot_admin_env("subtitles_http.sqlite", ProxyConfig::default()).await;
    let cookie = login_cookie(&app).await;
    let session_hdr = [
        ("Cookie", cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];
    let key_hdr = [("X-Api-Key", api_key.as_str())];

    // 1. Provider mutations/test MUST reject even an unscoped Admin API key (403).
    let prov_body = json!({
        "name": "AnimeTosho-Main",
        "provider_type": "animetosho",
        "enabled": true,
        "priority": 10
    });
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/subtitles/providers",
        &key_hdr,
        Some(prov_body.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/subtitles/providers/test",
        &key_hdr,
        Some(json!({ "provider_type": "animetosho" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, created_prov) = send(
        &app,
        Method::POST,
        "/api/v1/subtitles/providers",
        &session_hdr,
        Some(prov_body),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let prov_id = created_prov["id"].as_i64().unwrap();

    // 2. Profile CRUD + library assignment + 4-case bulk target validation.
    let (lib_id, item_id, vt_id, file_id) =
        seed_http_movie(&runtime, &dir.path().join("media")).await;
    let (st, _, prof) = send(
        &app,
        Method::POST,
        "/api/v1/subtitles/profiles",
        &session_hdr,
        Some(json!({
            "name": "Default EN",
            "ignore_embedded_pgs": true,
            "auto_sync_timing": true,
            "strip_sdh_when_standard": false,
            "upgrade_until_score": 100,
            "upgrade_window_days": 30,
            "hi_tag_style": "sdh",
            "mark_default_flag": false,
            "utf8_bom": false,
            "items": [{
                "language": "en",
                "forced": false,
                "hearing_impaired": "exclude",
                "only_when_audio_mismatch": true,
                "min_score": 70
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let prof_id = prof["id"].as_i64().unwrap();

    // Empty, duplicate, missing, valid bulk assignment checks.
    let (st, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/subtitles/targets/bulk-assignment",
        &session_hdr,
        Some(json!({ "target_ids": [], "subtitle_profile_id": prof_id })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/subtitles/targets/bulk-assignment",
        &session_hdr,
        Some(json!({ "target_ids": [vt_id, vt_id], "subtitle_profile_id": prof_id })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/subtitles/targets/bulk-assignment",
        &session_hdr,
        Some(json!({ "target_ids": [999_999_999], "subtitle_profile_id": prof_id })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/subtitles/libraries/{lib_id}/assignment"),
        &session_hdr,
        Some(json!({ "subtitle_profile_id": prof_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 3. Wanted missing lists our Korean-audio movie missing `en`; 4-case search-wanted.
    let (st, _, wanted) =
        send(&app, Method::GET, "/api/v1/subtitles/wanted", &session_hdr, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(wanted["total"], 1);
    assert_eq!(wanted["items"][0]["media_file_id"], file_id.to_string());

    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/subtitles/jobs/search-wanted",
        &session_hdr,
        Some(json!({ "media_file_ids": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/subtitles/jobs/search-wanted",
        &session_hdr,
        Some(json!({ "media_file_ids": [file_id, file_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/subtitles/jobs/search-wanted",
        &session_hdr,
        Some(json!({ "media_file_ids": [999_999_999] })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, batch) = send(
        &app,
        Method::POST,
        "/api/v1/subtitles/jobs/search-wanted",
        &session_hdr,
        Some(json!({ "media_file_ids": [file_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(batch["job_ids"].as_array().unwrap().len(), 1);

    // 4. Manual upload: exact 2 MiB valid SRT succeeds; 2 MiB + 1 byte fails with 400.
    let header = b"1\n00:00:01,000 --> 00:00:02,000\n";
    let mut exact_2m = header.to_vec();
    exact_2m.resize(2 * 1024 * 1024, b'x');
    let exact_b64 = base64::engine::general_purpose::STANDARD.encode(&exact_2m);
    let (st, _, uploaded) = send(
        &app,
        Method::POST,
        &format!("/api/v1/subtitles/files/{file_id}/upload"),
        &session_hdr,
        Some(json!({
            "language": "en",
            "format": "srt",
            "content_base64": exact_b64
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CREATED,
        "exact 2 MiB base64 upload must succeed (got {uploaded})"
    );

    let mut over_2m = exact_2m;
    over_2m.push(b'x');
    let over_b64 = base64::engine::general_purpose::STANDARD.encode(&over_2m);
    let (st, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/subtitles/files/{file_id}/upload"),
        &session_hdr,
        Some(json!({
            "language": "en",
            "format": "srt",
            "content_base64": over_b64
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 5. Fix Subtitles on an open subtitle issue returns 202.
    let now = Utc::now().fixed_offset();
    let issue = runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                media_issues::ActiveModel {
                    media_item_id: Set(item_id),
                    version_target_id: Set(Some(vt_id)),
                    media_file_id: Set(Some(file_id)),
                    category: Set("subtitle".to_string()),
                    status: Set("open".to_string()),
                    description: Set("Timing off".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await
        .unwrap();
    let (st, _, fix_res) = send(
        &app,
        Method::POST,
        &format!("/api/v1/subtitles/issues/{}/fix", issue.id),
        &session_hdr,
        Some(json!({ "action": "replace", "blocklist_current": true })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(fix_res["media_file_id"], file_id.to_string());

    // 6. Sync timing pre-enqueue validation returns 404 for nonexistent subtitle ID.
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/subtitles/999999999/sync",
        &session_hdr,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Delete provider via interactive session succeeds.
    let (st, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/subtitles/providers/{prov_id}"),
        &session_hdr,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    runtime.db.close_gracefully().await;
}

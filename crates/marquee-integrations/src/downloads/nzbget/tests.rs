//! Unit and wiremock tests for the NZBGet JSON-RPC download client adapter.
//!
//! Covers status mapping, failure reason formatting, `UsenetPriority::Paused` handling,
//! array schema validation, and targeted history lookups beyond the 150-entry window.
//! Does *not* test CDH orchestration (`marquee-core`).

use super::*;
use marquee_domain::DownloadClientOptions;
use wiremock::matchers::{body_json, body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn maps_nzbget_post_processing_statuses() {
    assert_eq!(map_nzbget_group_status("UNPACKING").0, "unpacking");
    assert_eq!(map_nzbget_group_status("VERIFYING_SOURCES").0, "verifying");
    assert_eq!(map_nzbget_group_status("REPAIRING").0, "repairing");
    assert_eq!(map_nzbget_group_status("MOVING").0, "moving");
    assert_eq!(map_nzbget_group_status("PP_QUEUED").0, "unpacking");
    assert_eq!(map_nzbget_group_status("DOWNLOADING").0, "downloading");
}

#[test]
fn formats_human_readable_nzbget_failure_reasons() {
    let health_fail = NzbgetHistoryEntry {
        status: "FAILURE/HEALTH".into(),
        health: Some(824),
        delete_status: "HEALTH".into(),
        ..Default::default()
    };
    assert!(format_nzbget_failure_reason(&health_fail, "FAILURE/HEALTH").contains("82.4%"));

    let pw_fail = NzbgetHistoryEntry {
        status: "FAILURE/UNPACK".into(),
        unpack_status: "PASSWORD".into(),
        ..Default::default()
    };
    assert!(
        format_nzbget_failure_reason(&pw_fail, "FAILURE/UNPACK").contains("password-protected")
    );

    let par_fail = NzbgetHistoryEntry {
        status: "FAILURE/PAR".into(),
        par_status: "FAILURE".into(),
        health: Some(910),
        ..Default::default()
    };
    assert!(format_nzbget_failure_reason(&par_fail, "FAILURE/PAR").contains("PAR2 repair failed"));
}

#[test]
fn maps_nzbget_history_statuses_and_deleted_variants() {
    assert_eq!(map_nzbget_history_status("SUCCESS/ALL"), Some("completed"));
    assert_eq!(
        map_nzbget_history_status("SUCCESS/UNPACK"),
        Some("completed")
    );
    assert_eq!(map_nzbget_history_status("SUCCESS/PAR"), Some("completed"));
    assert_eq!(map_nzbget_history_status("DELETED/FETCH"), Some("failed"));
    assert_eq!(map_nzbget_history_status("DELETED/DUPE"), Some("failed"));
    assert_eq!(map_nzbget_history_status("DELETED/MANUAL"), None);

    for warn in [
        "WARNING/DAMAGED",
        "WARNING/HEALTH",
        "WARNING/REPAIRABLE",
        "WARNING/PASSWORD",
        "WARNING/SPACE",
        "WARNING/UNPACK",
    ] {
        assert_eq!(
            map_nzbget_history_status(warn),
            Some("failed"),
            "expected {warn} to map to failed"
        );
    }
    assert_eq!(map_nzbget_history_status("WARNING/SCRIPT"), Some("completed"));
    let (_, warn_script_item) = parse_nzbget_history_entry(
        NzbgetHistoryEntry {
            nzb_id: 77,
            name: "Show.S01E01".into(),
            category: "tv".into(),
            status: "WARNING/SCRIPT".into(),
            file_size_mb: 100,
            final_dir: "/downloads/Show.S01E01".into(),
            ..Default::default()
        },
        "1",
        "NZBGet",
    )
    .unwrap();
    assert_eq!(warn_script_item.status, "completed");
    assert_eq!(
        warn_script_item.status_detail.as_deref(),
        Some("WARNING/SCRIPT")
    );
    assert!(warn_script_item.error_message.is_none());
    assert_eq!(warn_script_item.progress_pct, 100.0);
    assert_eq!(map_nzbget_history_status("FAILURE/HEALTH"), Some("failed"));
    assert_eq!(map_nzbget_history_status("FAILURE/UNPACK"), Some("failed"));
}

#[tokio::test]
async fn fetch_history_by_ids_finds_entries_beyond_150_cap() {
    let mut entries = Vec::with_capacity(210);
    for i in 1..=210_i64 {
        entries.push(json!({
            "NZBID": i,
            "Name": format!("Release.{i}"),
            "Category": "movies",
            "Status": "SUCCESS/ALL",
            "FileSizeMB": 100,
            "FinalDir": format!("/downloads/Release.{i}")
        }));
    }

    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/jsonrpc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "1.1",
            "result": entries,
            "error": null
        })))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Nzbget,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let found = fetch_history_by_ids(
        &http,
        &conn,
        &HttpResilience::new(),
        "1",
        "NZBGet",
        &["205".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].external_id, "205");
    assert_eq!(found[0].status, "completed");
    assert_eq!(
        found[0].remote_output_path.as_deref(),
        Some("/downloads/Release.205")
    );
}

#[tokio::test]
async fn add_download_sends_configured_priority_and_paused_flag() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/jsonrpc"))
        .and(body_json(json!({
            "version": "1.1",
            "method": "append",
            "params": [
                "Show.S01E01.nzb",
                "https://idx.example/get/1",
                "tv",
                50,
                false,
                true,
                "",
                0,
                "FORCE",
                []
            ]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "1.1",
            "result": 42,
            "error": null
        })))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Nzbget,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let id = add_download(
        &http,
        &conn,
        &AddDownloadRequest {
            download_url: "https://idx.example/get/1".to_string(),
            title: "Show.S01E01".to_string(),
            category: "tv".to_string(),
            paused: true,
            options: DownloadClientOptions {
                usenet_recent_priority: UsenetPriority::High,
                usenet_older_priority: UsenetPriority::Low,
                ..Default::default()
            },
            is_recent: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(id.as_deref(), Some("42"));

    let (p, paused) = resolve_nzbget_priority_and_paused(&AddDownloadRequest {
        options: DownloadClientOptions {
            usenet_recent_priority: UsenetPriority::Paused,
            ..Default::default()
        },
        is_recent: Some(true),
        ..Default::default()
    });
    assert_eq!((p, paused), (0, true));
}

#[tokio::test]
async fn fetch_queue_bails_when_listgroups_is_not_array() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/jsonrpc"))
        .and(body_string_contains("\"listgroups\""))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "1.1",
            "result": { "unexpected": true },
            "error": null
        })))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/jsonrpc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "1.1",
            "result": [],
            "error": null
        })))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Nzbget,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    assert!(
        fetch_queue(&http, &conn, &HttpResilience::new(), "1", "NZBGet")
            .await
            .is_err()
    );
}

#[test]
fn nzbget_group_status_maps_fetching_to_queued() {
    assert_eq!(
        map_nzbget_group_status("FETCHING"),
        ("queued", Some("Fetching NZB"))
    );
    assert_eq!(map_nzbget_group_status("DOWNLOADING"), ("downloading", None));
}

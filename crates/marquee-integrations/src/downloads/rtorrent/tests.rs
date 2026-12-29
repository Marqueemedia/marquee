//! Unit tests for the rTorrent XML-RPC adapter and parser.
//!
//! Covers stopped multi-file `d.is_multi_file` path resolution, local storage error reporting on
//! completed torrents, inline category command-injection guards, and XML-RPC fault/depth parsing.

use super::xmlrpc::{XmlVal, parse_xmlrpc_response};
use super::*;

#[test]
fn ignores_tracker_warnings_but_surfaces_local_storage_errors_on_completed_stopped() {
    assert!(!is_fatal_rtorrent_message(
        "Tracker: [v4 : network error: ETIMEDOUT | v6 : network error: ENETUNREACH]",
        true,
        true
    ));
    assert!(is_fatal_rtorrent_message(
        "Storage error: [No space left on device]",
        false,
        false
    ));
    assert!(is_fatal_rtorrent_message(
        "Storage error: [File missing]",
        true,
        false
    ));
    assert!(is_fatal_rtorrent_message(
        "Tracker: [Unregistered torrent]",
        false,
        true
    ));
    assert!(!is_fatal_rtorrent_message(
        "Tracker: [Unregistered torrent]",
        true,
        true
    ));
}

#[test]
fn rejects_inline_command_injection_categories() {
    assert!(validate_inline_category("movies-4k").is_ok());
    assert!(validate_inline_category("movies,execute2={id}").is_err());
    assert!(validate_inline_category("$execute2=rm").is_err());
    assert!(validate_inline_category("movies;reboot").is_err());
    assert!(validate_inline_category("two words").is_err());
}

#[test]
fn parses_nested_multicall_empty_tags_and_fault_code() {
    let cdata_and_empty = r#"<methodResponse><params><param><value><array><data>
        <value><string><![CDATA[Movie & Bonus]]></string></value>
        <value><array/></value>
        <value><ex:nil/></value>
        <value><base64/></value>
    </data></array></value></param></params></methodResponse>"#;
    let parsed = parse_xmlrpc_response(cdata_and_empty)
        .expect("parses cleanly")
        .expect("not fault");
    let XmlVal::Array(items) = parsed else {
        panic!("expected array");
    };
    assert_eq!(items[0].as_str(), "Movie & Bonus");
    assert!(matches!(items[1], XmlVal::Array(ref v) if v.is_empty()));
    assert_eq!(items[2], XmlVal::Nil);
    assert_eq!(items[3].as_str(), "");

    let fault_code_only = r#"<methodResponse><fault><value><struct>
        <member><name>faultCode</name><value><int>-501</int></value></member>
        <member><name>faultString</name><value><string></string></value></member>
    </struct></value></fault></methodResponse>"#;
    let fault = parse_xmlrpc_response(fault_code_only)
        .expect("parses cleanly")
        .expect_err("expected fault");
    assert_eq!(fault, "faultCode -501");

    let nested_arrays = format!(
        "<methodResponse><params><param><value>{}{}</value></param></params></methodResponse>",
        "<array>".repeat(100),
        "</array>".repeat(100)
    );
    assert!(parse_xmlrpc_response(&nested_arrays).is_err());
}

#[test]
fn resolve_output_path_handles_stopped_multi_file_without_double_nesting() {
    assert_eq!(
        resolve_output_path("/downloads/Movie.2025", "/downloads", "Other", true).as_deref(),
        Some("/downloads/Movie.2025")
    );
    // Stopped multi-file torrent: `d.base_path` is empty, `d.directory` already includes folder.
    assert_eq!(
        resolve_output_path("", "/downloads/Movie.2025", "Movie.2025", true).as_deref(),
        Some("/downloads/Movie.2025")
    );
    // Stopped single-file torrent: `d.directory` is parent folder, join safe name.
    assert_eq!(
        resolve_output_path("", "/downloads/", "Movie.2025.mkv", false).as_deref(),
        Some("/downloads/Movie.2025.mkv")
    );
    assert_eq!(resolve_output_path("", "/downloads", "../escape", false), None);
    assert_eq!(resolve_output_path("", "/downloads", "bad\0name", false), None);
    assert_eq!(resolve_output_path("", "", "Movie.2025", false), None);
}

#[tokio::test]
async fn fetch_queue_populates_seed_time_secs_and_uses_is_multi_file() {
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let finished_ts = now_unix - 3600;

    let xml_body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<methodResponse><params><param><value><array><data>
  <value><array><data>
    <value><string>AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA</string></value>
    <value><string>Stopped.Multi.2025</string></value>
    <value><string>movies</string></value>
    <value><i8>1000</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>1250</i8></value>
    <value><i8>1</i8></value>
    <value><i8>0</i8></value>
    <value><string>/downloads/Stopped.Multi.2025</string></value>
    <value><string /></value>
    <value><string /></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>5</i8></value>
    <value><i8>{finished_ts}</i8></value>
    <value><i8>1</i8></value>
  </data></array></value>
</data></array></value></param></params></methodResponse>"#
    );

    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/RPC2"))
        .and(body_string_contains("d.is_multi_file="))
        .respond_with(ResponseTemplate::new(200).set_body_string(xml_body))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Rtorrent,
        base_url: format!("{}/RPC2", srv.uri()),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resilience = HttpResilience::new();
    let items = fetch_queue(&http, &conn, &resilience, "1", "rTorrent")
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].remote_output_path.as_deref(),
        Some("/downloads/Stopped.Multi.2025")
    );
    let seed_secs = items[0].seed_time_secs.expect("seed_time_secs populated");
    assert!((3595..=3610).contains(&seed_secs), "got {seed_secs}");
}

#[tokio::test]
async fn rtorrent_seeding_surfaces_fatal_tracker_error_without_marking_failed() {
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    let queue_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<methodResponse><params><param><value><array><data>
  <value><array><data>
    <value><string>BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB</string></value>
    <value><string>Trumped.rTorrent.2026</string></value>
    <value><string>movies</string></value>
    <value><i8>1000</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>500</i8></value>
    <value><i8>1</i8></value>
    <value><i8>1</i8></value>
    <value><string>/downloads</string></value>
    <value><string>/downloads/Trumped.rTorrent.2026</string></value>
    <value><string>Tracker: [Torrent has been trumped]</string></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>1</i8></value>
  </data></array></value>
</data></array></value></param></params></methodResponse>"#;
    let msg_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<methodResponse><params><param><value><string>Tracker: [Torrent has been trumped]</string></value></param></params></methodResponse>"#;

    let trackers_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<methodResponse><params><param><value><array><data>
  <value><array><data>
    <value><i8>1</i8></value>
    <value><i8>3</i8></value>
    <value><i8>0</i8></value>
  </data></array></value>
</data></array></value></param></params></methodResponse>"#;

    Mock::given(method("POST"))
        .and(path("/RPC2"))
        .and(body_string_contains("d.multicall2"))
        .respond_with(ResponseTemplate::new(200).set_body_string(queue_xml))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/RPC2"))
        .and(body_string_contains("d.message"))
        .respond_with(ResponseTemplate::new(200).set_body_string(msg_xml))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/RPC2"))
        .and(body_string_contains("t.multicall"))
        .respond_with(ResponseTemplate::new(200).set_body_string(trackers_xml))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Rtorrent,
        base_url: format!("{}/RPC2", srv.uri()),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resilience = HttpResilience::new();
    let items = fetch_queue(&http, &conn, &resilience, "1", "rTorrent")
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].status, "seeding");
    assert_eq!(items[0].error_message, None);
    // Queue fetch defers multi-tracker verification to fetch_fatal_tracker_error.
    assert_eq!(items[0].fatal_tracker_error, None);
    assert_eq!(
        fetch_fatal_tracker_error(
            &http,
            &conn,
            &resilience,
            "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"
        )
        .await
        .unwrap()
        .as_deref(),
        Some("Tracker: [Torrent has been trumped]")
    );
}

#[tokio::test]
async fn rtorrent_multi_tracker_with_healthy_peer_suppresses_fatal_error() {
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    let msg_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<methodResponse><params><param><value><string>Tracker: [Unregistered torrent]</string></value></param></params></methodResponse>"#;
    let trackers_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<methodResponse><params><param><value><array><data>
  <value><array><data>
    <value><i8>1</i8></value>
    <value><i8>5</i8></value>
    <value><i8>0</i8></value>
  </data></array></value>
  <value><array><data>
    <value><i8>1</i8></value>
    <value><i8>0</i8></value>
    <value><i8>12</i8></value>
  </data></array></value>
</data></array></value></param></params></methodResponse>"#;

    Mock::given(method("POST"))
        .and(path("/RPC2"))
        .and(body_string_contains("d.message"))
        .respond_with(ResponseTemplate::new(200).set_body_string(msg_xml))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/RPC2"))
        .and(body_string_contains("t.multicall"))
        .respond_with(ResponseTemplate::new(200).set_body_string(trackers_xml))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Rtorrent,
        base_url: format!("{}/RPC2", srv.uri()),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resilience = HttpResilience::new();
    assert_eq!(
        fetch_fatal_tracker_error(
            &http,
            &conn,
            &resilience,
            "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC"
        )
        .await
        .unwrap(),
        None
    );
}

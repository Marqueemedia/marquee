//! Unit and filesystem tests for the Blackhole download client adapter.
//!
//! Covers filename sanitization, symlink/traversal rejection, `persist_noclobber` collision
//! disambiguation, payload validation (no HTML writes), queue skip filters, and `cap_std` removal.
//! Does *not* test CDH orchestration (`marquee-core`).

use super::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn sanitize_filename_stem_caps_utf8_bytes_and_trims_dots_and_whitespace() {
    let stem = sanitize_filename_stem(&"あ".repeat(100));
    assert!(stem.len() <= 180);
    assert!(!stem.is_empty());
    assert_eq!(sanitize_filename_stem(" .. Movie Title .. "), "Movie Title");
    assert_eq!(sanitize_filename_stem("..."), "marquee-download");
}

#[cfg(unix)]
#[tokio::test]
async fn fetch_queue_skips_symlinks_and_in_progress_markers() {
    let tmp = tempfile::tempdir().unwrap();
    let watch = tmp.path().join("watch");
    let completed = tmp.path().join("completed");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&watch).unwrap();
    std::fs::create_dir_all(&completed).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let real_file = completed.join("Real.Movie.2026.mkv");
    std::fs::write(&real_file, b"video").unwrap();
    std::fs::write(completed.join("temp.crdownload"), b"x").unwrap();
    std::fs::write(completed.join("temp.aria2"), b"x").unwrap();
    std::fs::write(completed.join("temp.filepart"), b"x").unwrap();
    std::fs::create_dir_all(completed.join("_UNPACK_Movie")).unwrap();
    std::os::unix::fs::symlink(&outside, completed.join("Evil.Symlink")).unwrap();

    let conn = ClientConnection {
        client_type: DownloadClientType::TorrentBlackhole,
        base_url: watch.to_string_lossy().to_string(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: Some(completed.to_string_lossy().to_string()),
    };

    let items = fetch_queue(&conn, "1", "bh").await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Real.Movie.2026.mkv");
}

#[test]
fn matches_external_id_handles_exact_filename_and_single_file_video_stem() {
    assert!(matches_external_id("Movie.2025.mkv", "Movie.2025"));
    assert!(matches_external_id("Movie.2025.MKV", "movie.2025"));
    assert!(matches_external_id("Movie.2025.mp4", "Movie.2025"));
    assert!(matches_external_id("Movie.2025.mkv", "Movie.2025.mkv"));
    assert!(matches_external_id("Movie.2025", "Movie.2025"));
    assert!(!matches_external_id("Movie.2025.nfo", "Movie.2025"));
    assert!(!matches_external_id("Other.2025.mkv", "Movie.2025"));
}

#[tokio::test]
async fn remove_download_removes_single_file_and_unconsumed_watch_file_and_rejects_ambiguous() {
    let tmp = tempfile::tempdir().unwrap();
    let watch = tmp.path().join("watch");
    let completed = tmp.path().join("completed");
    std::fs::create_dir_all(&watch).unwrap();
    std::fs::create_dir_all(&completed).unwrap();

    let watch_file = watch.join("Movie.2025.magnet");
    std::fs::write(&watch_file, b"magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567").unwrap();
    let video_file = completed.join("Movie.2025.mkv");
    std::fs::write(&video_file, b"video").unwrap();

    let conn = ClientConnection {
        client_type: DownloadClientType::TorrentBlackhole,
        base_url: watch.to_string_lossy().to_string(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: Some(completed.to_string_lossy().to_string()),
    };

    remove_download(&conn, "Movie.2025", true).await.unwrap();
    assert!(!video_file.exists());
    assert!(!watch_file.exists());

    // Ambiguous stem matches must fail closed without deleting either file.
    std::fs::write(completed.join("Dup.2025.mkv"), b"a").unwrap();
    std::fs::write(completed.join("Dup.2025.mp4"), b"b").unwrap();
    assert!(remove_download(&conn, "Dup.2025", true).await.is_err());
    assert!(completed.join("Dup.2025.mkv").exists());
    assert!(completed.join("Dup.2025.mp4").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlinks_on_watch_category_completed_and_destination_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let real_watch = tmp.path().join("real_watch");
    let real_comp = tmp.path().join("real_comp");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&real_watch).unwrap();
    std::fs::create_dir_all(&real_comp).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let watch_link = tmp.path().join("watch_link");
    let comp_link = tmp.path().join("comp_link");
    std::os::unix::fs::symlink(&real_watch, &watch_link).unwrap();
    std::os::unix::fs::symlink(&real_comp, &comp_link).unwrap();

    let http_factory = HttpClientFactory::new_default();
    let req = AddDownloadRequest {
        download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
        title: "SafeMovie".to_string(),
        ..Default::default()
    };

    let conn_watch_link = ClientConnection {
        client_type: DownloadClientType::TorrentBlackhole,
        base_url: watch_link.to_string_lossy().to_string(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    assert!(test(&conn_watch_link).await.is_err());
    assert!(add_download(&http_factory, &conn_watch_link, &req).await.is_err());

    let conn_comp_link = ClientConnection {
        client_type: DownloadClientType::TorrentBlackhole,
        base_url: real_watch.to_string_lossy().to_string(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: Some(comp_link.to_string_lossy().to_string()),
    };
    assert!(test(&conn_comp_link).await.is_err());
    assert!(fetch_queue(&conn_comp_link, "1", "bh").await.is_err());
    assert!(remove_download(&conn_comp_link, "Movie", true).await.is_err());

    std::os::unix::fs::symlink(&outside, real_watch.join("movies")).unwrap();
    let conn_real = ClientConnection {
        client_type: DownloadClientType::TorrentBlackhole,
        base_url: real_watch.to_string_lossy().to_string(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: Some(real_comp.to_string_lossy().to_string()),
    };
    let req_cat = AddDownloadRequest {
        category: "movies".to_string(),
        ..req.clone()
    };
    assert!(add_download(&http_factory, &conn_real, &req_cat).await.is_err());

    let victim = outside.join("victim.txt");
    std::fs::write(&victim, b"preserve").unwrap();
    std::os::unix::fs::symlink(&victim, real_watch.join("SafeMovie.magnet")).unwrap();
    assert!(add_download(&http_factory, &conn_real, &req).await.is_err());
    assert_eq!(std::fs::read(&victim).unwrap(), b"preserve");
}

#[tokio::test]
async fn add_download_disambiguates_regular_file_collisions() {
    let tmp = tempfile::tempdir().unwrap();
    let http_factory = HttpClientFactory::new_default();
    let conn = ClientConnection {
        client_type: DownloadClientType::TorrentBlackhole,
        base_url: tmp.path().to_string_lossy().to_string(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let req = AddDownloadRequest {
        download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
        title: "CollideMovie".to_string(),
        ..Default::default()
    };

    let s1 = add_download(&http_factory, &conn, &req).await.unwrap();
    let s2 = add_download(&http_factory, &conn, &req).await.unwrap();
    assert_eq!(s1.as_deref(), Some("CollideMovie"));
    assert_eq!(s2.as_deref(), Some("CollideMovie (1)"));
    assert!(tmp.path().join("CollideMovie.magnet").exists());
    assert!(tmp.path().join("CollideMovie (1).magnet").exists());
}

#[tokio::test]
async fn add_download_validates_magnet_redirect_and_rejects_html() {
    let tmp = tempfile::tempdir().unwrap();
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/bad-magnet"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("Location", "magnet:?dn=NoInfohash"),
        )
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/login.html"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>login</html>"))
        .mount(&srv)
        .await;

    let http_factory = HttpClientFactory::new_default();
    let conn = ClientConnection {
        client_type: DownloadClientType::TorrentBlackhole,
        base_url: tmp.path().to_string_lossy().to_string(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let err = add_download(
        &http_factory,
        &conn,
        &AddDownloadRequest {
            download_url: format!("{}/bad-magnet", srv.uri()),
            title: "BadMagnet".to_string(),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("infohash"),
        "expected invalid magnet infohash error, got: {err}"
    );

    let html_err = add_download(
        &http_factory,
        &conn,
        &AddDownloadRequest {
            download_url: format!("{}/login.html", srv.uri()),
            title: "HtmlPage".to_string(),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(html_err.to_string().contains("valid .torrent"));
    assert!(!tmp.path().join("HtmlPage.torrent").exists());
}

#[tokio::test]
async fn rejects_traversal_and_relative_paths_in_blackhole_dirs() {
    let http_factory = HttpClientFactory::new_default();
    let req = AddDownloadRequest {
        download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
        title: "SafeMovie".to_string(),
        ..Default::default()
    };
    for bad in ["relative/watch", "/tmp/../etc", "/tmp/watch\0bad"] {
        let conn = ClientConnection {
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: bad.to_string(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: Some(bad.to_string()),
        };
        assert!(test(&conn).await.is_err(), "test must reject {bad}");
        assert!(
            add_download(&http_factory, &conn, &req).await.is_err(),
            "add_download must reject {bad}"
        );
        assert!(
            fetch_queue(&conn, "1", "bh").await.is_err(),
            "fetch_queue must reject {bad}"
        );
        assert!(
            remove_download(&conn, "SafeMovie", true).await.is_err(),
            "remove_download must reject {bad}"
        );
    }
}

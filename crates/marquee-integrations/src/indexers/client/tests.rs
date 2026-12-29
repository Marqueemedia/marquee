//! Unit tests for Torznab/Newznab/RSS client parsing, DoS bounds, redaction, and circuit isolation.
//!
//! Covers IMDb/query normalization, XML root & URL scheme filtering, rate-limit error codes,
//! linear-time parser bounds, API key scrubbing, and per-indexer circuit breaker isolation.

use super::query::normalize_imdb_digits;
use super::transport::sanitize_indexer_error_text;
use super::*;
use secrecy::SecretString;
use std::time::Instant;

#[test]
fn normalize_imdb_digits_rejects_non_numeric_and_zero_values() {
    assert_eq!(normalize_imdb_digits("tt0133093"), Some("0133093"));
    assert_eq!(normalize_imdb_digits("0133093"), Some("0133093"));
    assert_eq!(normalize_imdb_digits("TT1234567"), Some("1234567"));
    assert_eq!(normalize_imdb_digits("N/A"), None);
    assert_eq!(normalize_imdb_digits("tt0000000"), None);
    assert_eq!(normalize_imdb_digits("tt12345/evil"), None);
    assert_eq!(normalize_imdb_digits("tt1234567890123"), None);
}

#[test]
fn sanitize_indexer_search_query_normalizes_ampersands_and_punctuation() {
    assert_eq!(
        sanitize_indexer_search_query("Dungeons & Dragons: Honor Among Thieves"),
        "Dungeons and Dragons Honor Among Thieves"
    );
    assert_eq!(
        sanitize_indexer_search_query("Spider-Man: Across the Spider-Verse"),
        "Spider Man Across the Spider Verse"
    );
    assert_eq!(sanitize_indexer_search_query("Ocean's Eleven"), "Oceans Eleven");
    assert_eq!(
        sanitize_indexer_search_query("Evangelion: 2.0 You Can (Not) Advance"),
        "Evangelion 2.0 You Can Not Advance"
    );
    assert_eq!(sanitize_indexer_search_query("Mr. Robot"), "Mr Robot");
    assert_eq!(
        sanitize_indexer_search_query("Pokémon: Detective Pikachu"),
        "Pokemon Detective Pikachu"
    );
    assert_eq!(sanitize_indexer_search_query("Amélie"), "Amelie");
    assert_eq!(sanitize_indexer_search_query("Ame\u{0301}lie"), "Amelie");
    assert_eq!(
        sanitize_indexer_search_query("Æon Flux & Straße"),
        "Aeon Flux and Strasse"
    );
    assert_eq!(sanitize_indexer_search_query("!!!"), "!!!");
    assert_eq!(sanitize_indexer_search_query("   "), "");
}

#[test]
fn parse_rss_xml_ignores_malformed_imdb_attr_and_enforces_root_and_schemes() {
    let xml = r#"<rss><channel><item>
        <title>Test.2024.1080p</title>
        <enclosure url="https://idx.example/dl/1" length="1000" />
        <comments>javascript:alert(1)</comments>
        <torznab:attr name="imdbid" value="N/A" />
    </item></channel></rss>"#;
    let items = parse_rss_xml(xml, IndexerProtocol::Torznab).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].imdb_id, None);
    assert_eq!(items[0].info_url, None, "javascript: info_url must be dropped");

    // Non-feed HTML/empty responses must return InvalidXml instead of Ok([]).
    assert!(matches!(
        parse_rss_xml("<html><body>Login required</body></html>", IndexerProtocol::Torznab),
        Err(IndexerError::InvalidXml(_))
    ));
    assert!(matches!(
        parse_rss_xml("", IndexerProtocol::Torznab),
        Err(IndexerError::InvalidXml(_))
    ));

    // file: enclosure falls through to valid https link; magnet rejected on Newznab.
    let fallthrough = r#"<rss><channel><item>
        <title>Fallthrough.2024</title>
        <enclosure url="file:///etc/passwd" />
        <link>https://idx.example/dl/good.torrent</link>
        <comments>0</comments>
    </item></channel></rss>"#;
    let items = parse_rss_xml(fallthrough, IndexerProtocol::Torznab).unwrap();
    assert_eq!(items[0].download_url, "https://idx.example/dl/good.torrent");
    assert_eq!(items[0].info_url, None);

    let usenet_magnet = r#"<rss><channel><item>
        <title>Bad.Usenet</title>
        <enclosure url="magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567" />
    </item></channel></rss>"#;
    assert!(parse_rss_xml(usenet_magnet, IndexerProtocol::Newznab).unwrap().is_empty());

    // Negative downloadvolumefactor must not mark freeleech.
    let neg_factor = r#"<rss><channel><item>
        <title>NegFactor.2024</title>
        <enclosure url="https://idx.example/dl/2" />
        <torznab:attr name="downloadvolumefactor" value="-1.0" />
        <pubDate>Sun, 27 Dec 2026 10:00:00 UTC</pubDate>
    </item></channel></rss>"#;
    let items = parse_rss_xml(neg_factor, IndexerProtocol::Torznab).unwrap();
    assert!(!items[0].is_freeleech);
    assert!(items[0].published_at.is_some());
}

#[test]
fn parse_caps_requires_caps_root_and_maps_error_codes() {
    assert!(matches!(
        parse_caps_xml("<rss><channel></channel></rss>"),
        Err(IndexerError::InvalidXml(_))
    ));
    assert!(matches!(
        parse_rss_xml(
            r#"<error code="500" description="Request limit reached"/>"#,
            IndexerProtocol::Newznab
        ),
        Err(IndexerError::RateLimited { .. })
    ));
    let err = parse_rss_xml(
        r#"<error code="100" description="bad apikey=SUPERSECRET123"/>"#,
        IndexerProtocol::Torznab,
    )
    .unwrap_err();
    assert!(!err.to_string().contains("SUPERSECRET123"));

    assert!(IndexerError::ApiError { code: 203, description: "disabled".into() }.is_fallback_unsupported_param());
}

#[test]
fn xml_parser_bounds_flags_categories_and_depth_in_linear_time() {
    let many_flags = (0..20_000)
        .map(|i| format!("flag{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let xml = format!(
        r#"<rss><channel><item><title>DoS.Test</title><enclosure url="https://idx.example/dl/1"/><torznab:attr name="flags" value="{many_flags}"/></item></channel></rss>"#
    );
    let start = Instant::now();
    let items = parse_rss_xml(&xml, IndexerProtocol::Torznab).unwrap();
    assert!(start.elapsed().as_millis() < 500);
    assert!(items[0].flags.len() <= 64);

    let deep = format!("{}<x/>{}", "<rss>".repeat(80), "</rss>".repeat(80));
    assert!(matches!(
        parse_rss_xml(&deep, IndexerProtocol::Torznab),
        Err(IndexerError::InvalidXml(_))
    ));
}

#[test]
fn sanitize_indexer_error_text_scrubs_api_key_and_truncates() {
    let cfg = IndexerConfig {
        id: "1".into(),
        name: "Test".into(),
        protocol: IndexerProtocol::Torznab,
        base_url: "https://idx.example".into(),
        api_path: None,
        api_key: Some(SecretString::from("my_secret_indexer_key_99".to_string())),
        categories: vec![],
        rate_limit_per_min: None,
        additional_params: None,
        retention_days: None,
        allow_insecure_tls: false,
        proxy_url: None,
    };
    let out = sanitize_indexer_error_text(
        "upstream echoed my_secret_indexer_key_99 and X-Api-Key: hdr_val",
        &cfg,
    );
    assert!(!out.contains("my_secret_indexer_key_99"));
    assert!(!out.contains("hdr_val"));

    let long = "a".repeat(2000);
    assert_eq!(sanitize_indexer_error_text(&long, &cfg).chars().count(), 512);
}

#[tokio::test]
async fn circuit_breaker_is_isolated_per_indexer_on_shared_prowlarr_origin() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/1/api"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/2/api"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"<rss><channel></channel></rss>"#),
        )
        .mount(&srv)
        .await;

    let http = HttpClientFactory::new_default();
    let resilience = HttpResilience::with_retry_delays(
        Duration::from_millis(1),
        Duration::from_millis(2),
        0,
    )
    .with_circuit_breaker(2, Duration::from_secs(30));

    let bad = IndexerConfig {
        id: "1".into(),
        name: "Bad".into(),
        protocol: IndexerProtocol::Torznab,
        base_url: format!("{}/1", srv.uri()),
        api_path: Some("/api".into()),
        api_key: None,
        categories: vec![],
        rate_limit_per_min: None,
        additional_params: None,
        retention_days: None,
        allow_insecure_tls: false,
        proxy_url: None,
    };
    let good = IndexerConfig {
        id: "2".into(),
        name: "Good".into(),
        base_url: format!("{}/2", srv.uri()),
        ..bad.clone()
    };

    let q = SearchQueryParams::default();
    let _ = search_indexer(&http, &resilience, &bad, &q).await;
    let _ = search_indexer(&http, &resilience, &bad, &q).await;
    // Healthy indexer on same origin must NOT be tripped.
    assert!(search_indexer(&http, &resilience, &good, &q).await.is_ok());
}

#[test]
fn resolve_search_categories_never_falls_back_to_opposite_media_type() {
    assert_eq!(
        resolve_search_categories(&[], &[5000, 5040], "movie"),
        Vec::<i32>::new()
    );
    assert_eq!(
        resolve_search_categories(&[], &[2000, 2040], "tvsearch"),
        Vec::<i32>::new()
    );
    assert_eq!(
        resolve_search_categories(&[], &[5000, 100_042], "movie"),
        vec![100_042]
    );
    assert_eq!(
        resolve_search_categories(&[], &[2000, 100_042], "tvsearch"),
        vec![100_042]
    );
    assert_eq!(
        resolve_search_categories(&[], &[2000, 5000], "movie"),
        vec![2000]
    );
    assert_eq!(
        resolve_search_categories(&[2045], &[5000], "movie"),
        vec![2045]
    );
    assert_eq!(
        resolve_search_categories(&[], &[8000], "search"),
        vec![8000]
    );
}

#[tokio::test]
async fn newznab_maxage_and_retention_filter_apply_only_to_non_interactive_searches() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    let old_pub = (chrono::Utc::now() - chrono::Duration::days(400)).to_rfc2822();
    let fresh_pub = (chrono::Utc::now() - chrono::Duration::days(2)).to_rfc2822();
    let rss = format!(
        r#"<rss version="2.0"><channel>
        <item><title>Old.Release.2020.1080p</title><guid>old-1</guid><pubDate>{old_pub}</pubDate><enclosure url="https://nzb.example/old.nzb" length="1000"/></item>
        <item><title>Fresh.Release.2026.1080p</title><guid>fresh-1</guid><pubDate>{fresh_pub}</pubDate><enclosure url="https://nzb.example/fresh.nzb" length="1000"/></item>
        </channel></rss>"#
    );
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(rss))
        .mount(&srv)
        .await;

    let http = HttpClientFactory::new_default();
    let resilience = HttpResilience::default();
    let cfg = IndexerConfig {
        id: "nzb-ret".into(),
        name: "NZB Ret".into(),
        protocol: IndexerProtocol::Newznab,
        base_url: srv.uri(),
        api_path: Some("/api".into()),
        api_key: Some(SecretString::from("k".to_string())),
        categories: vec![2000],
        rate_limit_per_min: None,
        additional_params: None,
        retention_days: Some(365),
        allow_insecure_tls: false,
        proxy_url: None,
    };

    let auto_hits = search_indexer(
        &http,
        &resilience,
        &cfg,
        &SearchQueryParams {
            query: Some("Release".into()),
            media_type: Some(MediaType::Movie),
            interactive: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(auto_hits.len(), 1);
    assert_eq!(auto_hits[0].guid, "fresh-1");

    let interactive_hits = search_indexer(
        &http,
        &resilience,
        &cfg,
        &SearchQueryParams {
            query: Some("Release".into()),
            media_type: Some(MediaType::Movie),
            interactive: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(interactive_hits.len(), 2);

    let reqs = srv.received_requests().await.unwrap();
    let auto_query = reqs[0].url.query().unwrap_or("");
    assert!(auto_query.contains("maxage=365"), "auto query missing maxage: {auto_query}");
    let interactive_query = reqs
        .iter()
        .find(|r| r.url.query().unwrap_or("").contains("maxage="))
        .map(|_| reqs.last().unwrap().url.query().unwrap_or(""))
        .unwrap_or("");
    assert!(
        !interactive_query.contains("maxage="),
        "interactive query must omit maxage: {interactive_query}"
    );
}

#[tokio::test]
async fn stage3_generic_search_respects_media_type_category_band_guard() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"<rss><channel></channel></rss>"#),
        )
        .mount(&srv)
        .await;

    let http = HttpClientFactory::new_default();
    let resilience = HttpResilience::default();
    let tv_only_cfg = IndexerConfig {
        id: "tv-only".into(),
        name: "TV Only".into(),
        protocol: IndexerProtocol::Torznab,
        base_url: srv.uri(),
        api_path: Some("/api".into()),
        api_key: None,
        categories: vec![5000, 5040],
        rate_limit_per_min: None,
        additional_params: None,
        retention_days: None,
        allow_insecure_tls: false,
        proxy_url: None,
    };
    let _ = search_indexer(
        &http,
        &resilience,
        &tv_only_cfg,
        &SearchQueryParams {
            query: Some("Dune".into()),
            media_type: Some(MediaType::Movie),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for req in srv.received_requests().await.unwrap() {
        let q = req.url.query().unwrap_or("");
        assert!(
            !q.contains("cat=5000") && !q.contains("cat=5040"),
            "movie search (including Stage 3 t=search) must never send TV cat band: {q}"
        );
    }
}

#[test]
fn parse_rss_xml_redacts_url_and_fallback_guid_secrets_but_preserves_opaque_guids() {
    let xml = r#"
    <rss><channel>
      <item>
        <title>Show.S01E01.1080p.WEB-DL-GRP</title>
        <enclosure url="https://tracker.example/dl?id=1&amp;passkey=SECRET_PASSKEY" length="1000" type="application/x-bittorrent" />
      </item>
      <item>
        <title>Show.S01E02.1080p.WEB-DL-GRP</title>
        <guid>https://tracker.example/details?apikey=SECRET_APIKEY&amp;id=2</guid>
        <enclosure url="https://tracker.example/dl?id=2" length="1000" type="application/x-bittorrent" />
      </item>
      <item>
        <title>Show.S01E03.1080p.WEB-DL-GRP</title>
        <guid>opaque-release-guid-12345</guid>
        <enclosure url="https://tracker.example/dl?id=3" length="1000" type="application/x-bittorrent" />
      </item>
    </channel></rss>"#;
    let items = parse_rss_xml(xml, IndexerProtocol::Torznab).unwrap();
    assert_eq!(items.len(), 3);
    assert!(!items[0].guid.contains("SECRET_PASSKEY"), "{}", items[0].guid);
    assert!(items[0].guid.contains("REDACTED"), "{}", items[0].guid);
    assert!(!items[1].guid.contains("SECRET_APIKEY"), "{}", items[1].guid);
    assert!(items[1].guid.contains("REDACTED"), "{}", items[1].guid);
    assert_eq!(items[2].guid, "opaque-release-guid-12345");
}

#[tokio::test]
async fn tv_stage3_skips_when_supports_search_false_and_ignores_errors_after_typed_ok() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"<rss><channel></channel></rss>"#),
        )
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(500).set_body_string("search unavailable"))
        .mount(&srv)
        .await;

    let http = HttpClientFactory::new_default();
    let resilience = HttpResilience::default();
    let cfg = IndexerConfig {
        id: "tv-stage3".into(),
        name: "TV Stage 3".into(),
        protocol: IndexerProtocol::Torznab,
        base_url: srv.uri(),
        api_path: Some("/api".into()),
        api_key: None,
        categories: vec![5000],
        rate_limit_per_min: None,
        additional_params: None,
        retention_days: None,
        allow_insecure_tls: false,
        proxy_url: None,
    };
    let q = SearchQueryParams {
        query: Some("Some Show".into()),
        media_type: Some(MediaType::Series),
        season: Some(1),
        episode: Some(1),
        ..Default::default()
    };

    // When caps advertise supports_search=false, Stage 3 t=search must never be called.
    let no_search_caps = IndexerCapabilities {
        server_title: None,
        supports_search: false,
        supports_movies: false,
        supports_tv: true,
        supports_anime: false,
        categories: vec![],
        search_params: vec![],
        movie_search_params: vec![],
        tv_search_params: vec!["q".into(), "season".into(), "ep".into()],
    };
    let hits = search_indexer_with_caps(&http, &resilience, &cfg, Some(&no_search_caps), &q)
        .await
        .unwrap();
    assert!(hits.is_empty());
    assert!(
        srv.received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| !r.url.query().unwrap_or("").contains("t=search"))
    );

    // When Stage 1 tvsearch succeeded with Ok([]) and Stage 3 t=search fails, return Ok([]).
    let with_search_caps = IndexerCapabilities {
        server_title: None,
        supports_search: true,
        supports_movies: false,
        supports_tv: true,
        supports_anime: false,
        categories: vec![],
        search_params: vec!["q".into()],
        movie_search_params: vec![],
        tv_search_params: vec!["q".into(), "season".into(), "ep".into()],
    };
    let hits2 = search_indexer_with_caps(&http, &resilience, &cfg, Some(&with_search_caps), &q)
        .await
        .unwrap();
    assert!(hits2.is_empty());
}

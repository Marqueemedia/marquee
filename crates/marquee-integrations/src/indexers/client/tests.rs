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

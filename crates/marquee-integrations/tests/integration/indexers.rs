use std::time::{Duration, Instant};

use chrono::{Duration as ChronoDuration, Utc};
use marquee_domain::{DownloadClientType, DownloadProtocol, IndexerProtocol, MediaType};
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::indexers::{
    HttpIndexerClient, IndexerClient, IndexerConfig, IndexerError, ProwlarrClient,
    SearchQueryParams, build_api_url_with_path, build_client_url, indexer_matches_tags,
    is_prowlarr_proxy_url, normalize_torznab_flag, parse_rss_xml,
};
use marquee_integrations::resilience::HttpResilience;
use secrecy::SecretString;
use serde_json::json;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn torznab_caps_and_three_stage_tv_fallback_and_xml_parsing() {
    let srv = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "idx-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <server title="AnimeTracker" />
  <searching>
    <search available="yes" />
    <movie-search available="yes" />
    <tv-search available="yes" />
  </searching>
  <categories>
    <category id="5000" name="TV">
      <subcat id="5070" name="Anime" />
    </category>
  </categories>
</caps>"#,
        ))
        .mount(&srv)
        .await;

    // Stage 1: t=tvsearch&tvdbid=81189&season=1&ep=2 (no q!) -> error 202 (unsupported param)
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "81189"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<error code="202" description="No such param" />"#),
        )
        .mount(&srv)
        .await;

    // Stage 2: t=tvsearch&q=Frieren -> also returns 201 to test Stage 2 -> Stage 3 fallthrough
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("q", "Frieren"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<error code="201" description="Incorrect parameter" />"#),
        )
        .mount(&srv)
        .await;

    // Stage 3: t=search&q=Frieren S01E02 (keeps extra params, ignores reserved t/apikey override)
    let rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title><![CDATA[[SubsPlease] Frieren - 02 (1080p) & Extended]]></title>
      <guid>urn:guid:1</guid>
      <link>https://tracker.local/dl/1.torrent</link>
      <comments>https://tracker.local/details/1</comments>
      <pubDate>Mon, 01 Dec 2025 12:00:00 +0000</pubDate>
      <enclosure url="magnet:?xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567&amp;dn=test" length="1500000000" type="application/x-bittorrent" />
      <torznab:attr name="category" value="5070" />
      <torznab:attr name="seeders" value="42" />
      <torznab:attr name="peers" value="50" />
      <torznab:attr name="grabs" value="120" />
      <torznab:attr name="downloadvolumefactor" value="0" />
      <torznab:attr name="uploadvolumefactor" value="2" />
      <torznab:attr name="flags" value="fl,internal,golden_popcorn" />
      <torznab:attr name="imdb" value="tt1234567" />
      <torznab:attr name="language" value="Japanese" />
    </item>
  </channel>
</rss>"#;

    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "Frieren S01E02"))
        .and(query_param("apikey", "idx-secret"))
        .and(query_param("custom", "ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string(rss_xml))
        .mount(&srv)
        .await;

    let client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "idx-1".to_string(),
            name: "AnimeTracker".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: srv.uri(),
            api_path: None,
            api_key: Some(SecretString::new("idx-secret".into())),
            categories: vec![2000, 5070],
            rate_limit_per_min: Some(10),
            additional_params: Some("?t=evil&apikey=evil&custom=ok".to_string()),
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );

    let caps = client.capabilities().await.expect("caps");
    assert_eq!(caps.server_title.as_deref(), Some("AnimeTracker"));
    assert!(caps.supports_anime);
    assert_eq!(caps.categories.len(), 2);

    let results = client
        .search(&SearchQueryParams {
            query: Some("Frieren".to_string()),
            media_type: Some(MediaType::Anime),
            tvdb_id: Some(81189),
            season: Some(1),
            episode: Some(2),
            ..Default::default()
        })
        .await
        .expect("fallback search succeeded");

    assert_eq!(results.len(), 1);
    let rel = &results[0];
    assert_eq!(rel.title, "[SubsPlease] Frieren - 02 (1080p) & Extended");
    assert_eq!(rel.protocol, DownloadProtocol::Torrent);
    assert_eq!(rel.seeders, Some(42));
    assert_eq!(rel.leechers, Some(8));
    assert_eq!(rel.peers, Some(50));
    assert_eq!(rel.grabs, Some(120));
    assert_eq!(
        rel.info_hash.as_deref(),
        Some("0123456789abcdef0123456789abcdef01234567")
    );
    assert!(rel.is_freeleech);
    assert!(rel.flags.contains(&"G_Freeleech".to_string()));
    assert!(rel.flags.contains(&"G_DoubleUpload".to_string()));
    assert!(rel.flags.contains(&"G_Internal".to_string()));
    assert!(rel.flags.contains(&"PTP_Golden".to_string()));
    assert_eq!(rel.imdb_id.as_deref(), Some("tt1234567"));
    assert_eq!(rel.language.as_deref(), Some("Japanese"));
}

#[tokio::test]
async fn newznab_retention_torrent_rss_and_rate_limit_work() {
    let srv = MockServer::start().await;
    let now = Utc::now();
    let fresh_date = (now - ChronoDuration::hours(12)).to_rfc2822();
    let old_date = (now - ChronoDuration::days(30)).to_rfc2822();

    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            r#"<rss><channel>
  <item>
    <title>Dune.2024.1080p.WEB-DL</title>
    <link>https://nzb.local/1.nzb</link>
    <pubDate>{fresh_date}</pubDate>
  </item>
  <item>
    <title>Old.Dune.2024.1080p.WEB-DL</title>
    <link>https://nzb.local/2.nzb</link>
    <pubDate>{old_date}</pubDate>
  </item>
</channel></rss>"#
        )))
        .mount(&srv)
        .await;

    let resilience = HttpResilience::new();
    let nzb = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        resilience.clone(),
        IndexerConfig {
            id: "nzb-rl".to_string(),
            name: "NZB".to_string(),
            protocol: IndexerProtocol::Newznab,
            base_url: srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![2000],
            rate_limit_per_min: Some(1),
            additional_params: None,
            retention_days: Some(7),
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );

    let items = nzb
        .search(&SearchQueryParams {
            query: Some("Dune".to_string()),
            media_type: Some(MediaType::Movie),
            ..Default::default()
        })
        .await
        .expect("newznab search");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Dune.2024.1080p.WEB-DL");

    // 2nd immediate search hits instance-scoped rate limiter
    assert!(
        nzb.search(&SearchQueryParams::default())
            .await
            .expect_err("rate limit should block 2nd call")
            .to_string()
            .contains("Rate limit")
    );

    // TorrentRSS filters in memory and does not falsely trigger on nested <error> text
    let rss_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/feed.xml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
  <item><title>Alpha.Movie.2024</title><link>https://ex/1.torrent</link><description><error>ignored</error></description></item>
  <item><title>Beta.Show.2024</title><link>https://ex/2.torrent</link></item>
</channel></rss>"#,
        ))
        .mount(&rss_srv)
        .await;

    let rss_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        resilience,
        IndexerConfig {
            id: "rss-1".to_string(),
            name: "RSS".to_string(),
            protocol: IndexerProtocol::TorrentRss,
            base_url: format!("{}/feed.xml", rss_srv.uri()),
            api_path: None,
            api_key: None,
            categories: vec![],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );
    let rss_hits = rss_client
        .search(&SearchQueryParams {
            query: Some("alpha".to_string()),
            ..Default::default()
        })
        .await
        .expect("rss filter");
    assert_eq!(rss_hits.len(), 1);
    assert_eq!(rss_hits[0].title, "Alpha.Movie.2024");
}

#[tokio::test]
async fn prowlarr_snapshot_sync_and_url_helpers() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/system/status"))
        .and(header("X-Api-Key", "prowlarr-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Prowlarr",
            "version": "1.30.2"
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/tag"))
        .and(header("X-Api-Key", "prowlarr-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "label": "flaresolverr" }
        ])))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 12,
                "name": "Nyaa",
                "enable": true,
                "protocol": "torrent",
                "priority": 10,
                "tags": [1],
                "fields": [{ "name": "minimumSeeders", "value": 2 }],
                "capabilities": {
                    "categories": [{ "id": 5070 }, { "id": 9999 }],
                    "searchParams": ["q"],
                    "tvSearchParams": ["q", "season", "ep"]
                }
            }
        ])))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/downloadclient"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "name": "qBit",
                "enable": true,
                "implementation": "QBittorrent",
                "priority": 1,
                "tags": [],
                "fields": [
                    { "name": "host", "value": "::1" },
                    { "name": "port", "value": 8080 },
                    { "name": "password", "value": "********" },
                    { "name": "movieCategory", "value": "movies" }
                ]
            }
        ])))
        .mount(&srv)
        .await;

    let prowlarr = ProwlarrClient::new(
        HttpClientFactory::new_default(),
        srv.uri(),
        SecretString::new("prowlarr-key".into()),
        false,
    )
    .expect("valid prowlarr client");

    let snap = prowlarr.fetch_snapshot().await.expect("snapshot");
    assert_eq!(snap.indexers.len(), 1);
    assert_eq!(snap.indexers[0].proxy_url, format!("{}/12/api", srv.uri()));
    assert_eq!(snap.indexers[0].categories, vec![5070]);
    assert_eq!(snap.indexers[0].minimum_seeders, 2);
    assert_eq!(snap.indexers[0].prowlarr_remote_labels, vec!["flaresolverr"]);
    let synced_caps = snap.indexers[0]
        .capabilities
        .as_ref()
        .expect("prowlarr caps should be parsed");
    assert!(synced_caps.supports_search);
    assert!(synced_caps.supports_tv);
    assert!(!synced_caps.supports_movies);
    assert_eq!(synced_caps.tv_search_params, vec!["q", "season", "ep"]);

    assert_eq!(snap.download_clients.len(), 1);
    assert_eq!(snap.download_clients[0].base_url, "http://[::1]:8080");
    assert!(snap.download_clients[0].secret.is_none());
    assert!(snap.download_clients[0].secret_was_masked);
    assert_eq!(snap.download_clients[0].movie_category, "movies");
    assert!(!snap.warnings.is_empty());

    assert_eq!(
        build_api_url_with_path("http://prowlarr:9696/12/api", None),
        "http://prowlarr:9696/12/api"
    );
    assert!(is_prowlarr_proxy_url(
        "http://prowlarr:9696/12/api",
        "http://prowlarr:9696"
    ));
    assert_eq!(normalize_torznab_flag("fl"), "G_Freeleech");
    assert_eq!(
        build_client_url(
            DownloadClientType::Rtorrent,
            &[json!({ "name": "host", "value": "seedbox" })]
        )
        .unwrap(),
        "http://seedbox:8080/RPC2"
    );
    assert!(parse_rss_xml("<rss/>", IndexerProtocol::Torznab).is_ok());
}

#[tokio::test]
async fn indexer_tag_routing_rss_xml_parsing_and_stage3_tv_fallback() {
    // 1. Tag routing: untagged items must NOT match tag-restricted indexers; untagged indexers match all.
    assert!(!indexer_matches_tags(&[], &[(10, "anime"), (99, "prowlarr")]));
    assert!(indexer_matches_tags(&[], &[(99, "prowlarr")]));
    assert!(indexer_matches_tags(&[10], &[(10, "anime"), (99, "prowlarr")]));

    // 2. RSS XML: nested <media:group>/<image> elements do not clobber <item> direct fields,
    // unknown XML entities preserved, base32 infohash decoded, leechers doesn't clobber peers.
    let xml = r#"<rss xmlns:torznab="http://torznab.com/schemas/2015/feed" xmlns:media="http://search.yahoo.com/mrss/">
  <channel><item>
    <title>Caf&eacute; Anime &amp; Movie</title>
    <link>https://idx.local/dl/1.torrent</link>
    <media:group><media:title>Wrong Nested Title</media:title></media:group>
    <image><title>Channel Logo</title><link>https://idx.local/logo.png</link></image>
    <torznab:attr name="infohash" value="MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U" />
    <torznab:attr name="peers" value="50" />
    <torznab:attr name="leechers" value="8" />
    <torznab:attr name="seeders" value="-5" />
  </item></channel></rss>"#;
    let items = parse_rss_xml(xml, IndexerProtocol::Torznab).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].title, "Caf&eacute; Anime & Movie");
    assert_eq!(items[0].download_url, "https://idx.local/dl/1.torrent");
    assert_eq!(items[0].peers, Some(50));
    assert_eq!(items[0].leechers, Some(8));
    assert_eq!(items[0].seeders, None);
    assert_eq!(
        items[0].info_hash.as_deref(),
        Some("6162636465666768696a6b6c6d6e6f7071727374")
    );

    // 3. Stage 3 TV fallback preserves TV categories even when configured cats include movies,
    // and Stage 1 201 without IDs falls back to Stage 3.
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<error code="201" description="Unsupported" />"#),
        )
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "Frieren S01E05"))
        .and(query_param("cat", "5070"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item><title>Frieren S01E05</title><link>https://idx.local/5.torrent</link></item></channel></rss>"#,
        ))
        .mount(&srv)
        .await;

    let idx_cfg = IndexerConfig {
        id: "tv-only-cats".to_string(),
        name: "TV".to_string(),
        protocol: IndexerProtocol::Torznab,
        base_url: format!("{}?foo=bar", srv.uri()),
        api_path: None,
        api_key: Some(SecretString::new("secret123".into())),
        categories: vec![2000, 5070],
        rate_limit_per_min: None,
        additional_params: Some("passkey=supersecret&free=1".to_string()),
        retention_days: None,
        allow_insecure_tls: false,
        proxy_url: None,
    };
    let dbg = format!("{idx_cfg:?}");
    assert!(!dbg.contains("supersecret"));
    assert!(!dbg.contains("secret123"));
    assert_eq!(
        build_api_url_with_path("https://idx.local?foo=bar", Some("/api")),
        "https://idx.local/api?foo=bar"
    );

    let tv_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            base_url: srv.uri(),
            additional_params: None,
            ..idx_cfg
        },
    );
    let hits = tv_client
        .search(&SearchQueryParams {
            query: Some("Frieren".to_string()),
            media_type: Some(MediaType::Anime),
            season: Some(1),
            episode: Some(5),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Frieren S01E05");

    // 3. Prefixed XML tags do not clobber RSS fields & HTML entities in attrs are preserved
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:slash="http://purl.org/rss/1.0/modules/slash/" xmlns:media="http://search.yahoo.com/mrss/" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Caf&eacute;.2025.1080p.WEB-DL-GRP</title>
      <media:title>Wrong Prefixed Title</media:title>
      <comments>https://tracker.example/details/42</comments>
      <slash:comments>9</slash:comments>
      <enclosure url="https://tracker.example/dl/42?name=Caf&eacute;&amp;x=1" length="123456" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="12" />
    </item>
  </channel>
</rss>"#;
    let parsed = parse_rss_xml(xml, IndexerProtocol::Torznab).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].title, "Caf&eacute;.2025.1080p.WEB-DL-GRP");
    assert_eq!(
        parsed[0].info_url.as_deref(),
        Some("https://tracker.example/details/42")
    );
    assert_eq!(
        parsed[0].download_url,
        "https://tracker.example/dl/42?name=Caf&eacute;&x=1"
    );

}

#[tokio::test]
async fn indexer_rate_limit_retry_after_and_per_attempt_rpm_gate() {
    let srv = MockServer::start().await;

    // 1. 429 with long Retry-After returns RateLimited immediately without inline retry/sleep
    Mock::given(method("GET"))
        .and(path("/long429/api"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "60")
                .set_body_string("slow down"),
        )
        .expect(1)
        .mount(&srv)
        .await;

    let long_429_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::with_retry_delays(
            Duration::from_millis(5),
            Duration::from_millis(20),
            3,
        ),
        IndexerConfig {
            id: "idx-429".to_string(),
            name: "Long429".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: format!("{}/long429", srv.uri()),
            api_path: None,
            api_key: None,
            categories: vec![2000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );
    let started = Instant::now();
    let err = long_429_client
        .search(&SearchQueryParams::default())
        .await
        .expect_err("long Retry-After 429 must return immediately");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(
        err.downcast_ref::<IndexerError>(),
        Some(IndexerError::RateLimited {
            retry_after_secs: Some(60)
        })
    ));

    // 2. Per-attempt RPM gate charges retries: a 503 does not send a 2nd attempt past rpm=1
    Mock::given(method("GET"))
        .and(path("/rpmgate/api"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&srv)
        .await;

    let gated_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::with_retry_delays(
            Duration::from_millis(5),
            Duration::from_millis(15),
            3,
        ),
        IndexerConfig {
            id: "idx-rpm-gate".to_string(),
            name: "RpmGate".to_string(),
            protocol: IndexerProtocol::Newznab,
            base_url: format!("{}/rpmgate", srv.uri()),
            api_path: None,
            api_key: None,
            categories: vec![2000],
            rate_limit_per_min: Some(1),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );
    let gate_err = gated_client
        .search(&SearchQueryParams::default())
        .await
        .expect_err("retry attempt must be blocked by RPM gate");
    assert!(gate_err.to_string().contains("Rate limit"));

}

#[tokio::test]
async fn prowlarr_subcategories_ipv6_and_url_injection_guards() {
    // 4. Prowlarr nested subCategories, host:port without IPv6 brackets, metadata rejection, and empty base URL check
    let psrv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"appName":"Prowlarr"})))
        .mount(&psrv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&psrv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 3,
                "name": "NestedCat",
                "protocol": "torrent",
                "capabilities": {
                    "categories": [
                        { "id": 5000, "subCategories": [{ "id": 5070 }] }
                    ]
                }
            }
        ])))
        .mount(&psrv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/downloadclient"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&psrv)
        .await;

    let prowlarr = ProwlarrClient::new(
        HttpClientFactory::new_default(),
        psrv.uri(),
        SecretString::new("pkey".into()),
        false,
    )
    .unwrap();
    let snap = prowlarr.fetch_snapshot().await.unwrap();
    assert_eq!(snap.indexers[0].categories, vec![5000, 5070]);

    assert_eq!(
        build_client_url(
            DownloadClientType::Qbittorrent,
            &[json!({ "name": "host", "value": "qbit:9090" })]
        )
        .unwrap(),
        "http://qbit:9090"
    );
    assert!(
        build_client_url(
            DownloadClientType::Qbittorrent,
            &[json!({ "name": "host", "value": "169.254.169.254" })]
        )
        .is_err()
    );
    assert!(!is_prowlarr_proxy_url("/12/api", ""));

    // 4. Prowlarr build_client_url handles bracketed IPv6 and rejects userinfo/query injection
    assert_eq!(
        build_client_url(
            DownloadClientType::Qbittorrent,
            &[json!({ "name": "host", "value": "[::1]:8080" })]
        )
        .unwrap(),
        "http://[::1]:8080"
    );
    assert_eq!(
        build_client_url(
            DownloadClientType::Qbittorrent,
            &[json!({ "name": "host", "value": "[::1]" }), json!({ "name": "port", "value": 9095 })]
        )
        .unwrap(),
        "http://[::1]:9095"
    );
    assert!(
        build_client_url(
            DownloadClientType::Qbittorrent,
            &[json!({ "name": "host", "value": "evil@169.254.169.254" })]
        )
        .is_err()
    );
    assert!(
        build_client_url(
            DownloadClientType::Qbittorrent,
            &[json!({ "name": "host", "value": "https://qbit.local:8080/?token=secret" })]
        )
        .is_err()
    );
}

#[tokio::test]
async fn indexer_explicit_proxy_routing_and_ssrf_guard() {
    let proxy_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<caps><server title="ProxiedTracker"/><searching><search available="yes"/></searching></caps>"#,
        ))
        .expect(1)
        .mount(&proxy_srv)
        .await;

    let cfg = IndexerConfig {
        id: "proxied-1".to_string(),
        name: "Proxied".to_string(),
        protocol: IndexerProtocol::Torznab,
        base_url: "http://proxied-target.invalid".to_string(),
        api_path: None,
        api_key: None,
        categories: vec![2000],
        rate_limit_per_min: None,
        additional_params: None,
        retention_days: None,
        allow_insecure_tls: false,
        proxy_url: Some(proxy_srv.uri()),
    };

    // Debug impl must redact proxy credentials.
    let cred_cfg = IndexerConfig {
        proxy_url: Some("http://proxyuser:proxypass@127.0.0.1:8888".to_string()),
        ..cfg.clone()
    };
    let dbg = format!("{cred_cfg:?}");
    assert!(!dbg.contains("proxypass"));

    let client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        cfg,
    );
    let caps = client.capabilities().await.expect("proxied caps must succeed");
    assert_eq!(caps.server_title.as_deref(), Some("ProxiedTracker"));

    // Proxy target pointing at cloud metadata must be rejected before dialing proxy.
    let ssrf_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "proxied-ssrf".to_string(),
            name: "ProxiedSSRF".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: "http://169.254.169.254".to_string(),
            api_path: None,
            api_key: None,
            categories: vec![2000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: Some(proxy_srv.uri()),
        },
    );
    let err = ssrf_client
        .capabilities()
        .await
        .expect_err("metadata target through proxy must be blocked");
    assert!(matches!(
        err.downcast_ref::<IndexerError>(),
        Some(IndexerError::SsrfBlocked(_))
    ));
}

#[tokio::test]
async fn movie_search_sanitizes_punctuation_preserves_raw_override_and_falls_back_from_201() {
    let srv = MockServer::start().await;

    // Stage 1 ID searches return empty RSS so Stage 2 title fallback runs.
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "2906216"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<rss><channel></channel></rss>"))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("tmdbid", "493529"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<rss><channel></channel></rss>"))
        .mount(&srv)
        .await;

    // Stage 2 MUST receive sanitized `Dungeons and Dragons Honor Among Thieves 2023` (no `&` or `:`).
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("q", "Dungeons and Dragons Honor Among Thieves 2023"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
  <item>
    <title>Dungeons.and.Dragons.Honor.Among.Thieves.2023.1080p.BluRay.x264-GRP</title>
    <link>https://idx.local/dl/dnd.nzb</link>
  </item>
</channel></rss>"#,
        ))
        .mount(&srv)
        .await;

    // Explicit `raw_query: true` preserves exact punctuation verbatim.
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("q", "Dungeons & Dragons: Honor Among Thieves"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
  <item>
    <title>Raw.Override.Hit.2023.1080p</title>
    <link>https://idx.local/dl/raw.nzb</link>
  </item>
</channel></rss>"#,
        ))
        .mount(&srv)
        .await;

    let client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "dnd-sanitize".to_string(),
            name: "SanitizeIdx".to_string(),
            protocol: IndexerProtocol::Newznab,
            base_url: srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![2000, 5000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );

    let hits = client
        .search(&SearchQueryParams {
            query: Some("Dungeons & Dragons: Honor Among Thieves".to_string()),
            media_type: Some(MediaType::Movie),
            year: Some(2023),
            imdb_id: Some("tt2906216".to_string()),
            tmdb_id: Some(493529),
            ..Default::default()
        })
        .await
        .expect("sanitized movie fallback should succeed");
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].title,
        "Dungeons.and.Dragons.Honor.Among.Thieves.2023.1080p.BluRay.x264-GRP"
    );

    let raw_hits = client
        .search(&SearchQueryParams {
            query: Some("Dungeons & Dragons: Honor Among Thieves".to_string()),
            raw_query: true,
            media_type: Some(MediaType::Movie),
            ..Default::default()
        })
        .await
        .expect("raw override should forward query verbatim");
    assert_eq!(raw_hits.len(), 1);
    assert_eq!(raw_hits[0].title, "Raw.Override.Hit.2023.1080p");

    // Movie indexer rejecting `t=movie` with API error 201 falls back to `t=search` with movie cats.
    let movie_201_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<error code="201" description="Unsupported function" />"#),
        )
        .mount(&movie_201_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "Dungeons and Dragons Honor Among Thieves 2023"))
        .and(query_param("cat", "2000"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
  <item>
    <title>Dungeons.and.Dragons.Honor.Among.Thieves.2023.2160p.WEB-DL</title>
    <link>https://idx.local/dl/dnd4k.torrent</link>
  </item>
</channel></rss>"#,
        ))
        .mount(&movie_201_srv)
        .await;

    let movie_201_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "movie-201".to_string(),
            name: "Movie201".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: movie_201_srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![2000, 5000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );
    let generic_hits = movie_201_client
        .search(&SearchQueryParams {
            query: Some("Dungeons & Dragons: Honor Among Thieves".to_string()),
            media_type: Some(MediaType::Movie),
            year: Some(2023),
            imdb_id: Some("tt2906216".to_string()),
            ..Default::default()
        })
        .await
        .expect("movie 201 should fall back to t=search");
    assert_eq!(generic_hits.len(), 1);
    assert_eq!(
        generic_hits[0].title,
        "Dungeons.and.Dragons.Honor.Among.Thieves.2023.2160p.WEB-DL"
    );

    // TorrentRSS matches sanitized scene titles against punctuated titles.
    let rss_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/feed.xml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
  <item>
    <title>Dungeons.and.Dragons.Honor.Among.Thieves.2023.1080p.WEB-DL</title>
    <link>https://idx.local/dl/dnd.torrent</link>
  </item>
</channel></rss>"#,
        ))
        .mount(&rss_srv)
        .await;
    let rss_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "rss-dnd".to_string(),
            name: "RssDnd".to_string(),
            protocol: IndexerProtocol::TorrentRss,
            base_url: format!("{}/feed.xml", rss_srv.uri()),
            api_path: None,
            api_key: None,
            categories: vec![],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );
    let rss_hits = rss_client
        .search(&SearchQueryParams {
            query: Some("Dungeons & Dragons: Honor Among Thieves".to_string()),
            ..Default::default()
        })
        .await
        .expect("rss sanitized search");
    assert_eq!(rss_hits.len(), 1);
}

#[tokio::test]
async fn caps_guided_single_id_low_yield_supplement_daily_and_anime_absolute_search() {
    use marquee_integrations::indexers::parse_caps_xml;

    // 1. `<caps>` parses `supportedParams` accurately
    let caps = parse_caps_xml(
        r#"<caps>
  <searching>
    <search available="yes" supportedParams="q" />
    <movie-search available="yes" supportedParams="q,tmdbid" />
    <tv-search available="yes" supportedParams="q,tvdbid,season,ep" />
  </searching>
</caps>"#,
    )
    .expect("parse caps");
    assert_eq!(caps.search_params, vec!["q"]);
    assert_eq!(caps.movie_search_params, vec!["q", "tmdbid"]);
    assert_eq!(caps.tv_search_params, vec!["q", "tvdbid", "season", "ep"]);

    // 2. Caps with only `tmdbid` sends ONLY `tmdbid` (not `imdbid`), and `supplement_low_yield`
    //    merges Stage 2 title hits without duplicating Stage 1 hits.
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("tmdbid", "493529"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
  <item>
    <title>Dungeons.and.Dragons.Honor.Among.Thieves.2023.1080p.WEB-DL-A</title>
    <guid>guid-1</guid>
    <link>https://idx.local/dl/1.nzb</link>
  </item>
</channel></rss>"#,
        ))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("q", "Dungeons and Dragons Honor Among Thieves 2023"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
  <item>
    <title>Dungeons.and.Dragons.Honor.Among.Thieves.2023.1080p.WEB-DL-A</title>
    <guid>guid-1</guid>
    <link>https://idx.local/dl/1.nzb</link>
  </item>
  <item>
    <title>Dungeons.and.Dragons.Honor.Among.Thieves.2023.2160p.BluRay-B</title>
    <guid>guid-2</guid>
    <link>https://idx.local/dl/2.nzb</link>
  </item>
</channel></rss>"#,
        ))
        .mount(&srv)
        .await;

    let client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "caps-movie".to_string(),
            name: "CapsMovie".to_string(),
            protocol: IndexerProtocol::Newznab,
            base_url: srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![2000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    )
    .with_capabilities(Some(caps));

    let merged = client
        .search(&SearchQueryParams {
            query: Some("Dungeons & Dragons: Honor Among Thieves".to_string()),
            supplement_low_yield: true,
            media_type: Some(MediaType::Movie),
            year: Some(2023),
            imdb_id: Some("tt2906216".to_string()),
            tmdb_id: Some(493529),
            ..Default::default()
        })
        .await
        .expect("caps-guided low-yield search");
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].guid, "guid-1");
    assert_eq!(merged[1].guid, "guid-2");

    // 3. Daily show search uses `season=2026&ep=03/15` on `tvsearch`, falling back to
    //    `t=search&q=The Daily Show 2026 03 15`.
    let daily_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "71256"))
        .and(query_param("season", "2026"))
        .and(query_param("ep", "03/15"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<rss><channel></channel></rss>"))
        .mount(&daily_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("q", "The Daily Show"))
        .and(query_param("season", "2026"))
        .and(query_param("ep", "03/15"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<rss><channel></channel></rss>"))
        .mount(&daily_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "The Daily Show 2026 03 15"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
  <item>
    <title>The.Daily.Show.2026.03.15.1080p.WEB-DL-NTb</title>
    <link>https://idx.local/dl/daily.nzb</link>
  </item>
</channel></rss>"#,
        ))
        .mount(&daily_srv)
        .await;

    let daily_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "daily-idx".to_string(),
            name: "DailyIdx".to_string(),
            protocol: IndexerProtocol::Newznab,
            base_url: daily_srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![5000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );
    let daily_hits = daily_client
        .search(&SearchQueryParams {
            query: Some("The Daily Show".to_string()),
            media_type: Some(MediaType::Series),
            tvdb_id: Some(71256),
            season: Some(31),
            episode: Some(42),
            air_date: Some("2026-03-15".to_string()),
            ..Default::default()
        })
        .await
        .expect("daily air_date search");
    assert_eq!(daily_hits.len(), 1);
    assert_eq!(
        daily_hits[0].title,
        "The.Daily.Show.2026.03.15.1080p.WEB-DL-NTb"
    );

    // 4. Anime absolute episode fallback when `S01E05` yields 0 results.
    let anime_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "One Piece S21E05"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<rss><channel></channel></rss>"))
        .mount(&anime_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .and(query_param("q", "One Piece 1080"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel>
  <item>
    <title>[SubsPlease] One Piece - 1080 (1080p).mkv</title>
    <link>https://idx.local/dl/op1080.torrent</link>
  </item>
</channel></rss>"#,
        ))
        .mount(&anime_srv)
        .await;

    let search_only_caps = parse_caps_xml(
        r#"<caps><searching><search available="yes" supportedParams="q" /><tv-search available="no" /></searching></caps>"#,
    )
    .expect("search-only caps");
    let anime_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "anime-idx".to_string(),
            name: "Nyaa".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: anime_srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![5070],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    )
    .with_capabilities(Some(search_only_caps));

    let anime_hits = anime_client
        .search(&SearchQueryParams {
            query: Some("One Piece".to_string()),
            media_type: Some(MediaType::Anime),
            season: Some(21),
            episode: Some(5),
            absolute_episode: Some(1080),
            ..Default::default()
        })
        .await
        .expect("anime absolute fallback search");
    assert_eq!(anime_hits.len(), 1);
    assert_eq!(
        anime_hits[0].title,
        "[SubsPlease] One Piece - 1080 (1080p).mkv"
    );
}

#[tokio::test]
async fn secondary_media_id_fallback_and_stage1_movie_year_append() {
    // 1. Movie returns 0 hits for imdbid, succeeds on secondary tmdbid before text fallback.
    let mov_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0334524"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<rss><channel></channel></rss>"))
        .expect(1)
        .mount(&mov_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("tmdbid", "334524"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item>
  <title>Gold.2016.1080p.BluRay-GRP</title>
  <guid>gold-tmdb</guid>
  <link>https://idx.local/dl/gold.nzb</link>
</item></channel></rss>"#,
        ))
        .expect(1)
        .mount(&mov_srv)
        .await;

    let mov_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "sec-mov".to_string(),
            name: "SecMov".to_string(),
            protocol: IndexerProtocol::Newznab,
            base_url: mov_srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![2000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );

    let mov_hits = mov_client
        .search(&SearchQueryParams {
            query: Some("Gold".to_string()),
            media_type: Some(MediaType::Movie),
            year: Some(2016),
            imdb_id: Some("tt0334524".to_string()),
            tmdb_id: Some(334524),
            ..Default::default()
        })
        .await
        .expect("secondary tmdbid fallback");
    assert_eq!(mov_hits.len(), 1);
    assert_eq!(mov_hits[0].guid, "gold-tmdb");

    // 2. Stage 1 movie text search without IDs appends year automatically.
    let txt_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("q", "Gold 2016"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item>
  <title>Gold.2016.1080p.WEB-DL-GRP</title>
  <guid>gold-text</guid>
  <link>https://idx.local/dl/gold-text.nzb</link>
</item></channel></rss>"#,
        ))
        .expect(1)
        .mount(&txt_srv)
        .await;

    let txt_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "txt-mov".to_string(),
            name: "TxtMov".to_string(),
            protocol: IndexerProtocol::Newznab,
            base_url: txt_srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![2000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );
    let txt_hits = txt_client
        .search(&SearchQueryParams {
            query: Some("Gold".to_string()),
            media_type: Some(MediaType::Movie),
            year: Some(2016),
            ..Default::default()
        })
        .await
        .expect("stage 1 movie year append");
    assert_eq!(txt_hits.len(), 1);
    assert_eq!(txt_hits[0].guid, "gold-text");

    // 3. TV returns 0 hits for tvdbid, falls back to tmdbid.
    let tv_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "111"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<rss><channel></channel></rss>"))
        .expect(1)
        .mount(&tv_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tmdbid", "222"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item>
  <title>Show.S01E01.1080p.WEB-DL-GRP</title>
  <guid>tv-tmdb</guid>
  <link>https://idx.local/dl/tv.nzb</link>
</item></channel></rss>"#,
        ))
        .expect(1)
        .mount(&tv_srv)
        .await;

    let tv_client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "sec-tv".to_string(),
            name: "SecTv".to_string(),
            protocol: IndexerProtocol::Newznab,
            base_url: tv_srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![5000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );
    let tv_hits = tv_client
        .search(&SearchQueryParams {
            query: Some("Show".to_string()),
            media_type: Some(MediaType::Series),
            tvdb_id: Some(111),
            tmdb_id: Some(222),
            season: Some(1),
            episode: Some(1),
            ..Default::default()
        })
        .await
        .expect("secondary tv tmdbid fallback");
    assert_eq!(tv_hits.len(), 1);
    assert_eq!(tv_hits[0].guid, "tv-tmdb");
}

#[tokio::test]
async fn id_only_search_falls_back_to_secondary_media_id_on_unsupported_param() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("imdbid", "0334524"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<error code="201" description="Unsupported function" />"#),
        )
        .expect(1)
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("tmdbid", "99999"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item>
  <title>IdOnly.Movie.2003.1080p.WEB-DL-GRP</title>
  <guid>id-only-tmdb</guid>
  <link>https://idx.local/dl/idonly.torrent</link>
</item></channel></rss>"#,
        ))
        .expect(1)
        .mount(&srv)
        .await;

    let client = HttpIndexerClient::new(
        HttpClientFactory::new_default(),
        HttpResilience::new(),
        IndexerConfig {
            id: "id-only-fb".to_string(),
            name: "IdOnlyFb".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: srv.uri(),
            api_path: None,
            api_key: None,
            categories: vec![2000],
            rate_limit_per_min: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            proxy_url: None,
        },
    );
    let hits = client
        .search(&SearchQueryParams {
            query: None,
            media_type: Some(MediaType::Movie),
            imdb_id: Some("tt0334524".to_string()),
            tmdb_id: Some(99999),
            ..Default::default()
        })
        .await
        .expect("id-only fallback from imdbid 201 to tmdbid should succeed");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].guid, "id-only-tmdb");
}

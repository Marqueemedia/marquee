use std::time::Duration;

use marquee_domain::parser::parse_release_name;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::quality_sync::{
    BadGroupsFeedOverrides, ParsedRawPayload, QualitySyncClient, SeaDexClient,
    extract_groups_from_dictionarry_yaml, extract_groups_from_trash_json, fetch_bad_groups_feed,
    map_arr_numeric_field, map_trash_implementation, match_release_to_seadex, slug_from_url,
};
use marquee_integrations::resilience::HttpResilience;
use secrecy::SecretString;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn seadex_caches_hits_and_404_but_never_caches_500_errors() {
    let server = MockServer::start().await;

    // SSRF blocked at ctor
    assert!(SeaDexClient::new(HttpClientFactory::new_default(), "http://169.254.169.254").is_err());

    // Anilist 1: first request 500 -> returns Err & is NOT cached; second request 200 -> cached hit on 3rd call
    Mock::given(method("GET"))
        .and(path("/api/collections/entries/records"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/collections/entries/records"))
        .and(query_param("filter", "(alID=154587)"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [{
                "alID": 154587,
                "notes": "Vodes dual audio recommended",
                "expand": {
                    "trs": [
                        {
                            "id": "tr1",
                            "releaseGroup": "Judas",
                            "infoHash": "AABBCCDDEEFF00112233445566778899AABBCCDD",
                            "isBest": false,
                            "dualAudio": false
                        },
                        {
                            "id": "tr2",
                            "releaseGroup": "Judas",
                            "infoHash": "1111111111111111111111111111111111111111",
                            "isBest": true,
                            "dualAudio": true
                        }
                    ]
                }
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    // Mismatched alID response (returns alID=154587 for query alID=999999)
    Mock::given(method("GET"))
        .and(path("/api/collections/entries/records"))
        .and(query_param("filter", "(alID=999999)"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [{
                "alID": 154587,
                "expand": { "trs": [] }
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let seadex = SeaDexClient::new(HttpClientFactory::new_default(), server.uri())
        .unwrap()
        .with_resilience(HttpResilience::with_retry_delays(
            Duration::from_millis(10),
            Duration::from_millis(20),
            0,
        ));
    assert!(seadex.fetch_entry(154587).await.is_err());

    let entry = seadex.fetch_entry(154587).await.unwrap().unwrap();
    // Third call hits in-memory Moka cache (mock expects(1) succeeds!)
    let cached = seadex.fetch_entry(154587).await.unwrap().unwrap();
    assert_eq!(entry, cached);

    // Querying an unrelated alID whose response returns mismatched alID=154587 yields None
    assert!(seadex.fetch_entry(999999).await.unwrap().is_none());

    let parsed = parse_release_name("[Judas] Frieren - 01 [1080p].mkv");
    let infohash_hit = match_release_to_seadex(
        &entry,
        Some("aabbccddeeff00112233445566778899aabbccdd"),
        &parsed,
    )
    .unwrap();
    assert_eq!(infohash_hit.matched_by, "infohash");
    assert!(!infohash_hit.is_best);

    // Group match prefers is_best = true row
    let group_hit = match_release_to_seadex(&entry, None, &parsed).unwrap();
    assert_eq!(group_hit.matched_by, "group");
    assert!(group_hit.is_best);
    assert!(group_hit.dual_audio);
}

#[tokio::test]
async fn quality_sync_trash_and_profilarr_with_token_scoping_etag_and_ssrf_checks() {
    let server = MockServer::start().await;

    // 1. TRaSH mirror with manifest.json, ETag 304, Sonarr anime SourceSpecification + QualityModifierSpecification
    Mock::given(method("GET"))
        .and(path("/trash/manifest.json"))
        .and(header("if-none-match", "\"trash-v1\""))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/trash/manifest.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("ETag", "\"trash-v1\"")
                .set_body_json(serde_json::json!({
                    "custom_formats": ["cf/remux.tier.json"],
                    "profiles": ["profiles/anime%201080p.json"]
                })),
        )
        .mount(&server)
        .await;

    // Verify GitHub bearer token is NOT sent to custom HTTP mirrors!
    Mock::given(method("GET"))
        .and(path("/trash/cf/remux.tier.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "trash_id": "cf-remux-1",
            "name": "Remux Tier",
            "includeCustomFormatWhenRenaming": false,
            "specifications": [
                {
                    "name": "WEBDL",
                    "implementation": "SourceSpecification",
                    "negate": false,
                    "required": false,
                    "fields": { "value": 3 }
                },
                {
                    "name": "REMUX",
                    "implementation": "QualityModifierSpecification",
                    "negate": false,
                    "required": true,
                    "fields": { "value": 5 }
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/trash/profiles/anime%201080p.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "trash_id": "prof-anime-1",
            "name": "Anime 1080p",
            "upgradeAllowed": true,
            "cutoff": "WEB 1080p",
            "minFormatScore": 0,
            "cutoffFormatScore": 1000,
            "minUpgradeFormatScore": 100,
            "items": [
                { "name": "WEB 1080p", "allowed": true, "items": ["WEBDL-1080p", "WEBRip-1080p"] }
            ],
            "formatItems": { "Remux Tier": "cf-remux-1" },
            "formatScores": { "Remux Tier": 1500 }
        })))
        .mount(&server)
        .await;

    // Cross-origin manifest SSRF check
    Mock::given(method("GET"))
        .and(path("/evil/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "custom_formats": ["http://127.0.0.1:9999/secret.json"],
            "profiles": []
        })))
        .mount(&server)
        .await;

    // Profilarr YAML mirror parsed via serde-saphyr
    Mock::given(method("GET"))
        .and(path("/profilarr/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "custom_formats": ["cf/Dual.Audio.yml"],
            "profiles": ["profiles/Compact%20WEB.yml"]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/profilarr/cf/Dual.Audio.yml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "name: Dual Audio\ndescription: Dual Audio track\ninclude_when_renaming: true\nconditions:\n  - name: dual\n    type: release_title\n    pattern: 'dual[ .-]?audio'\n    required: true\n",
        ))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/profilarr/profiles/Compact%20WEB.yml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "name: Compact WEB\nupgrade_allowed: true\ncutoff_quality: WEBDL-1080p\nmin_format_score: 0\ncutoff_format_score: 500\nqualities:\n  - name: WEBDL-1080p\n    allowed: true\ncustom_formats:\n  - name: Dual Audio\n    score: 500\n",
        ))
        .mount(&server)
        .await;

    let sync = QualitySyncClient::new(HttpClientFactory::new_default())
        .with_github_token(Some(SecretString::from("ghp_should_not_leak")));

    let catalog = sync
        .list_catalog_profiles("trash", &format!("{}/trash", server.uri()), "main", "anime")
        .await
        .unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].slug, "anime-1080p");

    let trash_res = sync
        .fetch_sync_bundle(
            "trash",
            &format!("{}/trash", server.uri()),
            "main",
            "anime",
            &[],
            None,
        )
        .await
        .unwrap();
    assert_eq!(trash_res.etag.as_deref(), Some("\"trash-v1\""));
    assert_eq!(trash_res.custom_formats.len(), 1);
    let cf = &trash_res.custom_formats[0];
    // SourceSpecification stays `"source"` while QualityModifierSpecification stays `"quality_modifier"`
    assert_eq!(cf.conditions[0].condition_type, "source");
    // Sonarr SourceSpecification value 3 => WEB-?DL (used because media_type == "anime")
    assert_eq!(cf.conditions[0].pattern, "WEB-?DL");
    assert_eq!(cf.conditions[1].condition_type, "quality_modifier");
    assert_eq!(trash_res.profiles[0].cutoff_quality, "WEBDL-1080p");
    assert_eq!(
        trash_res.profiles[0].format_scores.get("trash:cf-remux-1"),
        Some(&1500)
    );

    // Inspect wiremock requests to verify Authorization header was NOT sent to custom mirror!
    for req in server.received_requests().await.unwrap() {
        assert!(!req.headers.contains_key("authorization"));
    }

    // 304 check
    let not_mod = sync
        .fetch_sync_bundle(
            "trash",
            &format!("{}/trash", server.uri()),
            "main",
            "anime",
            &[],
            trash_res.etag.as_deref(),
        )
        .await
        .unwrap();
    assert!(not_mod.skipped_not_modified);

    // Cross-origin manifest SSRF rejection
    assert!(
        sync.fetch_sync_bundle(
            "trash",
            &format!("{}/evil", server.uri()),
            "main",
            "movies",
            &[],
            None,
        )
        .await
        .is_err()
    );

    // Profilarr sync via serde-saphyr
    let prof_res = sync
        .fetch_sync_bundle(
            "profilarr",
            &format!("{}/profilarr", server.uri()),
            "main",
            "series",
            &[],
            None,
        )
        .await
        .unwrap();
    assert_eq!(prof_res.custom_formats[0].external_id, "profilarr:dual-audio");
    assert_eq!(
        prof_res.profiles[0]
            .format_scores
            .get("profilarr:dual-audio"),
        Some(&500)
    );

    // Pure helpers & parse_raw_payload
    assert_eq!(
        map_trash_implementation("QualityModifierSpecification"),
        "quality_modifier"
    );
    assert_eq!(
        map_arr_numeric_field("SourceSpecification", &serde_json::Number::from(3), true).as_deref(),
        Some("WEB-?DL")
    );
    assert_eq!(
        slug_from_url("https://example.com/cf/Dual.Audio.yml?raw=1", "fallback"),
        "dual-audio"
    );
    let parsed_raw = QualitySyncClient::parse_raw_payload(
        "profilarr",
        "anime",
        "name: Uncensored\nconditions:\n  - name: uncen\n    type: release_title\n    pattern: uncen\n",
    )
    .unwrap();
    assert!(matches!(parsed_raw, ParsedRawPayload::CustomFormat(_)));
}

#[tokio::test]
async fn bad_groups_feed_supports_trash_dictionarry_both_custom_and_ssrf_block() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/trash_lq.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "specifications": [
                { "name": "YTS", "implementation": "ReleaseGroupSpecification" },
                { "name": "Ignore Spaces Name", "implementation": "ReleaseGroupSpecification" }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/dictionarry.yml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "conditions:\n  - type: release_group\n    name: MeGusta\n  - type: release_title\n    name: NotAGroup\n",
        ))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/custom_groups.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "# comment\nPSA, GalaxyRG\nBONE\n",
        ))
        .mount(&server)
        .await;

    let http = HttpClientFactory::new_default();
    let trash_urls = [format!("{}/trash_lq.json", server.uri())];
    let trash_refs: Vec<&str> = trash_urls.iter().map(String::as_str).collect();
    let dict_url = format!("{}/dictionarry.yml", server.uri());

    let both = fetch_bad_groups_feed(
        &http,
        "both",
        None,
        BadGroupsFeedOverrides {
            trash_urls: Some(&trash_refs),
            dictionarry_url: Some(&dict_url),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(both.groups, vec!["MeGusta", "YTS"]);
    assert!(both.warnings.is_empty());

    let custom = fetch_bad_groups_feed(
        &http,
        "custom",
        Some(&format!("{}/custom_groups.txt", server.uri())),
        BadGroupsFeedOverrides::default(),
    )
    .await
    .unwrap();
    assert_eq!(custom.groups, vec!["BONE", "GalaxyRG", "PSA"]);

    // SSRF blocked on custom URL
    assert!(
        fetch_bad_groups_feed(
            &http,
            "custom",
            Some("http://169.254.169.254/groups.txt"),
            BadGroupsFeedOverrides::default(),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn quality_sync_manifest_traversal_redirect_and_etag_poisoning_guards() {
    let server = MockServer::start().await;
    let fast_resilience = HttpResilience::with_retry_delays(
        Duration::from_millis(5),
        Duration::from_millis(10),
        0,
    );
    let sync = QualitySyncClient::new(HttpClientFactory::new_default())
        .with_resilience(fast_resilience)
        .with_github_token(Some(SecretString::from("ghp_secret_token")));

    // 1. Custom manifest rejects raw.githubusercontent.com (http and https) & .. traversal
    Mock::given(method("GET"))
        .and(path("/leak-raw/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "custom_formats": ["https://raw.githubusercontent.com/org/private/main/cf.json"],
            "profiles": []
        })))
        .mount(&server)
        .await;
    assert!(
        sync.fetch_sync_bundle("trash", &format!("{}/leak-raw", server.uri()), "main", "movies", &[], None)
            .await
            .is_err()
    );

    Mock::given(method("GET"))
        .and(path("/leak-http-raw/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "custom_formats": ["http://raw.githubusercontent.com/org/repo/main/cf.json"],
            "profiles": []
        })))
        .mount(&server)
        .await;
    assert!(
        sync.fetch_sync_bundle("trash", &format!("{}/leak-http-raw", server.uri()), "main", "movies", &[], None)
            .await
            .is_err()
    );

    Mock::given(method("GET"))
        .and(path("/traversal/repo/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "custom_formats": ["../../admin/secret.json"],
            "profiles": []
        })))
        .mount(&server)
        .await;
    assert!(
        sync.fetch_sync_bundle("trash", &format!("{}/traversal/repo", server.uri()), "main", "movies", &[], None)
            .await
            .is_err()
    );

    // 2. HTTP 302 redirect on custom mirror rejected (no-redirect client)
    Mock::given(method("GET"))
        .and(path("/redir/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "custom_formats": ["cf/a.json"],
            "profiles": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/redir/cf/a.json"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "http://127.0.0.1:9999/internal"))
        .mount(&server)
        .await;
    assert!(
        sync.fetch_sync_bundle("trash", &format!("{}/redir", server.uri()), "main", "movies", &[], None)
            .await
            .is_err()
    );

    // 3. Partial fetch failure clears ETag (no ETag poisoning)
    Mock::given(method("GET"))
        .and(path("/partial/manifest.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("ETag", "\"etag-bad\"")
                .set_body_json(serde_json::json!({
                    "custom_formats": ["cf/ok.json", "cf/fail.json"],
                    "profiles": []
                })),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/partial/cf/ok.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "trash_id": "cf-ok",
            "name": "OK",
            "specifications": [{
                "name": "MinSizeOnly",
                "implementation": "SizeSpecification",
                "fields": { "min": 5.0 }
            }],
            "trash_scores": { "sqp-1": 2500, "default": 100 }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/partial/cf/fail.json"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let partial = sync
        .fetch_sync_bundle("trash", &format!("{}/partial", server.uri()), "main", "movies", &[], None)
        .await
        .unwrap();
    assert!(partial.etag.is_none());
    assert_eq!(partial.custom_formats.len(), 1);
    assert_eq!(partial.custom_formats[0].conditions[0].pattern, "5..");

    // 3. Manifest traversal guards: absolute URL escaping repo prefix, percent-encoded %2e%2e, invalid branch
    Mock::given(method("GET"))
        .and(path("/subrepo/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "profiles": [format!("{}/other/profile.json", server.uri())],
            "custom_formats": []
        })))
        .mount(&server)
        .await;
    assert!(
        sync.fetch_sync_bundle(
            "trash",
            &format!("{}/subrepo", server.uri()),
            "main",
            "movies",
            &[],
            None,
        )
        .await
        .is_err()
    );

    Mock::given(method("GET"))
        .and(path("/encrepo/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "profiles": ["%2e%2e/secret.json"],
            "custom_formats": []
        })))
        .mount(&server)
        .await;
    assert!(
        sync.fetch_sync_bundle(
            "trash",
            &format!("{}/encrepo", server.uri()),
            "main",
            "movies",
            &[],
            None,
        )
        .await
        .is_err()
    );

    assert!(
        sync.fetch_sync_bundle(
            "trash",
            "https://github.com/TRaSH-Guides/Guides",
            "../evil",
            "movies",
            &[],
            None,
        )
        .await
        .is_err()
    );

}

#[tokio::test]
async fn trash_and_profilarr_scoring_mapping_and_payload_validation() {
    let server = MockServer::start().await;
    let fast_resilience = HttpResilience::with_retry_delays(
        Duration::from_millis(5),
        Duration::from_millis(10),
        0,
    );
    let sync = QualitySyncClient::new(HttpClientFactory::new_default())
        .with_resilience(fast_resilience)
        .with_github_token(Some(SecretString::from("ghp_secret_token")));

    // 4. TRaSH trash_score_set + trash_scores fallback, quality alias merge + declared ordering
    Mock::given(method("GET"))
        .and(path("/upstream/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "custom_formats": ["cf/dts.json"],
            "profiles": ["profiles/sqp.json"]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/upstream/cf/dts.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "trash_id": "cf-dts",
            "name": "DTS-X",
            "specifications": [{
                "name": "French",
                "implementation": "LanguageSpecification",
                "required": true,
                "fields": { "value": 2 }
            }],
            "trash_scores": { "sqp-1": 2500, "default": 500 }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/upstream/profiles/sqp.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "trash_id": "prof-sqp",
            "name": "SQP-1",
            "cutoff": "WEBDL-1080p",
            "trash_score_set": "sqp-1",
            "items": [
                { "name": "WEBDL-1080p", "allowed": true },
                { "name": "Bluray-1080p", "allowed": true },
                { "name": "DVD", "allowed": true },
                { "name": "SDTV", "allowed": false }
            ],
            "formatItems": { "DTS-X": "cf-dts" }
        })))
        .mount(&server)
        .await;

    let upstream = sync
        .fetch_sync_bundle(
            "trash",
            &format!("{}/upstream", server.uri()),
            "main",
            "movies",
            &[],
            None,
        )
        .await
        .unwrap();
    assert_eq!(upstream.profiles[0].format_scores.get("trash:cf-dts"), Some(&2500));
    assert_eq!(upstream.profiles[0].qualities[0].name, "WEBDL-1080p");
    let sd = upstream.profiles[0]
        .qualities
        .iter()
        .find(|q| q.name == "SD")
        .unwrap();
    assert!(sd.allowed);

    // 5. parse_raw_payload rejects bare objects lacking profile fields
    assert!(QualitySyncClient::parse_raw_payload("trash", "movies", r#"{"trash_id":"x","name":"x"}"#).is_err());
    assert!(QualitySyncClient::parse_raw_payload("profilarr", "movies", "name: x\n").is_err());

    // 4. TRaSH numeric source/modifier mapping + formatScores layering over formatItems
    let Ok(ParsedRawPayload::CustomFormat(sonarr_remux)) = QualitySyncClient::parse_raw_payload(
        "trash",
        "tv",
        r#"{"trash_id":"cf-r","name":"Sonarr Remux","specifications":[{"name":"Remux","implementation":"SourceSpecification","negate":false,"required":true,"fields":{"value":7}}]}"#,
    ) else {
        panic!("expected CustomFormat");
    };
    assert_eq!(sonarr_remux.conditions[0].condition_type, "quality_modifier");
    assert_eq!(sonarr_remux.conditions[0].pattern, "REMUX");

    let Ok(ParsedRawPayload::CustomFormat(radarr_scr)) = QualitySyncClient::parse_raw_payload(
        "trash",
        "movies",
        r#"{"trash_id":"cf-s","name":"Screener","specifications":[{"name":"Scr","implementation":"QualityModifierSpecification","negate":false,"required":true,"fields":{"value":2}}]}"#,
    ) else {
        panic!("expected CustomFormat");
    };
    assert_eq!(radarr_scr.conditions[0].condition_type, "release_title");
    assert!(radarr_scr.conditions[0].pattern.contains("SCREENER"));

    Mock::given(method("GET"))
        .and(path("/layer/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "profiles": ["profiles/p1.json"],
            "custom_formats": ["cf/a.json", "cf/b.json"]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/layer/profiles/p1.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "trash_id": "p-1",
            "name": "Layered",
            "cutoff": "Bluray-1080p",
            "items": [{ "name": "Bluray-1080p", "allowed": true }],
            "formatItems": { "CF A": "cf-a", "CF B": "cf-b" },
            "formatScores": { "CF A": 999 }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/layer/cf/a.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "trash_id": "cf-a",
            "name": "CF A",
            "trash_scores": { "default": 100 },
            "specifications": [{ "name": "A", "implementation": "ReleaseTitleSpecification", "fields": { "value": "A" } }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/layer/cf/b.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "trash_id": "cf-b",
            "name": "CF B",
            "trash_scores": { "default": 250 },
            "specifications": [{ "name": "B", "implementation": "ReleaseTitleSpecification", "fields": { "value": "B" } }]
        })))
        .mount(&server)
        .await;

    let layered = sync
        .fetch_sync_bundle(
            "trash",
            &format!("{}/layer", server.uri()),
            "main",
            "movies",
            &[],
            None,
        )
        .await
        .unwrap();
    assert_eq!(layered.profiles[0].format_scores.get("trash:cf-a"), Some(&999));
    assert_eq!(layered.profiles[0].format_scores.get("trash:cf-b"), Some(&250));

    // 5. Profilarr required missing pattern fails closed & inverted/negative float bounds sanitize
    assert!(
        QualitySyncClient::parse_raw_payload(
            "profilarr",
            "movies",
            "name: Broken\nconditions:\n  - name: EmptyReq\n    type: release_title\n    required: true\n",
        )
        .is_err()
    );
    let Ok(ParsedRawPayload::QualityProfile(prof_bounds)) = QualitySyncClient::parse_raw_payload(
        "profilarr",
        "movies",
        "name: Bounds\ncutoff_quality: Bluray-1080p\nqualities:\n  - name: Bluray-1080p\n    allowed: true\n    min_mb_per_min: 50.0\n    max_mb_per_min: 10.0\n  - name: WEB-1080p\n    allowed: true\n    min_mb_per_min: -5.0\n",
    ) else {
        panic!("expected QualityProfile");
    };
    let br = prof_bounds
        .qualities
        .iter()
        .find(|q| q.name == "Bluray-1080p")
        .unwrap();
    assert_eq!(br.min_mb_per_min, Some(50.0));
    assert_eq!(br.max_mb_per_min, None);
    let web = prof_bounds
        .qualities
        .iter()
        .find(|q| q.name == "WEBDL-1080p")
        .unwrap();
    assert_eq!(web.min_mb_per_min, None);
}

#[tokio::test]
async fn seadex_redirect_guard_and_bad_groups_feed_resilience() {
    let server = MockServer::start().await;

    // 6. Bad groups skips negate=true, deduplicates case-insensitively, and errors when all feeds fail
    let tg = extract_groups_from_trash_json(
        r#"{"specifications":[
            {"name":"YTS","implementation":"ReleaseGroupSpecification","negate":false},
            {"name":"yts","implementation":"ReleaseGroupSpecification","negate":false},
            {"name":"ExceptionGroup","implementation":"ReleaseGroupSpecification","negate":true}
        ]}"#,
    );
    assert_eq!(tg, vec!["YTS"]);
    let dg = extract_groups_from_dictionarry_yaml(
        "conditions:\n  - type: release_group\n    name: MeGusta\n    negate: false\n  - type: release_group\n    name: GoodGrp\n    negate: true\n",
    );
    assert_eq!(dg, vec!["MeGusta"]);

    Mock::given(method("GET"))
        .and(path("/outage.json"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    assert!(
        fetch_bad_groups_feed(
            &HttpClientFactory::new_default(),
            "custom",
            Some(&format!("{}/outage.json", server.uri())),
            BadGroupsFeedOverrides::default(),
        )
        .await
        .is_err()
    );

    // 1. SeaDexClient blocks 302 redirects
    Mock::given(method("GET"))
        .and(path("/seadex-redir/api/collections/entries/records"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", "http://169.254.169.254/latest"),
        )
        .mount(&server)
        .await;
    let seadex = SeaDexClient::new(
        HttpClientFactory::new_default(),
        format!("{}/seadex-redir", server.uri()),
    )
    .unwrap();
    assert!(seadex.fetch_entry(154587).await.is_err());

    // 2. fetch_bad_groups_feed fails when HTTP 200 body fails JSON parsing (succeeded_parses == 0)
    Mock::given(method("GET"))
        .and(path("/html-error.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>maintenance</html>"))
        .mount(&server)
        .await;
    assert!(
        fetch_bad_groups_feed(
            &HttpClientFactory::new_default(),
            "trash",
            None,
            BadGroupsFeedOverrides {
                trash_urls: Some(&[&format!("{}/html-error.json", server.uri())]),
                dictionarry_url: None,
                ..Default::default()
            },
        )
        .await
        .is_err()
    );

}

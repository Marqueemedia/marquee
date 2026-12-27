//! Unit and regression tests for `quality_sync::sync`.
//!
//! Covers host/segment validation, TRaSH & Profilarr parsing, `regex_patterns` resolution,
//! slug hashing, ETag clearing on partial `regex_patterns` failure, and raw payload size caps.

use super::fetch::{is_github_host, is_safe_manifest_segment};
use super::*;

#[test]
fn github_host_rejects_embedded_credentials_and_http() {
    assert!(is_github_host("https://api.github.com/repos/a/b"));
    assert!(is_github_host(
        "https://raw.githubusercontent.com/a/b/main/x.json"
    ));
    assert!(!is_github_host("http://api.github.com/repos/a/b"));
    assert!(!is_github_host(
        "https://user:pass@api.github.com/repos/a/b"
    ));
    assert!(!is_github_host("https://evil.example.com/repos/a/b"));
}

#[test]
fn manifest_segment_rejects_traversal_and_control_chars() {
    assert!(is_safe_manifest_segment("profile-1.yml"));
    assert!(!is_safe_manifest_segment(".."));
    assert!(!is_safe_manifest_segment("%2e%2e"));
    assert!(!is_safe_manifest_segment("bad\nfile.yml"));
    assert!(!is_safe_manifest_segment("bad%0afile.yml"));
}

#[test]
fn trash_language_except_language_emits_language_except_and_maps_radarr_sonarr_tables() {
    let not_english_json = r#"{
        "trash_id": "lang-not-en",
        "name": "Language: Not English",
        "trash_scores": { "default": -10000 },
        "specifications": [
            {
                "name": "Not English Language",
                "implementation": "LanguageSpecification",
                "negate": false,
                "required": true,
                "fields": { "value": 1, "exceptLanguage": true }
            },
            {
                "name": "Double Negated",
                "implementation": "LanguageSpecification",
                "negate": true,
                "required": false,
                "fields": { "value": 2, "exceptLanguage": true }
            }
        ]
    }"#;
    let ParsedRawPayload::CustomFormat(cf) =
        QualitySyncClient::parse_raw_payload("trash", "movie", not_english_json).unwrap()
    else {
        panic!("expected CustomFormat");
    };
    assert_eq!(cf.conditions[0].condition_type, "language_except");
    assert_eq!(cf.conditions[0].pattern, "English");
    assert!(
        !cf.conditions[0].negate,
        "exceptLanguage=true with negate=false must emit language_except without flipping negate"
    );
    assert_eq!(cf.conditions[1].condition_type, "language_except");
    assert!(
        cf.conditions[1].negate,
        "exceptLanguage=true with negate=true must preserve negate=true"
    );
    assert_eq!(cf.trash_scores.get("default"), Some(&-10000));

    assert_eq!(
        map_arr_numeric_field(
            "LanguageSpecification",
            &serde_json::Number::from(13),
            false
        ),
        Some("Vietnamese".to_string())
    );
    assert_eq!(
        map_arr_numeric_field(
            "LanguageSpecification",
            &serde_json::Number::from(20),
            false
        ),
        Some("Greek".to_string())
    );
    assert_eq!(
        map_arr_numeric_field(
            "LanguageSpecification",
            &serde_json::Number::from(27),
            false
        ),
        Some("Romanian".to_string())
    );
    assert_eq!(
        map_arr_numeric_field(
            "LanguageSpecification",
            &serde_json::Number::from(27),
            true
        ),
        Some("Hindi".to_string())
    );
    assert_eq!(
        map_arr_numeric_field(
            "LanguageSpecification",
            &serde_json::Number::from(35),
            true
        ),
        Some("Romanian".to_string())
    );
    assert_eq!(
        map_arr_numeric_field(
            "LanguageSpecification",
            &serde_json::Number::from(44),
            false
        ),
        Some("Indonesian".to_string())
    );
}

#[test]
fn real_dictionarry_profilarr_yaml_cf_and_profile_parse_faithfully() {
    let cf_yaml = r#"
name: 2160p Remux Freeleech
description: Real Dictionarry-Hub typed conditions fixture
include_when_renaming: false
conditions:
  - name: 2160p
    type: resolution
    resolution: 2160p
    negate: false
    required: true
  - name: BluRay
    type: source
    source: bluray
    negate: false
    required: true
  - name: Remux
    type: quality_modifier
    quality_modifier: remux
    negate: false
    required: true
  - name: Not French
    type: language
    language: French
    exceptLanguage: true
    negate: false
    required: true
  - name: Freeleech
    type: indexer_flag
    flag: G_Freeleech
    negate: false
    required: false
  - name: Size Bounds
    type: size
    min: 20
    max: 120
    negate: false
    required: false
"#;
    let ParsedRawPayload::CustomFormat(cf) =
        QualitySyncClient::parse_raw_payload("profilarr", "movie", cf_yaml).unwrap()
    else {
        panic!("expected CustomFormat");
    };
    assert_eq!(cf.conditions.len(), 6);
    assert_eq!(cf.conditions[0].condition_type, "resolution");
    assert_eq!(cf.conditions[0].pattern, "2160p");
    assert_eq!(cf.conditions[1].condition_type, "source");
    assert_eq!(cf.conditions[1].pattern, "BluRay");
    assert_eq!(cf.conditions[2].condition_type, "quality_modifier");
    assert_eq!(cf.conditions[2].pattern, "REMUX");
    assert_eq!(cf.conditions[3].condition_type, "language_except");
    assert_eq!(cf.conditions[3].pattern, "French");
    assert!(!cf.conditions[3].negate);
    assert_eq!(cf.conditions[4].condition_type, "indexer_flag");
    assert_eq!(cf.conditions[4].pattern, "G_Freeleech");
    assert_eq!(cf.conditions[5].condition_type, "size");
    assert_eq!(cf.conditions[5].pattern, "20..120");

    let prof_yaml = r#"
name: 1080p Balanced
upgrades_allowed: true
min_custom_format_score: -500
upgrade_until_score: 2500
min_score_increment: 10
upgrade_until:
  id: 7
  name: Bluray-1080p
qualities:
  - id: 7
    name: Bluray-1080p
    allowed: true
  - id: -1
    name: WEB 1080p
    allowed: true
    qualities:
      - id: 3
        name: WEBDL-1080p
      - id: 12
        name: WEBRip-1080p
custom_formats:
  - name: Shared HDR
    score: 500
custom_formats_radarr:
  - name: IMAX Enhanced
    score: 800
custom_formats_sonarr:
  - name: Season Pack
    score: 600
"#;
    let ParsedRawPayload::QualityProfile(movie_prof) =
        QualitySyncClient::parse_raw_payload("profilarr", "movie", prof_yaml).unwrap()
    else {
        panic!("expected QualityProfile");
    };
    assert!(movie_prof.upgrade_allowed);
    assert_eq!(movie_prof.cutoff_quality, "Bluray-1080p");
    assert_eq!(movie_prof.min_format_score, -500);
    assert_eq!(movie_prof.cutoff_format_score, 2500);
    assert_eq!(movie_prof.min_upgrade_increment, 10);
    assert_eq!(
        movie_prof.format_scores.get("profilarr:shared-hdr"),
        Some(&500)
    );
    assert_eq!(
        movie_prof.format_scores.get("profilarr:imax-enhanced"),
        Some(&800)
    );
    assert!(
        !movie_prof
            .format_scores
            .contains_key("profilarr:season-pack")
    );

    let ParsedRawPayload::QualityProfile(tv_prof) =
        QualitySyncClient::parse_raw_payload("profilarr", "series", prof_yaml).unwrap()
    else {
        panic!("expected QualityProfile");
    };
    assert_eq!(
        tv_prof.format_scores.get("profilarr:season-pack"),
        Some(&600)
    );
    assert!(
        !tv_prof
            .format_scores
            .contains_key("profilarr:imax-enhanced")
    );
}

#[test]
fn mapper_merge_tier_entry_repositions_promoted_alias_tiers() {
    use super::mapper::merge_tier_entry;
    use std::collections::BTreeMap;

    let mut order = Vec::new();
    let mut map = BTreeMap::new();
    merge_tier_entry(&mut order, &mut map, "Bluray-1080p".to_string(), false, None, None, None);
    merge_tier_entry(&mut order, &mut map, "Remux-1080p".to_string(), true, None, None, None);
    merge_tier_entry(
        &mut order,
        &mut map,
        "Bluray-1080p".to_string(),
        true,
        Some(10.0),
        Some(80.0),
        None,
    );
    assert_eq!(order, vec!["Remux-1080p", "Bluray-1080p"]);
    assert!(map["Bluray-1080p"].allowed);
    assert_eq!(map["Bluray-1080p"].min_mb_per_min, Some(10.0));
}

#[test]
fn slugify_hashes_non_ascii_names_deterministically() {
    use super::mapper::slugify;

    let s1 = slugify("日本語プロファイル");
    let s2 = slugify("日本語プロファイル");
    let s3 = slugify("한국어 프로필");
    assert!(s1.starts_with("u-"));
    assert_eq!(s1, s2);
    assert_ne!(s1, s3);
}

#[test]
fn trash_indexer_flag_branches_between_radarr_and_sonarr() {
    let cf_json = r#"{
        "trash_id": "flag-freeleech",
        "name": "Freeleech Flag",
        "includeCustomFormatWhenRenaming": false,
        "specifications": [
            {
                "name": "Flag 8",
                "implementation": "IndexerFlagSpecification",
                "negate": false,
                "required": true,
                "fields": { "value": 8 }
            }
        ]
    }"#;
    let movie = QualitySyncClient::parse_raw_payload("trash", "movie", cf_json).unwrap();
    let tv = QualitySyncClient::parse_raw_payload("trash", "series", cf_json).unwrap();
    let ParsedRawPayload::CustomFormat(mcf) = movie else {
        panic!("expected cf")
    };
    let ParsedRawPayload::CustomFormat(tcf) = tv else {
        panic!("expected cf")
    };
    assert_eq!(mcf.conditions[0].condition_type, "indexer_flag");
    assert_eq!(tcf.conditions[0].condition_type, "indexer_flag");
    assert_eq!(mcf.conditions[0].pattern, "PTP_Golden");
    assert_eq!(tcf.conditions[0].pattern, "G_Internal");
}

#[test]
fn profilarr_regex_patterns_lookup_resolves_logical_name() {
    use super::dto::ProfilarrCustomFormat;
    use super::mapper::convert_profilarr_cf;
    use std::collections::HashMap;

    let cf: ProfilarrCustomFormat = serde_saphyr::from_str(
        r#"
name: Resolved Pattern CF
conditions:
  - name: Tier 1
    type: release_group
    pattern: my_logical_group
    negate: false
    required: true
"#,
    )
    .unwrap();
    let patterns =
        HashMap::from([("my_logical_group".to_string(), "^(?:NTb|FLUX)$".to_string())]);
    let converted = convert_profilarr_cf(&cf, "profilarr:test", &patterns).unwrap();
    assert_eq!(converted.conditions.len(), 1);
    assert_eq!(converted.conditions[0].pattern, "^(?:NTb|FLUX)$");
}

#[test]
fn parse_raw_payload_rejects_oversized_payloads() {
    let huge = "a".repeat(256 * 1024 + 1);
    let err = QualitySyncClient::parse_raw_payload("trash", "movie", &huge).unwrap_err();
    assert!(err.to_string().contains("exceeds maximum size"));
}

#[tokio::test]
async fn profilarr_regex_pattern_fetch_failure_clears_etag_and_skips_profiles() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/manifest.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"etag-v1\"")
                .set_body_json(serde_json::json!({
                    "profiles": ["p1.yml"],
                    "custom_formats": ["cf1.yml"],
                    "regex_patterns": ["missing.yml"]
                })),
        )
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/p1.yml"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(
                "name: Test\nqualities:\n  - id: 7\n    name: Bluray-1080p\n    allowed: true\n",
            ),
        )
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/cf1.yml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "name: CF1\nconditions:\n  - name: R\n    type: resolution\n    resolution: 1080p\n    required: true\n",
        ))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/missing.yml"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let client = QualitySyncClient::new(crate::http::HttpClientFactory::new_default());
    let manifest_url = server.uri();
    let res = client
        .fetch_sync_bundle("profilarr", &manifest_url, "main", "movie", &[], None)
        .await
        .unwrap();

    assert!(
        res.etag.is_none(),
        "etag must be cleared on regex_pattern fetch failure"
    );
    assert!(
        res.profiles.is_empty(),
        "profiles must be skipped on regex_pattern fetch failure"
    );
}

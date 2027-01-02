//! Unit and `wiremock` integration tests for `marquee-integrations::arr_import`.
//!
//! Covers live `*arr` array-shaped CF specs, Radarr v5 vs. Sonarr v4 ID divergence,
//! `exceptLanguage` -> `language_except`, `ReleaseTypeSpecification`, quality profile
//! cutoff/definition mapping, Sonarr v3/v4 release profiles, naming validation, media file
//! provenance, Docker path remapping, full `inspect()`/`fetch_core_snapshot()` flows, and
//! SSRF/redirect/secret-redaction invariants.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use marquee_domain::naming::{ColonReplacement, MultiEpisodeStyle};
use marquee_domain::{EpisodeTitleRequired, PropersRepacksPolicy};
use secrecy::SecretString;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::http::HttpClientFactory;

use super::{
    ArrCfSpecification, ArrConnectionSummary, ArrCustomFormat, ArrFileQuality, ArrImportClient,
    ArrIndexerFlags, ArrLanguageRef, ArrMediaInfo, ArrMediaManagementConfig, ArrNamingConfig,
    ArrQualityDefinition, ArrQualityProfile, ArrQualityProfileItem, ArrQualityRef,
    ArrQualityRevision, ArrReleaseProfile, ArrSourceKind, ArrSpecFields,
    count_prowlarr_managed_indexers, decode_indexer_flags_bitmask, map_arr_custom_format,
    map_arr_media_file_fields, map_arr_naming_and_management, map_arr_quality_profile,
    map_arr_release_profile, normalize_arr_minimum_availability, remap_arr_folder_path,
    validate_arr_relative_path,
    ArrDownloadClient, ArrFetchOptions, ArrHistoryRecord, ArrHistoryWindow, ArrImportList,
    ArrIndexer, ArrNotification, MappedArrConnectionOutcome, MappedArrIndexerOutcome,
    is_arr_masked_secret, map_arr_connection, map_arr_download_client, map_arr_history_record,
    map_arr_import_list, map_arr_indexer,
};

#[test]
fn cf_mapping_handles_live_array_fields_divergence_except_language_and_release_type() {
    let radarr_cf: ArrCustomFormat = serde_json::from_value(json!({
        "id": 10,
        "name": "Non-English & BluRay",
        "includeCustomFormatWhenRenaming": true,
        "specifications": [
            {
                "name": "Not English",
                "implementation": "LanguageSpecification",
                "negate": false,
                "required": true,
                "fields": [
                    { "name": "value", "value": 1 },
                    { "name": "exceptLanguage", "value": true }
                ]
            },
            {
                "name": "Source BluRay",
                "implementation": "SourceSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": 9 }]
            },
            {
                "name": "Unknown Optional",
                "implementation": "FutureCustomSpec",
                "negate": false,
                "required": false,
                "fields": [{ "name": "value", "value": "x" }]
            }
        ]
    }))
    .expect("deserialize live Radarr CF");

    let (mapped, warnings) =
        map_arr_custom_format(&radarr_cf, ArrSourceKind::Radarr).expect("map radarr cf");
    assert_eq!(mapped.source_id, 10);
    assert!(mapped.include_when_renaming);
    assert_eq!(mapped.conditions.len(), 2);
    assert_eq!(mapped.conditions[0].condition_type, "language_except");
    assert_eq!(mapped.conditions[0].pattern, "English");
    assert_eq!(mapped.conditions[1].condition_type, "source");
    assert_eq!(mapped.conditions[1].pattern, "BluRay");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("FutureCustomSpec"));

    // Sonarr v4 SourceSpecification ID 6 = BluRay, ReleaseTypeSpecification ID 3 = season_pack.
    let sonarr_cf: ArrCustomFormat = serde_json::from_value(json!({
        "id": 22,
        "name": "Season Pack BluRay",
        "includeCustomFormatWhenRenaming": false,
        "specifications": [
            {
                "name": "Source BluRay",
                "implementation": "SourceSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": 6 }]
            },
            {
                "name": "Season Pack",
                "implementation": "ReleaseTypeSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": 3 }]
            }
        ]
    }))
    .expect("deserialize live Sonarr CF");
    let (sonarr_mapped, s_warns) =
        map_arr_custom_format(&sonarr_cf, ArrSourceKind::Sonarr).expect("map sonarr cf");
    assert!(s_warns.is_empty());
    assert_eq!(sonarr_mapped.conditions[0].pattern, "BluRay");
    assert_eq!(sonarr_mapped.conditions[1].condition_type, "release_type");
    assert_eq!(sonarr_mapped.conditions[1].pattern, "season_pack");

    // Unmapped required spec must fail the CF cleanly.
    let bad_cf = ArrCustomFormat {
        id: 99,
        name: "Broken CF".to_string(),
        include_custom_format_when_renaming: false,
        specifications: vec![ArrCfSpecification {
            name: "Unsupported".to_string(),
            implementation: "MysterySpec".to_string(),
            negate: false,
            required: true,
            fields: ArrSpecFields::Null,
        }],
    };
    let err = map_arr_custom_format(&bad_cf, ArrSourceKind::Radarr).unwrap_err();
    assert!(err.contains("MysterySpec"));
}

#[test]
fn quality_profile_resolves_group_cutoff_definitions_clamping_and_warnings() {
    let defs = vec![
        ArrQualityDefinition {
            id: 1,
            quality: ArrQualityRef {
                id: 7,
                name: "Bluray-1080p".to_string(),
                ..Default::default()
            },
            title: "Bluray-1080p".to_string(),
            min_size: Some(25.0),
            max_size: Some(250.0),
            preferred_size: Some(150.0),
        },
        ArrQualityDefinition {
            id: 2,
            quality: ArrQualityRef {
                id: 3,
                name: "WEBDL-1080p".to_string(),
                ..Default::default()
            },
            title: "WEBDL-1080p".to_string(),
            min_size: Some(0.0),
            max_size: Some(2000.0), // sentinel for unlimited
            preferred_size: None,
        },
    ];
    let profile = ArrQualityProfile {
        id: 4,
        name: "HD Bluray + WEB".to_string(),
        upgrade_allowed: true,
        cutoff: 1002, // group ID!
        items: vec![
            ArrQualityProfileItem {
                id: None,
                name: None,
                quality: Some(ArrQualityRef {
                    id: 2,
                    name: "DVD".to_string(),
                    ..Default::default()
                }),
                items: vec![],
                allowed: false,
            },
            ArrQualityProfileItem {
                id: Some(1002),
                name: Some("WEB 1080p".to_string()),
                quality: None,
                items: vec![ArrQualityProfileItem {
                    id: None,
                    name: None,
                    quality: Some(ArrQualityRef {
                        id: 3,
                        name: "WEBDL-1080p".to_string(),
                        ..Default::default()
                    }),
                    items: vec![],
                    allowed: true,
                }],
                allowed: true,
            },
            ArrQualityProfileItem {
                id: None,
                name: None,
                quality: Some(ArrQualityRef {
                    id: 7,
                    name: "Bluray-1080p".to_string(),
                    ..Default::default()
                }),
                items: vec![],
                allowed: true,
            },
        ],
        min_format_score: 0,
        cutoff_format_score: 10000,
        min_upgrade_format_score: 0, // should clamp to 1
        format_items: vec![serde_json::from_value(json!({
            "format": 10,
            "name": "Remux Tier 01",
            "score": 1800
        }))
        .unwrap()],
        language: Some(ArrLanguageRef {
            id: 1,
            name: "English".to_string(),
        }),
    };

    let (mapped, warnings) = map_arr_quality_profile(&profile, &defs, ArrSourceKind::Radarr);
    assert_eq!(mapped.cutoff_quality, "WEBDL-1080p");
    assert_eq!(mapped.min_upgrade_increment, 1);
    assert_eq!(mapped.preferred_language.as_deref(), Some("English"));
    assert_eq!(mapped.format_scores.get(&10), Some(&1800));

    let bluray = mapped
        .qualities
        .iter()
        .find(|q| q.name == "Bluray-1080p")
        .unwrap();
    assert_eq!(bluray.min_mb_per_min, Some(25.0));
    assert_eq!(bluray.max_mb_per_min, Some(250.0));

    let webdl = mapped
        .qualities
        .iter()
        .find(|q| q.name == "WEBDL-1080p")
        .unwrap();
    assert_eq!(webdl.min_mb_per_min, None);
    assert_eq!(webdl.max_mb_per_min, None);
    assert_eq!(webdl.group.as_deref(), Some("WEB 1080p"));

    assert!(warnings.iter().any(|w| w.contains("collapsed SD")));
    assert!(warnings.iter().any(|w| w.contains("clamped minUpgradeFormatScore")));
    assert!(warnings.iter().any(|w| w.contains("preferred_language")));
}

#[test]
fn release_profiles_support_v3_comma_strings_and_v4_arrays() {
    let v3: ArrReleaseProfile = serde_json::from_value(json!({
        "id": 1,
        "enabled": true,
        "required": "x265, HEVC",
        "ignored": "CAM, TS",
        "indexerId": 3,
        "tags": [7],
        "preferred": [{ "key": "NTb", "value": 100 }]
    }))
    .expect("deserialize v3 release profile");
    let (mapped, warnings) = map_arr_release_profile(&v3);
    assert_eq!(mapped.required, vec!["x265", "HEVC"]);
    assert_eq!(mapped.ignored, vec!["CAM", "TS"]);
    assert_eq!(mapped.source_indexer_id, Some(3));
    assert_eq!(mapped.source_tag_ids, vec![7]);
    assert_eq!(mapped.media_type, "series");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("preferred"));

    let v4: ArrReleaseProfile = serde_json::from_value(json!({
        "id": 2,
        "name": "TRaSH Anime",
        "enabled": false,
        "required": ["Dual Audio"],
        "ignored": ["Dub"],
        "indexerId": 0,
        "tags": []
    }))
    .expect("deserialize v4 release profile");
    let (mapped4, w4) = map_arr_release_profile(&v4);
    assert_eq!(mapped4.name, "TRaSH Anime");
    assert!(!mapped4.enabled);
    assert_eq!(mapped4.source_indexer_id, None);
    assert!(w4.is_empty());
}

#[test]
fn naming_and_media_management_deserializes_ints_strings_and_warns_on_unsupported_tokens() {
    let naming: ArrNamingConfig = serde_json::from_value(json!({
        "renameMovies": true,
        "colonReplacementFormat": 2,
        "multiEpisodeStyle": "prefixedRange",
        "movieFolderFormat": "{Movie TitleFirstCharacter}/{Movie Title} ({Release Year})",
        "standardMovieFormat": "{Movie Title} ({Release Year}) {Unsupported Mystery Token}"
    }))
    .expect("deserialize naming");
    let mgmt = ArrMediaManagementConfig {
        copy_using_hardlinks: Some(true),
        download_propers_and_repacks: Some("doNotPrefer".to_string()),
        episode_title_required: Some("bulkSeasonReleases".to_string()),
        ..Default::default()
    };

    let (overlay, warnings) =
        map_arr_naming_and_management(Some(&naming), Some(&mgmt), ArrSourceKind::Radarr);
    assert_eq!(overlay.rename_movies, Some(true));
    assert_eq!(overlay.colon_replacement, Some(ColonReplacement::SpaceDash));
    assert_eq!(overlay.multi_episode_style, Some(MultiEpisodeStyle::PrefixedRange));
    assert_eq!(overlay.propers_repacks_policy, Some(PropersRepacksPolicy::DoNotPrefer));
    assert_eq!(overlay.episode_title_required, Some(EpisodeTitleRequired::BulkSeasonReleases));
    assert!(warnings.iter().any(|w| w.contains("contains '/'")));
    assert!(warnings.iter().any(|w| w.contains("Unsupported Mystery Token")));
}

#[test]
fn media_file_mapping_and_indexer_flags_preserve_provenance() {
    let flags_mask: ArrIndexerFlags = serde_json::from_value(json!(33)).unwrap(); // 1 + 32
    assert_eq!(flags_mask.0, vec!["G_Freeleech", "G_Internal"]);
    let flags_arr: ArrIndexerFlags = serde_json::from_value(json!(["G_Scene", "Nuked"])).unwrap();
    assert_eq!(flags_arr.0, vec!["G_Scene", "Nuked"]);
    assert_eq!(decode_indexer_flags_bitmask(1024), vec!["Nuked"]);

    let quality = ArrFileQuality {
        quality: ArrQualityRef {
            id: 19,
            name: "Bluray-2160p Remux".to_string(),
            source: Some("bluray".to_string()),
            resolution: Some(2160),
            modifier: Some("remux".to_string()),
        },
        revision: Some(ArrQualityRevision {
            version: 2,
            real: 0,
            is_repack: true,
        }),
    };
    let mi = ArrMediaInfo {
        video_codec: Some("x265".to_string()),
        video_dynamic_range_type: Some("DV HDR10".to_string()),
        audio_codec: Some("TrueHD Atmos".to_string()),
        audio_channels: Some(7.1),
        audio_languages: Some("eng".to_string()),
        subtitles: Some("eng/spa".to_string()),
        resolution: Some("3840x2160".to_string()),
        ..Default::default()
    };

    let mapped = map_arr_media_file_fields(
        "\\Dune (2021)\\Dune.2021.mkv",
        50_000_000_000,
        Some("Dune.2021.2160p.UHD.BluRay.REMUX-FraMeSToR"),
        Some("/downloads/Dune.orig.mkv"),
        Some("FraMeSToR"),
        Some("IMAX"),
        &quality,
        Some(1750),
        &flags_mask.0,
        Some(&mi),
    );
    assert_eq!(mapped.relative_path, "Dune (2021)/Dune.2021.mkv");
    assert_eq!(
        mapped.original_filename.as_deref(),
        Some("Dune.2021.2160p.UHD.BluRay.REMUX-FraMeSToR")
    );
    assert_eq!(mapped.revision.as_deref(), Some("repack"));
    assert_eq!(mapped.quality_tier.as_deref(), Some("Remux-2160p"));
    assert_eq!(mapped.resolution.as_deref(), Some("2160p"));
    assert_eq!(mapped.audio_channels.as_deref(), Some("7.1"));
    assert_eq!(mapped.custom_format_score, Some(1750));
    assert_eq!(mapped.indexer_flags, vec!["G_Freeleech", "G_Internal"]);
}

#[test]
fn remap_folder_path_handles_docker_prefix_windows_and_traversal() {
    assert_eq!(
        remap_arr_folder_path(
            "/movies/Dune (2021)",
            "/movies",
            "/data/media/movies",
            Some("/movies"),
            Some("/data/media/movies")
        )
        .unwrap(),
        "Dune (2021)"
    );
    assert_eq!(
        remap_arr_folder_path(
            "D:\\Media\\Movies\\Matrix (1999)",
            "d:\\media\\movies",
            "/mnt/movies",
            None,
            None
        )
        .unwrap(),
        "Matrix (1999)"
    );
    assert!(remap_arr_folder_path("/movies/../etc/passwd", "/movies", "/movies", None, None).is_err());
    assert!(remap_arr_folder_path("/other/Dune", "/movies", "/movies", None, None).is_err());
    assert_eq!(normalize_arr_minimum_availability("tba"), "announced");
    assert_eq!(normalize_arr_minimum_availability("preDB"), "announced");
    assert_eq!(normalize_arr_minimum_availability("inCinemas"), "in_cinemas");
}

#[test]
fn prowlarr_indexer_detection_matches_proxy_url_and_name() {
    let items = vec![
        ArrConnectionSummary {
            id: 1,
            name: "NZBgeek".to_string(),
            implementation: "Newznab".to_string(),
            enable: true,
            fields: ArrSpecFields::Entries(vec![serde_json::from_value(json!({
                "name": "baseUrl",
                "value": "http://prowlarr:9696/12/api"
            }))
            .unwrap()]),
        },
        ArrConnectionSummary {
            id: 2,
            name: "Custom (Prowlarr)".to_string(),
            implementation: "Torznab".to_string(),
            enable: true,
            fields: ArrSpecFields::Null,
        },
        ArrConnectionSummary {
            id: 3,
            name: "Direct Tracker".to_string(),
            implementation: "Torznab".to_string(),
            enable: true,
            fields: ArrSpecFields::Entries(vec![serde_json::from_value(json!({
                "name": "baseUrl",
                "value": "https://tracker.example.org/api"
            }))
            .unwrap()]),
        },
    ];
    assert_eq!(count_prowlarr_managed_indexers(&items), 2);
}

#[tokio::test]
async fn wiremock_radarr_v5_inspect_and_core_snapshot() {
    let server = MockServer::start().await;
    let api_key = "radarr-super-secret-key";

    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .and(header("X-Api-Key", api_key))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Radarr",
            "instanceName": "Radarr-4K",
            "version": "5.16.0.9500"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/rootfolder"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "path": "/movies-4k", "freeSpace": 1000000 }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 5, "label": "4k" }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/qualitydefinition"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/customformat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/qualityprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "name": "Ultra-HD", "cutoff": 19, "upgradeAllowed": true, "items": [] }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/delayprofile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/remotepathmapping"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/config/naming"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "renameMovies": true })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/config/mediamanagement"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "copyUsingHardlinks": true })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 100,
                "title": "Dune",
                "tmdbId": 438631,
                "monitored": true,
                "minimumAvailability": "released",
                "qualityProfileId": 1,
                "path": "/movies-4k/Dune (2021)",
                "rootFolderPath": "/movies-4k",
                "tags": [5],
                "hasFile": true,
                "movieFile": {
                    "id": 200,
                    "movieId": 100,
                    "relativePath": "Dune (2021).mkv",
                    "size": 42,
                    "quality": { "quality": { "id": 19, "name": "Remux-2160p" } },
                    "indexerFlags": 1
                }
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/collection"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "tmdbId": 726871, "title": "Dune Collection", "monitored": true, "qualityProfileId": 1, "minimumAvailability": "released" }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/exclusions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "tmdbId": 999, "movieTitle": "Excluded Movie", "movieYear": 2020 }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/blocklist"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "page": 1,
            "pageSize": 250,
            "totalRecords": 1,
            "records": [{ "id": 1, "movieId": 100, "sourceTitle": "Bad.Release", "protocol": "torrent" }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/downloadclient"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{ "id": 1, "name": "qBit", "implementation": "QBittorrent" }])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/indexer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "name": "Geek",
                "implementation": "Newznab",
                "fields": [{ "name": "baseUrl", "value": "http://prowlarr:9696/4/api" }]
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/notification"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/importlist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;

    let client = ArrImportClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from(api_key.to_string()),
        false,
    )
    .expect("build client");

    let insp = client.inspect(Some(ArrSourceKind::Radarr)).await.expect("inspect");
    assert_eq!(insp.source_kind, ArrSourceKind::Radarr);
    assert_eq!(insp.movies_count, 1);
    assert_eq!(insp.movie_files_count, 1);
    assert_eq!(insp.collections_count, 1);
    assert_eq!(insp.exclusions_count, 1);
    assert_eq!(insp.blocklist_total, 1);
    assert_eq!(insp.download_clients_count, 1);
    assert_eq!(insp.indexers_count, 1);
    assert_eq!(insp.prowlarr_indexers_count, 1);

    let cancel = CancellationToken::new();
    let snap = client
        .fetch_core_snapshot(Some(ArrSourceKind::Radarr), &cancel, |_, _| {})
        .await
        .expect("fetch core snapshot");
    assert_eq!(snap.movies.len(), 1);
    assert_eq!(snap.collections.len(), 1);
    assert_eq!(snap.exclusions.len(), 1);
    assert_eq!(snap.blocklist.len(), 1);
}

#[tokio::test]
async fn wiremock_sonarr_v4_snapshot_and_cancellation() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Sonarr",
            "version": "4.0.12.2823"
        })))
        .mount(&server)
        .await;
    for p in [
        "/api/v3/rootfolder",
        "/api/v3/tag",
        "/api/v3/qualitydefinition",
        "/api/v3/customformat",
        "/api/v3/qualityprofile",
        "/api/v3/delayprofile",
        "/api/v3/releaseprofile",
        "/api/v3/remotepathmapping",
        "/api/v3/importlistexclusion",
        "/api/v3/downloadclient",
        "/api/v3/indexer",
        "/api/v3/notification",
        "/api/v3/importlist",
    ] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v3/config/naming"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "renameEpisodes": true })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/config/mediamanagement"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/series"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 7,
                "title": "Breaking Bad",
                "tvdbId": 81189,
                "seriesType": "standard",
                "monitored": true,
                "path": "/tv/Breaking Bad",
                "statistics": { "episodeFileCount": 1, "episodeCount": 1, "sizeOnDisk": 100 }
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/episode"))
        .and(query_param("seriesId", "7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 101, "seriesId": 7, "seasonNumber": 1, "episodeNumber": 1, "monitored": true, "episodeFileId": 501 }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/episodefile"))
        .and(query_param("seriesId", "7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 501, "seriesId": 7, "seasonNumber": 1, "relativePath": "Season 01/S01E01.mkv", "size": 100 }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/blocklist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "page": 1, "pageSize": 250, "totalRecords": 0, "records": [] })))
        .mount(&server)
        .await;

    let client = ArrImportClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("sonarr-key".to_string()),
        false,
    )
    .unwrap();

    let progress_calls = Arc::new(AtomicUsize::new(0));
    let pc = progress_calls.clone();
    let snap = client
        .fetch_core_snapshot(Some(ArrSourceKind::Sonarr), &CancellationToken::new(), move |done, total| {
            assert_eq!(done, 1);
            assert_eq!(total, 1);
            pc.fetch_add(1, Ordering::SeqCst);
        })
        .await
        .expect("sonarr snapshot");
    assert_eq!(snap.series.len(), 1);
    assert_eq!(snap.series_episodes.get(&7).unwrap().len(), 1);
    assert_eq!(snap.series_episode_files.get(&7).unwrap().len(), 1);
    assert_eq!(progress_calls.load(Ordering::SeqCst), 1);

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        client
            .fetch_core_snapshot(Some(ArrSourceKind::Sonarr), &cancelled, |_, _| {})
            .await
            .is_err()
    );
}

#[tokio::test]
async fn security_guards_block_metadata_credentials_redirects_and_redact_key() {
    let http = HttpClientFactory::new_default();
    assert!(
        ArrImportClient::new(
            http.clone(),
            "http://169.254.169.254",
            SecretString::from("k".to_string()),
            false
        )
        .is_err()
    );
    assert!(
        ArrImportClient::new(
            http.clone(),
            "http://user:pass@localhost:7878",
            SecretString::from("k".to_string()),
            false
        )
        .is_err()
    );
    assert!(
        ArrImportClient::new(
            http.clone(),
            "ftp://localhost:7878",
            SecretString::from("k".to_string()),
            false
        )
        .is_err()
    );

    let server = MockServer::start().await;
    let secret = "top-secret-arr-key-xyz";
    Mock::given(method("GET"))
        .and(path("/api/v3/system/status"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("Location", "http://169.254.169.254/latest"),
        )
        .mount(&server)
        .await;

    let client = ArrImportClient::new(
        http,
        server.uri(),
        SecretString::from(secret.to_string()),
        false,
    )
    .unwrap();
    let err = client.test_and_detect().await.unwrap_err().to_string();
    assert!(err.contains("redirect"));
    assert!(!err.contains(secret));
}

#[test]
fn merge_profile_tier_avoids_inverted_bounds_and_preserves_preferred_mb() {
    let defs = vec![
        ArrQualityDefinition {
            id: 1,
            title: "SDTV".to_string(),
            quality: ArrQualityRef {
                id: 1,
                name: "SDTV".to_string(),
                source: Some("television".to_string()),
                resolution: Some(480),
                modifier: None,
            },
            min_size: Some(0.0),
            max_size: Some(12.0),
            preferred_size: Some(8.0),
        },
        ArrQualityDefinition {
            id: 2,
            title: "Bluray-480p".to_string(),
            quality: ArrQualityRef {
                id: 2,
                name: "Bluray-480p".to_string(),
                source: Some("bluray".to_string()),
                resolution: Some(480),
                modifier: None,
            },
            min_size: Some(15.0),
            max_size: Some(2000.0),
            preferred_size: Some(30.0),
        },
    ];
    let profile = ArrQualityProfile {
        id: 1,
        name: "SD Test".to_string(),
        upgrade_allowed: true,
        cutoff: 2,
        items: vec![
            ArrQualityProfileItem {
                id: None,
                name: None,
                quality: Some(defs[0].quality.clone()),
                items: vec![],
                allowed: false,
            },
            ArrQualityProfileItem {
                id: None,
                name: None,
                quality: Some(defs[1].quality.clone()),
                items: vec![],
                allowed: true,
            },
        ],
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_format_score: 1,
        format_items: vec![],
        language: None,
    };

    let (mapped, _) = map_arr_quality_profile(&profile, &defs, ArrSourceKind::Radarr);
    let sd = mapped.qualities.iter().find(|q| q.name == "SD").unwrap();
    assert!(sd.allowed);
    assert_eq!(sd.min_mb_per_min, Some(15.0));
    assert_eq!(sd.max_mb_per_min, None);
    assert_eq!(sd.preferred_mb_per_min, Some(30.0));

    // Also test two allowed sub-tiers widening to union bounds without min > max inversion.
    let mut profile_both = profile;
    profile_both.items[0].allowed = true;
    let (mapped_both, _) = map_arr_quality_profile(&profile_both, &defs, ArrSourceKind::Radarr);
    let sd_both = mapped_both.qualities.iter().find(|q| q.name == "SD").unwrap();
    assert_eq!(sd_both.min_mb_per_min, None);
    assert_eq!(sd_both.max_mb_per_min, None);
    assert_eq!(sd_both.preferred_mb_per_min, Some(30.0));
}

#[test]
fn validate_arr_relative_path_rejects_traversal_and_empty() {
    assert!(validate_arr_relative_path("../../etc/passwd").is_err());
    assert!(validate_arr_relative_path("/").is_err());
    assert!(validate_arr_relative_path("   ").is_err());
    assert!(validate_arr_relative_path("C:\\movies\\a.mkv").is_err());
    assert!(validate_arr_relative_path("foo\0bar.mkv").is_err());
    assert_eq!(
        validate_arr_relative_path("/Season 01\\ep01.mkv").unwrap(),
        "Season 01/ep01.mkv"
    );
}

#[test]
fn phase2_masked_secret_detection_and_download_clients() {
    assert!(is_arr_masked_secret("********"));
    assert!(is_arr_masked_secret("••••••••"));
    assert!(!is_arr_masked_secret("abc"));
    assert!(!is_arr_masked_secret("real-secret-token"));
    assert!(!is_arr_masked_secret(""));

    let qbit: ArrDownloadClient = serde_json::from_value(json!({
        "id": 1,
        "name": "qBittorrent",
        "enable": true,
        "protocol": "torrent",
        "priority": 10,
        "removeCompletedDownloads": true,
        "removeFailedDownloads": false,
        "implementation": "QBittorrent",
        "tags": [1, 1],
        "fields": [
            { "name": "host", "value": "qbit.local" },
            { "name": "port", "value": 8080 },
            { "name": "useSsl", "value": false },
            { "name": "username", "value": "admin" },
            { "name": "password", "value": "********" },
            { "name": "movieCategory", "value": "movies" },
            { "name": "initialState", "value": 2 },
            { "name": "sequentialOrder", "value": true }
        ]
    }))
    .unwrap();
    let mapped = map_arr_download_client(&qbit, ArrSourceKind::Radarr).unwrap();
    assert!(!mapped.enabled);
    assert_eq!(mapped.missing_secret_fields, vec!["password"]);
    assert_eq!(mapped.base_url, "http://qbit.local:8080");
    assert_eq!(mapped.category_movies, "movies");
    assert!(mapped.add_paused);
    assert_eq!(mapped.source_tags, vec![1]);
    assert!(!format!("{mapped:?}").contains("real-secret"));

    let sab: ArrDownloadClient = serde_json::from_value(json!({
        "id": 2,
        "name": "SAB",
        "enable": true,
        "implementation": "Sabnzbd",
        "fields": [
            { "name": "host", "value": "sab" },
            { "name": "port", "value": 8085 },
            { "name": "apiKey", "value": "********" },
            { "name": "tvCategory", "value": "tv" },
            { "name": "animeCategory", "value": "anime" }
        ]
    }))
    .unwrap();
    let msab = map_arr_download_client(&sab, ArrSourceKind::Sonarr).unwrap();
    assert!(!msab.enabled);
    assert_eq!(msab.missing_secret_fields, vec!["api_key"]);
    assert_eq!(msab.category_tv, "tv");
    assert_eq!(msab.category_anime, "anime");

    let bh: ArrDownloadClient = serde_json::from_value(json!({
        "id": 3,
        "name": "Blackhole",
        "enable": true,
        "implementation": "TorrentBlackhole",
        "fields": [{ "name": "torrentFolder", "value": "/data/blackhole" }]
    }))
    .unwrap();
    let mbh = map_arr_download_client(&bh, ArrSourceKind::Radarr).unwrap();
    assert!(mbh.enabled);
    assert_eq!(mbh.base_url, "/data/blackhole");

    let unsupported: ArrDownloadClient = serde_json::from_value(json!({
        "id": 4, "name": "Synology", "implementation": "DownloadStation"
    }))
    .unwrap();
    assert!(map_arr_download_client(&unsupported, ArrSourceKind::Radarr).is_err());
}

#[test]
fn phase2_indexers_connections_and_import_lists_map_and_validate() {
    let prowlarr_idx: ArrIndexer = serde_json::from_value(json!({
        "id": 1, "name": "NZBgeek (Prowlarr)", "implementation": "Newznab",
        "fields": [{ "name": "baseUrl", "value": "http://prowlarr:9696/1/api" }]
    }))
    .unwrap();
    assert!(matches!(
        map_arr_indexer(&prowlarr_idx),
        MappedArrIndexerOutcome::SkippedProwlarr { .. }
    ));

    let torznab: ArrIndexer = serde_json::from_value(json!({
        "id": 2, "name": "Jacket", "implementation": "Torznab",
        "enableRss": true, "enableAutomaticSearch": true, "enableInteractiveSearch": true,
        "priority": 25, "downloadClientId": 9, "tags": [2],
        "fields": [
            { "name": "baseUrl", "value": "http://jackett:9117/api/v2.0/indexers/all/results/torznab/" },
            { "name": "apiKey", "value": "********" },
            { "name": "categories", "value": [5000] },
            { "name": "animeCategories", "value": [5070, 5000] },
            { "name": "minimumSeeders", "value": 3 },
            { "name": "seedCriteria", "value": { "seedRatio": 1.5, "seedTime": 1440 } }
        ]
    }))
    .unwrap();
    match map_arr_indexer(&torznab) {
        MappedArrIndexerOutcome::Mapped(m) => {
            assert!(!m.enabled);
            assert_eq!(m.protocol, "torznab");
            assert_eq!(m.missing_secret_fields, vec!["api_key"]);
            assert_eq!(m.categories, vec![5000, 5070]);
            assert_eq!(m.minimum_seeders, 3);
            assert_eq!(m.seed_ratio_limit, Some(1.5));
            assert_eq!(m.seed_time_limit_mins, Some(1440));
            assert_eq!(m.source_download_client_id, Some(9));
        }
        _ => panic!("expected mapped torznab"),
    }

    let native: ArrIndexer = serde_json::from_value(json!({
        "id": 3, "name": "PTP", "implementation": "PassThePopcorn"
    }))
    .unwrap();
    assert!(matches!(
        map_arr_indexer(&native),
        MappedArrIndexerOutcome::Unsupported { .. }
    ));

    let plex: ArrNotification = serde_json::from_value(json!({
        "id": 1, "name": "Plex Main", "implementation": "PlexServer",
        "onDownload": true, "onUpgrade": true,
        "fields": [
            { "name": "host", "value": "plex.local" },
            { "name": "port", "value": 32400 },
            { "name": "authToken", "value": "********" }
        ]
    }))
    .unwrap();
    match map_arr_connection(&plex) {
        MappedArrConnectionOutcome::MediaServer(ms) => {
            assert!(!ms.enabled);
            assert_eq!(ms.base_url, "http://plex.local:32400");
            assert_eq!(ms.missing_secret_fields, vec!["api_token"]);
        }
        _ => panic!("expected media server"),
    }

    let discord: ArrNotification = serde_json::from_value(json!({
        "id": 2, "name": "Discord Alerts", "implementation": "Discord",
        "onGrab": true, "onDownload": true, "onHealthIssue": true,
        "fields": [
            { "name": "webHookUrl", "value": "********" },
            { "name": "username", "value": "Marquee" }
        ]
    }))
    .unwrap();
    match map_arr_connection(&discord) {
        MappedArrConnectionOutcome::Notification(n) => {
            assert!(!n.enabled);
            assert_eq!(n.missing_secret_fields, vec!["webhook_url"]);
            assert!(n.on_grab && n.on_import && n.on_health_issue);
        }
        _ => panic!("expected notification"),
    }

    let notifiarr: ArrNotification = serde_json::from_value(json!({
        "id": 3, "name": "Notifiarr", "implementation": "Notifiarr"
    }))
    .unwrap();
    assert!(matches!(
        map_arr_connection(&notifiarr),
        MappedArrConnectionOutcome::Unsupported { .. }
    ));

    let mdblist: ArrImportList = serde_json::from_value(json!({
        "id": 1, "name": "Top Movies", "enableAuto": true, "implementation": "MDBListImport",
        "fields": [{ "name": "url", "value": "https://mdblist.com/lists/user/top" }]
    }))
    .unwrap();
    assert!(map_arr_import_list(&mdblist, ArrSourceKind::Radarr).is_ok());

    let lb: ArrImportList = serde_json::from_value(json!({
        "id": 2, "name": "LB Feed", "enabled": true, "implementation": "RSSImport",
        "fields": [{ "name": "url", "value": "https://letterboxd.com/dave/rss/" }]
    }))
    .unwrap();
    let mlb = map_arr_import_list(&lb, ArrSourceKind::Radarr).unwrap();
    assert_eq!(mlb.provider, marquee_domain::ImportListProviderType::Letterboxd);

    let trakt_user: ArrImportList = serde_json::from_value(json!({
        "id": 3, "name": "Trakt Watchlist", "enabled": true, "implementation": "TraktUserImport",
        "fields": [{ "name": "accessToken", "value": "********" }]
    }))
    .unwrap();
    let mtu = map_arr_import_list(&trakt_user, ArrSourceKind::Sonarr).unwrap();
    assert!(!mtu.enabled);
    assert_eq!(mtu.missing_secret_fields, vec!["oauth_token"]);

    let imdb: ArrImportList = serde_json::from_value(json!({
        "id": 4, "name": "IMDb", "implementation": "ImdbListImport"
    }))
    .unwrap();
    assert!(map_arr_import_list(&imdb, ArrSourceKind::Radarr).is_err());
}

#[test]
fn phase2_history_event_mapping_and_secret_scrubbing() {
    let rec: ArrHistoryRecord = serde_json::from_value(json!({
        "id": 42,
        "movieId": 7,
        "sourceTitle": "Dune.2021.1080p",
        "eventType": 6,
        "quality": { "quality": { "name": "Bluray-1080p" } },
        "customFormatScore": 350,
        "date": "2027-01-01T12:00:00Z",
        "data": {
            "protocol": "usenet",
            "indexer": "NZBgeek",
            "downloadClientName": "SAB",
            "apiKey": "must-never-survive"
        }
    }))
    .unwrap();
    let ev = map_arr_history_record(&rec).unwrap();
    assert_eq!(ev.event_type, marquee_domain::ActivityEventType::Relocated);
    assert_eq!(ev.protocol.as_deref(), Some("usenet"));
    assert_eq!(ev.indexer_name.as_deref(), Some("NZBgeek"));
    assert_eq!(ev.download_client_name.as_deref(), Some("SAB"));
    assert_eq!(ev.quality.as_deref(), Some("Bluray-1080p"));
    assert!(ev.details_json.get("apiKey").is_none());
    assert_eq!(ev.details_json["arr_event_type"], "6");
}

#[tokio::test]
async fn phase2_fetch_history_window_stops_early_and_fetches_infra() {
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path("/api/v3/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Radarr", "instanceName": "Radarr-P2", "version": "5.16.0"
        }))).mount(&server).await;
    for p in [
        "/api/v3/rootfolder", "/api/v3/tag", "/api/v3/qualitydefinition",
        "/api/v3/customformat", "/api/v3/qualityprofile", "/api/v3/delayprofile",
        "/api/v3/remotepathmapping", "/api/v3/movie", "/api/v3/collection",
        "/api/v3/exclusions", "/api/v3/indexer", "/api/v3/notification", "/api/v3/importlist",
    ] {
        Mock::given(method("GET")).and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([]))).mount(&server).await;
    }
    Mock::given(method("GET")).and(path("/api/v3/config/naming"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({}))).mount(&server).await;
    Mock::given(method("GET")).and(path("/api/v3/config/mediamanagement"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({}))).mount(&server).await;
    Mock::given(method("GET")).and(path("/api/v3/blocklist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "page": 1, "pageSize": 250, "totalRecords": 0, "records": []
        }))).mount(&server).await;
    Mock::given(method("GET")).and(path("/api/v3/downloadclient"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "name": "qBit", "implementation": "QBittorrent", "enable": true,
              "fields": [{ "name": "host", "value": "qbit" }, { "name": "port", "value": 8080 }] }
        ]))).mount(&server).await;

    let recent = (chrono::Utc::now() - chrono::Duration::days(5)).to_rfc3339();
    let old = (chrono::Utc::now() - chrono::Duration::days(200)).to_rfc3339();
    Mock::given(method("GET"))
        .and(path("/api/v3/history"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "page": 1, "pageSize": 250, "totalRecords": 500,
            "records": [
                { "id": 1, "eventType": "grabbed", "sourceTitle": "Recent", "date": recent },
                { "id": 2, "eventType": "grabbed", "sourceTitle": "Old", "date": old }
            ]
        })))
        .mount(&server)
        .await;

    let client = ArrImportClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("k".to_string()),
        false,
    )
    .unwrap();
    let opts = ArrFetchOptions {
        include_download_clients: true,
        history_window: ArrHistoryWindow::Days90,
        ..Default::default()
    };
    let snap = client
        .fetch_core_snapshot_with_options(
            Some(ArrSourceKind::Radarr),
            &opts,
            &CancellationToken::new(),
            |_, _| {},
        )
        .await
        .unwrap();
    assert_eq!(snap.phase2.download_clients.len(), 1);
    assert_eq!(snap.phase2.history.len(), 1);
    assert_eq!(snap.phase2.history[0].source_title, "Recent");
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(
        reqs.iter().filter(|r| r.url.path() == "/api/v3/history").count(),
        1,
        "window cutoff must stop pagination before page 2"
    );
}

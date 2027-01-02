//! Regression tests for Slice 4 Wave 4D (collections scope isolation & bulk atomicity,
//! Recyclarr Sonarr `SourceSpecification` & unbounded `size`/`year` round-trips, indexer `apiPath`
//! preservation, quality-profile alias/cutoff/language/`formatItems` preservation, `Series` vs
//! `Anime` delay-profile isolation, and tag/exclusion audit logs).

use super::*;
use marquee_core::{
    SaveDelayProfileInput, SaveQualityProfileInput, UpsertCollectionInput,
    UpsertCollectionPartInput,
};
use marquee_db::migration::sea_orm::EntityTrait;
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::compiled::CompiledCustomFormat;
use marquee_domain::quality::{
    CANONICAL_QUALITIES, FormatCondition, QualityTierConfig, matches_custom_format,
};
use marquee_domain::{
    PreferredProtocol, ProfileMode, RuleMediaScope, VirtualMediaType,
};

async fn create_lib_4d(
    dir: &TempDir,
    runtime: &AppRuntime,
    name: &str,
    folder: &str,
    media_type: MediaType,
) -> marquee_core::LibraryView {
    let root = dir.path().join(folder);
    std::fs::create_dir_all(&root).unwrap();
    runtime
        .libraries
        .create(CreateLibraryInput {
            name: name.to_string(),
            media_type,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap()
}

fn default_tiers() -> Vec<QualityTierConfig> {
    CANONICAL_QUALITIES
        .iter()
        .map(|q| QualityTierConfig {
            name: (*q).to_string(),
            allowed: true,
            min_mb_per_min: None,
            max_mb_per_min: None,
            preferred_mb_per_min: None,
            group: None,
        })
        .collect()
}

#[tokio::test]
async fn wave4d_collections_recyclarr_quality_indexer_and_audit_parity() {
    let (dir, runtime, app, _admin, admin_key) =
        boot_admin_env("slice4_wave4d.sqlite", ProxyConfig::default()).await;

    let m_lib_1 = create_lib_4d(&dir, &runtime, "Movies 1", "m1_4d", MediaType::Movie).await;
    let m_lib_2 = create_lib_4d(&dir, &runtime, "Movies 2", "m2_4d", MediaType::Movie).await;
    let tv_lib = create_lib_4d(&dir, &runtime, "Series", "tv_4d", MediaType::Series).await;
    let anime_lib = create_lib_4d(&dir, &runtime, "Anime", "an_4d", MediaType::Anime).await;

    let series_qp = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            name: "SeriesQP4D".into(),
            media_type: VirtualMediaType::Series,
            language: "any".into(),
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".into(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_tiers(),
            format_scores: Default::default(),
            simple_config: None,
        })
        .await
        .unwrap();

    // 1. Collections scope isolation, validation, atomic bulk update, and audits.
    let col = runtime
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 778001,
            title: "Wave 4D Trilogy".into(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![UpsertCollectionPartInput {
                tmdb_movie_id: 778101,
                title: "Part 1".into(),
                year: Some(2024),
                poster_url: None,
                release_date: None,
            }],
        })
        .await
        .unwrap();
    let cid = col.summary.id.as_i64();

    // Assign collection to m_lib_2 first.
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/collection/{cid}"),
        Some(&admin_key),
        Some(json!({
            "monitored": false,
            "libraryId": m_lib_2.id.as_i64(),
            "rootFolderId": m_lib_2.root_folders[0].id.as_i64()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // m_lib_1 cannot use m_lib_2's rootFolderId, libraryId: 0, or a Series qualityProfileId.
    for bad in [
        json!({ "rootFolderId": m_lib_2.root_folders[0].id.as_i64() }),
        json!({ "libraryId": 0 }),
        json!({ "qualityProfileId": series_qp.id.as_i64() }),
        json!({ "minimumAvailability": "bogus" }),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::PUT,
            &format!("/arr/library/{}/api/v3/collection/{cid}", m_lib_1.id.as_i64()),
            Some(&admin_key),
            Some(bad.clone()),
        )
        .await;
        assert!(
            st == StatusCode::BAD_REQUEST || st == StatusCode::NOT_FOUND,
            "expected 400/404 for {bad}, got {st}"
        );
    }

    // PUT /collection atomic 4-case validation (no partial mutation on /radarr).
    for (bad, expected) in [
        (json!({ "collectionIds": [], "monitored": true }), StatusCode::BAD_REQUEST),
        (json!({ "collectionIds": [-1, "bad"], "monitored": true }), StatusCode::BAD_REQUEST),
        (json!({ "collectionIds": [cid, 999_999_999], "monitored": true }), StatusCode::NOT_FOUND),
    ] {
        let (st, _) = arr_req(
            &app,
            Method::PUT,
            "/radarr/api/v3/collection",
            Some(&admin_key),
            Some(bad),
        )
        .await;
        assert_eq!(st, expected);
    }
    let still_unmon = runtime.catalog.get_collection(col.summary.id).await.unwrap();
    assert!(!still_unmon.summary.monitored, "bulk collection failure must not partially mutate");

    let col_1 = runtime
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 778002,
            title: "Wave 4D Lib 1".into(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![UpsertCollectionPartInput {
                tmdb_movie_id: 778102,
                title: "Lib 1 Part 1".into(),
                year: Some(2024),
                poster_url: None,
                release_date: None,
            }],
        })
        .await
        .unwrap();
    let cid_1 = col_1.summary.id.as_i64();
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/collection/{cid_1}"),
        Some(&admin_key),
        Some(json!({
            "monitored": false,
            "libraryId": m_lib_1.id.as_i64(),
            "rootFolderId": m_lib_1.root_folders[0].id.as_i64()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Library-scoped bulk update rejects foreign collection IDs with 404 and zero partial mutation.
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/arr/library/{}/api/v3/collection", m_lib_1.id.as_i64()),
        Some(&admin_key),
        Some(json!({ "collectionIds": [cid_1, cid], "monitored": true })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(!runtime.catalog.get_collection(col_1.summary.id).await.unwrap().summary.monitored);
    assert!(!runtime.catalog.get_collection(col.summary.id).await.unwrap().summary.monitored);

    // Cross-row rootFolderId mismatch rolls back the entire bulk transaction atomically.
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/collection",
        Some(&admin_key),
        Some(json!({
            "collectionIds": [cid_1, cid],
            "rootFolderId": m_lib_1.root_folders[0].id.as_i64(),
            "monitored": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(
        !runtime.catalog.get_collection(col_1.summary.id).await.unwrap().summary.monitored,
        "cross-row bulk failure must roll back earlier row"
    );
    assert!(!runtime.catalog.get_collection(col.summary.id).await.unwrap().summary.monitored);

    // Deduped bulk update succeeds.
    let (st, updated_bulk) = arr_req(
        &app,
        Method::PUT,
        "/radarr/api/v3/collection",
        Some(&admin_key),
        Some(json!({ "collectionIds": [cid, cid], "monitored": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated_bulk.as_array().unwrap().len(), 1);
    assert_eq!(updated_bulk[0]["monitored"], true);

    // 2. Recyclarr Sonarr SourceSpecification token parity & unbounded size/year round-trips.
    let (st, cf_webdl) = arr_req(
        &app,
        Method::POST,
        "/sonarr/api/v3/customformat",
        Some(&admin_key),
        Some(json!({
            "name": "Sonarr WEBDL 4D",
            "includeCustomFormatWhenRenaming": false,
            "specifications": [
                {
                    "name": "WEBDL",
                    "implementation": "SourceSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "value", "value": 3 }]
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let webdl_cf_id = cf_webdl["id"].as_i64().unwrap();
    let compiled_webdl = CompiledCustomFormat::compile(marquee_domain::quality::CustomFormat {
        id: marquee_domain::CustomFormatId::new(webdl_cf_id),
        name: "Sonarr WEBDL 4D".into(),
        description: None,
        category: "general".into(),
        include_when_renaming: false,
        conditions: vec![FormatCondition {
            name: "WEBDL".into(),
            condition_type: "source".into(),
            pattern: "webdl".into(),
            negate: false,
            required: true,
        }],
        source: "custom".into(),
        external_id: None,
    });
    assert!(matches_custom_format(
        "Show.S01E01.1080p.WEB-DL.H264-GRP",
        &parse_release_name("Show.S01E01.1080p.WEB-DL.H264-GRP"),
        &compiled_webdl
    ));
    assert!(!matches_custom_format(
        "Show.S01E01.1080p.WEBRip.x264-GRP",
        &parse_release_name("Show.S01E01.1080p.WEBRip.x264-GRP"),
        &compiled_webdl
    ));

    let compiled_tv = CompiledCustomFormat::compile(marquee_domain::quality::CustomFormat {
        id: marquee_domain::CustomFormatId::new(999),
        name: "Sonarr TV".into(),
        description: None,
        category: "general".into(),
        include_when_renaming: false,
        conditions: vec![FormatCondition {
            name: "TV".into(),
            condition_type: "source".into(),
            pattern: "television".into(),
            negate: false,
            required: true,
        }],
        source: "custom".into(),
        external_id: None,
    });
    assert!(matches_custom_format(
        "Show.S01E01.1080p.HDTV.x264-GRP",
        &parse_release_name("Show.S01E01.1080p.HDTV.x264-GRP"),
        &compiled_tv
    ));

    // Unbounded size "10.." and year "2020.." round-trip without fabricating max: 100.0 / max: 0.
    let (st, cf_range) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/customformat",
        Some(&admin_key),
        Some(json!({
            "name": "Open Bounds 4D",
            "specifications": [
                {
                    "name": "MinSize",
                    "implementation": "SizeSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "min", "value": 10.0 }]
                },
                {
                    "name": "MinYear",
                    "implementation": "YearSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "min", "value": 2020 }]
                },
                {
                    "name": "MaxSize",
                    "implementation": "SizeSpecification",
                    "negate": false,
                    "required": true,
                    "fields": [{ "name": "max", "value": 20.0 }]
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let size_fields = cf_range["specifications"][0]["fields"].as_array().unwrap();
    assert_eq!(size_fields.len(), 1);
    assert_eq!(size_fields[0]["name"], "min");
    let year_fields = cf_range["specifications"][1]["fields"].as_array().unwrap();
    assert_eq!(year_fields.len(), 1);
    assert_eq!(year_fields[0]["name"], "min");
    let max_size_fields = cf_range["specifications"][2]["fields"].as_array().unwrap();
    assert_eq!(max_size_fields.len(), 1);
    assert_eq!(max_size_fields[0]["name"], "max");
    assert_eq!(max_size_fields[0]["value"], 20.0);

    // Missing implementation returns 400.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/customformat",
        Some(&admin_key),
        Some(json!({
            "name": "Missing Impl",
            "specifications": [{ "name": "Oops", "fields": [] }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. Indexer PUT preserves non-default apiPath & rejects invalid tag IDs.
    let (st, idx) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/indexer",
        Some(&admin_key),
        Some(json!({
            "name": "Custom Path Idx",
            "implementation": "Torznab",
            "protocol": "torrent",
            "fields": [
                { "name": "baseUrl", "value": "https://idx.example.com" },
                { "name": "apiPath", "value": "/custom/torznab" },
                { "name": "apiKey", "value": "secret123" },
                { "name": "categories", "value": [2000] }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let idx_id = idx["id"].as_i64().unwrap();
    let (st, idx_upd) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/indexer/{idx_id}"),
        Some(&admin_key),
        Some(json!({
            "name": "Custom Path Idx 2",
            "implementation": "Torznab",
            "protocol": "torrent",
            "fields": [
                { "name": "baseUrl", "value": "https://idx.example.com" },
                { "name": "categories", "value": [2000] }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let api_path_field = idx_upd["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "apiPath")
        .unwrap();
    assert_eq!(api_path_field["value"], "/custom/torznab");

    // Top-level lowercase "apipath" is parsed consistently with has_arr_field:
    // changing it without re-supplying apiKey triggers secret-reuse rejection (400),
    // and supplying apiKey updates apiPath cleanly without resetting to "/api".
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/indexer/{idx_id}"),
        Some(&admin_key),
        Some(json!({
            "name": "Custom Path Idx 3",
            "implementation": "Torznab",
            "protocol": "torrent",
            "apipath": "/custom/v2",
            "fields": [
                { "name": "baseUrl", "value": "https://idx.example.com" },
                { "name": "categories", "value": [2000] }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, idx_lower) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/indexer/{idx_id}"),
        Some(&admin_key),
        Some(json!({
            "name": "Custom Path Idx 3",
            "implementation": "Torznab",
            "protocol": "torrent",
            "apipath": "/custom/v2",
            "fields": [
                { "name": "baseUrl", "value": "https://idx.example.com" },
                { "name": "apiKey", "value": "secret123" },
                { "name": "categories", "value": [2000] }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let api_path_lower = idx_lower["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "apiPath")
        .unwrap();
    assert_eq!(api_path_lower["value"], "/custom/v2");

    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/indexer/{idx_id}"),
        Some(&admin_key),
        Some(json!({
            "name": "Bad Tags",
            "implementation": "Torznab",
            "protocol": "torrent",
            "tags": [-5],
            "fields": [
                { "name": "baseUrl", "value": "https://idx.example.com" }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. Quality profile PUT preserves omitted formatItems, resolves language.id, merges alias allowed.
    let (st, qp) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/qualityprofile",
        Some(&admin_key),
        Some(json!({
            "name": "Alias QP 4D",
            "upgradeAllowed": true,
            "cutoff": 99,
            "language": { "id": 8 },
            "items": [
                { "quality": { "id": 99, "name": "WEB 1080p" }, "items": [], "allowed": true },
                { "quality": { "id": 3, "name": "WEBDL-1080p" }, "items": [], "allowed": false }
            ],
            "formatItems": [
                { "format": webdl_cf_id, "score": 50 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create qp failed: {qp}");
    assert_eq!(qp["language"]["name"], "Japanese");
    let qp_id = qp["id"].as_i64().unwrap();
    let qp_loaded = runtime
        .quality
        .get_profile(marquee_domain::QualityProfileId::new(qp_id))
        .await
        .unwrap();
    assert_eq!(qp_loaded.cutoff_quality, "WEBDL-1080p");
    assert!(qp_loaded.qualities.iter().any(|q| q.name == "WEBDL-1080p" && q.allowed));
    assert_eq!(
        qp_loaded
            .format_scores
            .get(&marquee_domain::CustomFormatId::new(webdl_cf_id))
            .copied(),
        Some(50)
    );
    // Omitting formatItems on PUT preserves existing scores.
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualityprofile/{qp_id}"),
        Some(&admin_key),
        Some(json!({
            "name": "Alias QP 4D Renamed",
            "upgradeAllowed": true,
            "cutoff": 3,
            "language": { "id": 8, "name": "" },
            "items": [
                { "quality": { "id": 3, "name": "WEBDL-1080p" }, "items": [], "allowed": true }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let qp_after = runtime
        .quality
        .get_profile(marquee_domain::QualityProfileId::new(qp_id))
        .await
        .unwrap();
    assert_eq!(qp_after.language, "Japanese");
    assert_eq!(
        qp_after
            .format_scores
            .get(&marquee_domain::CustomFormatId::new(webdl_cf_id))
            .copied(),
        Some(50)
    );
    // Explicit formatItems: null also preserves existing scores (consistent with items: null).
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/qualityprofile/{qp_id}"),
        Some(&admin_key),
        Some(json!({
            "name": "Alias QP 4D Renamed",
            "upgradeAllowed": true,
            "cutoff": 3,
            "language": { "id": 8 },
            "formatItems": null,
            "items": [
                { "quality": { "id": 3, "name": "WEBDL-1080p" }, "items": [], "allowed": true }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let qp_after_null = runtime
        .quality
        .get_profile(marquee_domain::QualityProfileId::new(qp_id))
        .await
        .unwrap();
    assert_eq!(
        qp_after_null
            .format_scores
            .get(&marquee_domain::CustomFormatId::new(webdl_cf_id))
            .copied(),
        Some(50)
    );

    // 5. Delay profile isolation: Series library must not see Anime-only profile.
    let anime_dp = runtime
        .quality
        .create_delay_profile(SaveDelayProfileInput {
            name: "Anime Only Delay".into(),
            priority: 1,
            enabled: true,
            is_default: false,
            media_type: RuleMediaScope::Anime,
            enable_usenet: true,
            enable_torrent: true,
            preferred_protocol: PreferredProtocol::Torrent,
            usenet_delay_mins: 0,
            torrent_delay_mins: 60,
            fallback_protocol_delay_mins: 0,
            min_usenet_age_mins: 0,
            bypass_if_highest_quality: true,
            bypass_if_above_cf_score: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    let (st, tv_dps) = arr_req(
        &app,
        Method::GET,
        &format!("/arr/library/{}/api/v3/delayprofile", tv_lib.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !tv_dps
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"].as_i64() == Some(anime_dp.id.as_i64()))
    );
    let (st, an_dps) = arr_req(
        &app,
        Method::GET,
        &format!("/arr/library/{}/api/v3/delayprofile", anime_lib.id.as_i64()),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        an_dps
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"].as_i64() == Some(anime_dp.id.as_i64()))
    );

    // 6. Exclusions reject negative/non-int IDs; tags & exclusions emit audits.
    let (st, _) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/exclusions",
        Some(&admin_key),
        Some(json!({ "tmdbId": -10, "movieTitle": "Bad" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, excl) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/exclusions",
        Some(&admin_key),
        Some(json!({ "tmdbId": 123456, "movieTitle": "Audit Excl" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let excl_id = excl["id"].as_i64().unwrap();
    let (st, _) = arr_req(
        &app,
        Method::DELETE,
        &format!("/radarr/api/v3/exclusions/{excl_id}"),
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, created_tag) = arr_req(
        &app,
        Method::POST,
        "/radarr/api/v3/tag",
        Some(&admin_key),
        Some(json!({ "label": "wave4d" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tid = created_tag["id"].as_i64().unwrap();
    let (st, _) = arr_req(
        &app,
        Method::PUT,
        &format!("/radarr/api/v3/tag/{tid}"),
        Some(&admin_key),
        Some(json!({ "label": "wave4d-renamed" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let audits = marquee_db::entities::audit_logs::Entity::find()
        .all(runtime.db.read().conn())
        .await
        .unwrap();
    for expected_evt in [
        "collection.updated",
        "collection.bulk_updated",
        "import_exclusion.created",
        "import_exclusion.deleted",
        "tag.created",
        "tag.renamed",
    ] {
        assert!(
            audits.iter().any(|a| a.event_type == expected_evt),
            "missing audit event {expected_evt}"
        );
    }
}

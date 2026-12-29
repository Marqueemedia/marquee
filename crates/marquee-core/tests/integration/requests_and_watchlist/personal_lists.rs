//! Integration tests for Multi-User Import Lists, personal lists, sharing banner,
//! per-user Discover Show/Hide overrides, and legacy watchlist link migration.
//!
//! Owns core-level verification of `ImportListService` personal/settings methods and
//! `ReadModelService` actor-scoped Discover visibility. HTTP session/RBAC matrix tests
//! live in `marquee-server/tests/integration/requests_and_watchlist_http.rs`.

use chrono::Utc;
use marquee_core::{
    AuditContext, CONFIG_KEY_IMPORT_LISTS_SETTINGS, CONFIG_KEY_METADATA_SECRETS, CoreError,
    CreateImportListInput, CreatePersonalImportListInput, CreateUserInput,
    DEFAULT_MAX_PERSONAL_LISTS_PER_USER, ImportListsSettings, MetadataSecrets,
    MultiUserSharingMode, ROLE_REQUESTER, ROLE_VIEWER, SetupRequest,
    UpdatePersonalImportListInput,
};
use marquee_db::entities::{import_lists, roles, user_watchlist_links};
use marquee_domain::{
    ImportListAction, ImportListMediaFilter, ImportListProviderType, RoleId,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::ExposeSecret;

use super::setup_admin_and_requester;
use crate::common::test_runtime_without_ffprobe;

fn sample_tmdb_config(list_id: u64) -> serde_json::Value {
    serde_json::json!({
        "list_kind": "list",
        "list_id": list_id,
        "limit": 20,
    })
}

fn global_create_input(name: &str, list_id: u64, shared: bool) -> CreateImportListInput {
    CreateImportListInput {
        sync_level: Default::default(),
        name: name.to_string(),
        provider: ImportListProviderType::Tmdb,
        enabled: true,
        action: ImportListAction::BrowseOnly,
        media_filter: ImportListMediaFilter::All,
        config: sample_tmdb_config(list_id),
        secret_override: None,
        trakt_oauth_grant_id: None,
        oauth_grant_id: None,
        show_on_discover: true,
        discover_sort_order: 10,
        shared_with_users: shared,
        target_library_id: None,
        quality_profile_id: None,
        root_folder_id: None,
        monitored: false,
        search_on_add: false,
        min_rating: None,
        min_year: None,
        max_items_per_sync: 50,
        sync_interval_minutes: 60,
        request_user_id: None,
        tag_ids: Vec::new(),
    }
}

fn personal_create_input(
    name: &str,
    list_id: u64,
    action: ImportListAction,
) -> CreatePersonalImportListInput {
    CreatePersonalImportListInput {
        name: name.to_string(),
        provider: ImportListProviderType::Tmdb,
        enabled: true,
        action,
        media_filter: ImportListMediaFilter::All,
        config: sample_tmdb_config(list_id),
        secret_override: None,
        oauth_grant_id: None,
        show_on_discover: true,
        discover_sort_order: 20,
        min_rating: None,
        min_year: None,
        max_items_per_sync: 50,
        sync_interval_minutes: 60,
    }
}

#[tokio::test]
async fn multi_user_banner_visibility_and_sharing_modes() {
    let (_dir, rt) = test_runtime_without_ffprobe("multi_user_banner.sqlite", false).await;

    let (admin, _) = rt
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.test".to_string()),
                password: secrecy::SecretString::from("password1234".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("setup admin");

    let global = rt
        .import_lists
        .create(global_create_input("Admin Picks", 701, false))
        .await
        .expect("create global list");
    assert!(!global.shared_with_users);

    // Single active user: banner stays hidden; admin sees own global list on Discover.
    let single_status = rt
        .import_lists
        .get_multi_user_status()
        .await
        .expect("status");
    assert_eq!(single_status.total_active_users, 1);
    assert!(!single_status.show_banner);

    let admin_shelves = rt
        .read_models
        .list_discover_shelves_catalog_for_actor(&admin)
        .await
        .expect("admin shelves");
    assert!(admin_shelves.iter().any(|s| s.import_list_id == Some(global.id)));

    // Add a second active user (Requester). Banner turns on; unshared global list is private.
    let req_role = roles::Entity::find()
        .filter(roles::Column::Name.eq(ROLE_REQUESTER))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("Requester role");
    rt.iam
        .create_user(
            CreateUserInput {
                username: "bob".to_string(),
                email: Some("bob@example.test".to_string()),
                password: Some(secrecy::SecretString::from("password1234".to_string())),
                role_ids: vec![RoleId::new(req_role.id)],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .expect("create bob");
    let (bob, _) = rt
        .auth
        .login_local("bob", "password1234", None, None)
        .await
        .expect("login bob");

    let multi_status = rt
        .import_lists
        .get_multi_user_status()
        .await
        .expect("multi status");
    assert_eq!(multi_status.total_active_users, 2);
    assert!(multi_status.show_banner);

    let shelf_key = format!("list:{}", global.id.as_i64());
    let bob_shelves = rt
        .read_models
        .list_discover_shelves_catalog_for_actor(&bob)
        .await
        .expect("bob shelves");
    assert!(!bob_shelves.iter().any(|s| s.import_list_id == Some(global.id)));
    assert!(matches!(
        rt.read_models
            .discover_shelf_for_actor(&bob, &shelf_key, 1)
            .await,
        Err(CoreError::NotFound(_))
    ));

    // ShareAll marks global lists shared and dismisses the banner.
    let after_share = rt
        .import_lists
        .apply_multi_user_sharing_mode(MultiUserSharingMode::ShareAll)
        .await
        .expect("share all");
    assert!(!after_share.show_banner);

    let bob_shelves = rt
        .read_models
        .list_discover_shelves_catalog_for_actor(&bob)
        .await
        .expect("bob shelves after share");
    assert!(bob_shelves.iter().any(|s| s.import_list_id == Some(global.id)));
    let bob_items = rt
        .read_models
        .discover_shelf_for_actor(&bob, &shelf_key, 1)
        .await
        .expect("bob can read shared shelf");
    assert!(bob_items.is_empty());

    // Per-user hide affects only bob, not admin.
    rt.import_lists
        .set_shared_list_visibility(global.id, true, &bob)
        .await
        .expect("bob hides global list");
    let bob_hidden_shelves = rt
        .read_models
        .list_discover_shelves_catalog_for_actor(&bob)
        .await
        .expect("bob hidden shelves");
    assert!(
        !bob_hidden_shelves
            .iter()
            .any(|s| s.import_list_id == Some(global.id))
    );
    assert!(matches!(
        rt.read_models
            .discover_shelf_for_actor(&bob, &shelf_key, 1)
            .await,
        Err(CoreError::NotFound(_))
    ));
    let admin_still_sees = rt
        .read_models
        .list_discover_shelves_catalog_for_actor(&admin)
        .await
        .expect("admin still sees global list");
    assert!(
        admin_still_sees
            .iter()
            .any(|s| s.import_list_id == Some(global.id))
    );

    // Unhiding restores bob's visibility.
    rt.import_lists
        .set_shared_list_visibility(global.id, false, &bob)
        .await
        .expect("bob unhides global list");
    let bob_restored = rt
        .read_models
        .list_discover_shelves_catalog_for_actor(&bob)
        .await
        .expect("bob restored shelves");
    assert!(bob_restored.iter().any(|s| s.import_list_id == Some(global.id)));

    // AdminOnly reverts global list to private.
    rt.import_lists
        .apply_multi_user_sharing_mode(MultiUserSharingMode::AdminOnly)
        .await
        .expect("admin only");
    let bob_after_private = rt
        .read_models
        .list_discover_shelves_catalog_for_actor(&bob)
        .await
        .expect("bob after admin only");
    assert!(
        !bob_after_private
            .iter()
            .any(|s| s.import_list_id == Some(global.id))
    );
}

#[tokio::test]
async fn personal_lists_crud_cap_isolation_and_permissions() {
    let (_dir, rt) = test_runtime_without_ffprobe("personal_lists_crud.sqlite", false).await;
    let (admin, alice, _) = setup_admin_and_requester(&rt).await;

    // Create a Viewer user without lists.personal.
    let viewer_role = roles::Entity::find()
        .filter(roles::Column::Name.eq(ROLE_VIEWER))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("Viewer role");
    rt.iam
        .create_user(
            CreateUserInput {
                username: "charlie".to_string(),
                email: Some("charlie@example.test".to_string()),
                password: Some(secrecy::SecretString::from("password1234".to_string())),
                role_ids: vec![RoleId::new(viewer_role.id)],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .expect("create viewer");
    let (viewer, _) = rt
        .auth
        .login_local("charlie", "password1234", None, None)
        .await
        .expect("login viewer");

    // Viewer lacks lists.personal -> Forbidden.
    assert!(matches!(
        rt.import_lists
            .create_personal(
                personal_create_input("Nope", 100, ImportListAction::BrowseOnly),
                &viewer,
            )
            .await,
        Err(CoreError::Forbidden(_))
    ));

    // AddToLibrary is always Forbidden for personal lists.
    assert!(matches!(
        rt.import_lists
            .create_personal(
                personal_create_input("Bad", 101, ImportListAction::AddToLibrary),
                &alice,
            )
            .await,
        Err(CoreError::Forbidden(_))
    ));

    // Create BrowseOnly and CreateRequest personal lists; verify out-of-range bounds fail closed.
    let mut bad_max_items =
        personal_create_input("Alice Movies", 200, ImportListAction::BrowseOnly);
    bad_max_items.max_items_per_sync = 500;
    assert!(matches!(
        rt.import_lists.create_personal(bad_max_items, &alice).await,
        Err(CoreError::Validation { .. })
    ));

    let mut bad_interval =
        personal_create_input("Alice Movies", 200, ImportListAction::BrowseOnly);
    bad_interval.sync_interval_minutes = 5;
    assert!(matches!(
        rt.import_lists.create_personal(bad_interval, &alice).await,
        Err(CoreError::Validation { .. })
    ));

    let mut bounded_input =
        personal_create_input("Alice Movies", 200, ImportListAction::BrowseOnly);
    bounded_input.max_items_per_sync = 100;
    bounded_input.sync_interval_minutes = 60;
    let first = rt
        .import_lists
        .create_personal(bounded_input, &alice)
        .await
        .expect("create first personal list");
    assert_eq!(first.owner_user_id, Some(alice.user_id));
    assert!(!first.shared_with_users);
    assert_eq!(first.max_items_per_sync, 100);
    assert_eq!(first.sync_interval_minutes, 60);

    let second = rt
        .import_lists
        .create_personal(
            personal_create_input("Alice Requests", 201, ImportListAction::CreateRequest),
            &alice,
        )
        .await
        .expect("create second personal list");
    assert_eq!(second.request_user_id, Some(alice.user_id));

    // Tenant isolation: admin & viewer cannot see, fetch, update, or delete alice's personal list.
    let admin_global_lists = rt.import_lists.list().await.expect("admin global list");
    assert!(admin_global_lists.iter().all(|l| l.id != first.id));
    assert!(matches!(
        rt.import_lists.get(first.id).await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        rt.import_lists.delete(first.id).await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        rt.import_lists.get_personal(first.id, &admin).await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        rt.import_lists.delete_personal(first.id, &viewer).await,
        Err(CoreError::Forbidden(_))
    ));
    assert!(matches!(
        rt.import_lists.delete_personal(first.id, &admin).await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        rt.import_lists
            .update_personal(
                first.id,
                UpdatePersonalImportListInput {
                    name: "Hijack".to_string(),
                    enabled: true,
                    action: ImportListAction::BrowseOnly,
                    media_filter: ImportListMediaFilter::All,
                    config: sample_tmdb_config(200),
                    secret_override: None,
                    clear_secret: None,
                    oauth_grant_id: None,
                    show_on_discover: true,
                    discover_sort_order: 1,
                    min_rating: None,
                    min_year: None,
                    max_items_per_sync: 20,
                    sync_interval_minutes: 60,
                },
                &admin,
            )
            .await,
        Err(CoreError::NotFound(_))
    ));

    let alice_shelf_key = format!("list:{}", first.id.as_i64());
    let admin_shelves = rt
        .read_models
        .list_discover_shelves_catalog_for_actor(&admin)
        .await
        .expect("admin shelves");
    assert!(!admin_shelves.iter().any(|s| s.import_list_id == Some(first.id)));
    assert!(matches!(
        rt.read_models
            .discover_shelf_for_actor(&admin, &alice_shelf_key, 1)
            .await,
        Err(CoreError::NotFound(_))
    ));

    let alice_shelves = rt
        .read_models
        .list_discover_shelves_catalog_for_actor(&alice)
        .await
        .expect("alice shelves");
    assert!(alice_shelves.iter().any(|s| s.import_list_id == Some(first.id)));

    // 15-list cap enforcement (2 already created -> create 13 more, 16th fails).
    for idx in 3..=DEFAULT_MAX_PERSONAL_LISTS_PER_USER {
        rt.import_lists
            .create_personal(
                personal_create_input(
                    &format!("Alice List {idx}"),
                    300 + idx as u64,
                    ImportListAction::BrowseOnly,
                ),
                &alice,
            )
            .await
            .expect("create within cap");
    }
    assert!(matches!(
        rt.import_lists
            .create_personal(
                personal_create_input("Alice List 16", 999, ImportListAction::BrowseOnly),
                &alice,
            )
            .await,
        Err(CoreError::Validation { .. })
    ));
}

#[tokio::test]
async fn legacy_watchlist_links_migration_is_idempotent() {
    let (_dir, rt) = test_runtime_without_ffprobe("legacy_watchlist_migration.sqlite", false).await;
    let (_, alice, _) = setup_admin_and_requester(&rt).await;
    let uid = alice.user_id.to_string();
    let now = Utc::now().fixed_offset();

    let mdblist_aad = format!("user_watchlist_links:{uid}:mdblist:api_key");
    let mdblist_enc = rt
        .secret_key
        .encrypt_with_aad("legacy-mdblist-key", mdblist_aad.as_bytes())
        .expect("encrypt mdblist");
    let trakt_aad = format!("user_watchlist_links:{uid}:trakt:oauth_token");
    let trakt_enc = rt
        .secret_key
        .encrypt_with_aad("legacy-trakt-token", trakt_aad.as_bytes())
        .expect("encrypt trakt");

    let db = rt.db.clone();
    let uid_clone = uid.clone();
    db.write_tx(|tx| {
        Box::pin(async move {
            user_watchlist_links::ActiveModel {
                user_id: Set(uid_clone.clone()),
                provider: Set("mdblist".to_string()),
                external_subject: Set("mdb-sub".to_string()),
                external_username: Set(Some("alice_mdb".to_string())),
                api_key_enc: Set(mdblist_enc),
                auto_request_enabled: Set(false),
                token_stale: Set(false),
                metadata_json: Set(None),
                token_updated_at: Set(Some(now)),
                last_synced_at: Set(None),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            user_watchlist_links::ActiveModel {
                user_id: Set(uid_clone),
                provider: Set("trakt".to_string()),
                external_subject: Set("trakt-sub".to_string()),
                external_username: Set(Some("alice_trakt".to_string())),
                api_key_enc: Set(trakt_enc),
                auto_request_enabled: Set(true),
                token_stale: Set(false),
                metadata_json: Set(None),
                token_updated_at: Set(Some(now)),
                last_synced_at: Set(None),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            Ok::<(), CoreError>(())
        })
    })
    .await
    .expect("seed legacy links");

    // Reset migration flag so startup migration runs fresh.
    let reset = ImportListsSettings {
        legacy_watchlist_migrated: false,
        ..Default::default()
    };
    rt.config_store
        .set_json(CONFIG_KEY_IMPORT_LISTS_SETTINGS, &reset, 1)
        .await
        .expect("reset flag");

    let first_migrated = rt
        .import_lists
        .migrate_legacy_watchlist_links_if_needed()
        .await
        .expect("first migration");
    assert_eq!(first_migrated, 2);

    let rows = import_lists::Entity::find()
        .filter(import_lists::Column::OwnerUserId.eq(&uid))
        .all(rt.db.read().conn())
        .await
        .expect("query migrated lists");
    assert_eq!(rows.len(), 2);

    let mdb = rows
        .iter()
        .find(|r| r.provider == "mdblist")
        .expect("migrated mdblist");
    assert_eq!(mdb.action, "browse_only");
    let mdb_secret = rt
        .secret_key
        .decrypt_with_aad(
            mdb.secret_enc.as_deref().expect("mdb secret"),
            format!("import_list:{}:secret", mdb.id).as_bytes(),
        )
        .expect("decrypt migrated mdblist");
    assert_eq!(mdb_secret.expose_secret(), "legacy-mdblist-key");

    let trakt = rows
        .iter()
        .find(|r| r.provider == "trakt")
        .expect("migrated trakt");
    assert_eq!(trakt.action, "create_request");
    assert_eq!(trakt.request_user_id.as_deref(), Some(uid.as_str()));
    let trakt_secret = rt
        .secret_key
        .decrypt_with_aad(
            trakt.secret_enc.as_deref().expect("trakt secret"),
            format!("import_list:{}:secret", trakt.id).as_bytes(),
        )
        .expect("decrypt migrated trakt");
    assert_eq!(trakt_secret.expose_secret(), "legacy-trakt-token");

    // Legacy rows must be deleted atomically so scheduled watchlist sync jobs cannot ghost-request.
    let remaining_legacy = user_watchlist_links::Entity::find()
        .filter(user_watchlist_links::Column::UserId.eq(&uid))
        .all(rt.db.read().conn())
        .await
        .expect("query remaining legacy links");
    assert!(
        remaining_legacy.is_empty(),
        "expected migrated user_watchlist_links rows to be deleted, found {}",
        remaining_legacy.len()
    );

    // Second call is strictly idempotent.
    let second_migrated = rt
        .import_lists
        .migrate_legacy_watchlist_links_if_needed()
        .await
        .expect("second migration");
    assert_eq!(second_migrated, 0);
}

#[tokio::test]
async fn personal_mdblist_never_falls_back_to_admin_global_api_key() {
    let (_dir, rt) = test_runtime_without_ffprobe("personal_mdblist_isolation.sqlite", false).await;
    let (_, alice, _) = setup_admin_and_requester(&rt).await;

    // Seed a legacy global admin MDBList API key.
    let mut secrets = MetadataSecrets::default();
    secrets.mdblist_api_key = Some("admin-secret-mdblist-key".to_string());
    rt.config_store
        .set_secret_json(CONFIG_KEY_METADATA_SECRETS, &secrets, 1)
        .await
        .expect("seed global mdblist secret");

    let cfg = serde_json::json!({ "list_kind": "watchlist", "limit": 20 });

    // 1. Enabled personal MDBList list without personal key/OAuth must be rejected.
    assert!(matches!(
        rt.import_lists
            .create_personal(
                CreatePersonalImportListInput {
                    name: "Alice MDBList".to_string(),
                    provider: ImportListProviderType::MdbList,
                    enabled: true,
                    action: ImportListAction::BrowseOnly,
                    media_filter: ImportListMediaFilter::All,
                    config: cfg.clone(),
                    secret_override: None,
                    oauth_grant_id: None,
                    show_on_discover: true,
                    discover_sort_order: 10,
                    min_rating: None,
                    min_year: None,
                    max_items_per_sync: 20,
                    sync_interval_minutes: 60,
                },
                &alice,
            )
            .await,
        Err(CoreError::Validation { .. })
    ));

    // 2. Personal test without personal key/OAuth must be rejected.
    assert!(matches!(
        rt.import_lists
            .test_personal_list(
                ImportListProviderType::MdbList,
                &cfg,
                None,
                None,
                None,
                false,
                alice.user_id,
            )
            .await,
        Err(CoreError::Validation { .. })
    ));

    // 3. Personal browse without personal key/OAuth must be rejected.
    assert!(matches!(
        rt.import_lists
            .browse_personal_mdblist_lists("user", alice.user_id, None, None, None)
            .await,
        Err(CoreError::Validation { .. })
    ));
}

#[tokio::test]
async fn import_list_sync_level_reconciles_safely_with_provenance_and_empty_fetch_guard() {
    use std::sync::{Arc, Mutex};
    use marquee_core::{
        CreateLibraryInput, UpdateImportListInput,
    };
    use marquee_db::entities::{
        import_list_managed_targets, media_files, version_targets,
    };
    use marquee_domain::{
        ImportListSyncLevel, MediaType, MinimumAvailability, MonitorPreset, ScanLabelMode,
        ScanProfileMode,
    };
    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    struct DynamicJson(Arc<Mutex<serde_json::Value>>);
    impl Respond for DynamicJson {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let body = self.0.lock().unwrap().clone();
            ResponseTemplate::new(200).set_body_json(body)
        }
    }

    let (dir, rt) = test_runtime_without_ffprobe("import_list_sync_level.sqlite", false).await;
    let lib_root = dir.path().join("movies");
    std::fs::create_dir_all(&lib_root).unwrap();

    let (admin, _) = rt
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.test".to_string()),
                password: secrecy::SecretString::from("password1234".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("setup admin");

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: true,
            root_folders: vec![lib_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create movie library");

    let now = Utc::now().fixed_offset();

    let feed_a_payload = Arc::new(Mutex::new(serde_json::json!([
        { "tmdbId": 550, "title": "Fight Club", "year": 1999, "media_type": "movie" },
        { "tmdbId": 603, "title": "The Matrix", "year": 1999, "media_type": "movie" }
    ])));
    let feed_b_payload = Arc::new(Mutex::new(serde_json::json!([
        { "tmdbId": 603, "title": "The Matrix", "year": 1999, "media_type": "movie" }
    ])));

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/list-a.json"))
        .respond_with(DynamicJson(feed_a_payload.clone()))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/list-b.json"))
        .respond_with(DynamicJson(feed_b_payload.clone()))
        .mount(&srv)
        .await;

    let make_update = |name: &str, url: &str, sync_level: ImportListSyncLevel| UpdateImportListInput {
        name: name.to_string(),
        enabled: true,
        action: ImportListAction::AddToLibrary,
        media_filter: ImportListMediaFilter::Movie,
        config: serde_json::json!({
            "url": url,
            "default_media_type": "movie",
            "limit": 20
        }),
        secret_override: None,
        clear_secret: None,
        trakt_oauth_grant_id: None,
        oauth_grant_id: None,
        show_on_discover: false,
        shared_with_users: false,
        discover_sort_order: 10,
        target_library_id: Some(lib.id),
        quality_profile_id: None,
        root_folder_id: None,
        monitored: true,
        search_on_add: false,
        min_rating: None,
        min_year: None,
        max_items_per_sync: 20,
        sync_interval_minutes: 60,
        sync_level,
        request_user_id: None,
        tag_ids: vec![],
    };

    let url_a = format!("{}/list-a.json", srv.uri());
    let url_b = format!("{}/list-b.json", srv.uri());

    let list_a = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                name: "List A".to_string(),
                provider: ImportListProviderType::CustomJson,
                enabled: true,
                action: ImportListAction::AddToLibrary,
                media_filter: ImportListMediaFilter::Movie,
                config: serde_json::json!({ "url": url_a, "default_media_type": "movie", "limit": 20 }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 10,
                target_library_id: Some(lib.id),
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
                sync_level: ImportListSyncLevel::Disabled,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("create list A");

    let list_b = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                name: "List B".to_string(),
                provider: ImportListProviderType::CustomJson,
                enabled: true,
                action: ImportListAction::AddToLibrary,
                media_filter: ImportListMediaFilter::Movie,
                config: serde_json::json!({ "url": url_b, "default_media_type": "movie", "limit": 20 }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 11,
                target_library_id: Some(lib.id),
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
                sync_level: ImportListSyncLevel::Disabled,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .expect("create list B");

    // Initial sync: list A adds 550 & 603; list B also claims provenance on 603.
    let s1 = rt
        .import_lists
        .sync_list(list_a.id, CancellationToken::new())
        .await
        .expect("sync A initial");
    assert_eq!(s1.added_to_library, 2);
    let _ = rt
        .import_lists
        .sync_list(list_b.id, CancellationToken::new())
        .await
        .expect("sync B initial");

    let prov_a_rows = import_list_managed_targets::Entity::find()
        .filter(import_list_managed_targets::Column::ImportListId.eq(list_a.id.as_i64()))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(prov_a_rows.len(), 2, "list A should record provenance for both added movies");
    let target_a_id = prov_a_rows
        .iter()
        .find(|r| r.tmdb_id == 550)
        .expect("provenance for 550")
        .version_target_id;
    let target_b_id = prov_a_rows
        .iter()
        .find(|r| r.tmdb_id == 603)
        .expect("provenance for 603")
        .version_target_id;
    let target_a = version_targets::Entity::find_by_id(target_a_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("target A created");

    // 1. Empty upstream fetch safety: must never unmonitor/remove managed targets.
    *feed_a_payload.lock().unwrap() = serde_json::json!([]);
    rt.import_lists
        .update_for_actor(
            list_a.id,
            make_update("List A", &url_a, ImportListSyncLevel::Unmonitor),
            Some(&admin),
        )
        .await
        .unwrap();
    let empty_out = rt
        .import_lists
        .sync_list(list_a.id, CancellationToken::new())
        .await
        .expect("sync A empty");
    assert_eq!(empty_out.unmonitored, 0, "empty fetch must never unmonitor targets");
    assert!(
        version_targets::Entity::find_by_id(target_a.id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .monitored
    );

    // 2. Non-empty fetch dropping 550 & 603 (keeps 155)
    *feed_a_payload.lock().unwrap() = serde_json::json!([
        { "tmdbId": 155, "title": "The Dark Knight", "year": 2008, "media_type": "movie" }
    ]);

    // 2a. Disabled
    rt.import_lists
        .update_for_actor(
            list_a.id,
            make_update("List A", &url_a, ImportListSyncLevel::Disabled),
            Some(&admin),
        )
        .await
        .unwrap();
    let disabled_out = rt
        .import_lists
        .sync_list(list_a.id, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(disabled_out.unmonitored, 0);
    assert_eq!(disabled_out.removed, 0);
    assert_eq!(disabled_out.sync_level_logged, 0);
    assert!(
        version_targets::Entity::find_by_id(target_a.id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .monitored
    );

    // 2b. LogOnly (shared 603 skipped; only 550 logged)
    rt.import_lists
        .update_for_actor(
            list_a.id,
            make_update("List A", &url_a, ImportListSyncLevel::LogOnly),
            Some(&admin),
        )
        .await
        .unwrap();
    let log_out = rt
        .import_lists
        .sync_list(list_a.id, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(log_out.sync_level_logged, 1);
    assert!(
        version_targets::Entity::find_by_id(target_a.id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .monitored
    );

    // 2c. Unmonitor (unmonitors 550; leaves shared 603 monitored)
    rt.import_lists
        .update_for_actor(
            list_a.id,
            make_update("List A", &url_a, ImportListSyncLevel::Unmonitor),
            Some(&admin),
        )
        .await
        .unwrap();
    let unmon_out = rt
        .import_lists
        .sync_list(list_a.id, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(unmon_out.unmonitored, 1);
    assert!(
        !version_targets::Entity::find_by_id(target_a.id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .monitored
    );
    assert!(
        version_targets::Entity::find_by_id(target_b_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .monitored,
        "shared target managed by list B must remain monitored"
    );

    // 2d. RemoveAndKeepFiles: re-insert provenance for target A, attach a real file on disk, and verify DB row removed while file stays.
    let movie_dir = lib_root.join("Fight Club (1999)");
    std::fs::create_dir_all(&movie_dir).unwrap();
    let movie_file = movie_dir.join("Fight Club (1999).mkv");
    std::fs::write(&movie_file, b"keep-me-on-disk").unwrap();
    let list_a_id_raw = list_a.id.as_i64();
    let target_a_id_raw = target_a.id;
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                media_files::ActiveModel {
                    version_target_id: Set(target_a_id_raw),
                    relative_path: Set("Fight Club (1999)/Fight Club (1999).mkv".to_string()),
                    size_bytes: Set(15),
                    quality_tier: Set(Some("Bluray-1080p".to_string())),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                import_list_managed_targets::ActiveModel {
                    import_list_id: Set(list_a_id_raw),
                    version_target_id: Set(target_a_id_raw),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(550),
                    added_at: Set(now),
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .expect("seed file and provenance for target A");

    rt.import_lists
        .update_for_actor(
            list_a.id,
            make_update("List A", &url_a, ImportListSyncLevel::RemoveAndKeepFiles),
            Some(&admin),
        )
        .await
        .unwrap();
    let rm_out = rt
        .import_lists
        .sync_list(list_a.id, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(rm_out.removed, 1);
    assert!(
        version_targets::Entity::find_by_id(target_a.id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .is_none(),
        "target A DB record should be removed"
    );
    assert!(
        movie_file.exists(),
        "remove_and_keep_files must preserve the media file on disk"
    );
    assert!(
        version_targets::Entity::find_by_id(target_b_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .is_some(),
        "shared target managed by list B must remain present"
    );

    // Non-AddToLibrary lists must persist sync_level as Disabled on create and reset on update.
    let browse_list = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                name: "Browse Only Clamped".to_string(),
                provider: ImportListProviderType::CustomJson,
                enabled: false,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::Movie,
                config: serde_json::json!({
                    "url": url_a,
                    "default_media_type": "movie",
                    "limit": 20
                }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 20,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: false,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
                sync_level: ImportListSyncLevel::RemoveAndKeepFiles,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .unwrap();
    assert_eq!(browse_list.sync_level, ImportListSyncLevel::Disabled);

    let req_list = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                name: "Request Clamped".to_string(),
                provider: ImportListProviderType::CustomJson,
                enabled: false,
                action: ImportListAction::CreateRequest,
                media_filter: ImportListMediaFilter::Movie,
                config: serde_json::json!({
                    "url": url_a,
                    "default_media_type": "movie",
                    "limit": 20
                }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 21,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: false,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
                sync_level: ImportListSyncLevel::RemoveAndKeepFiles,
                request_user_id: Some(admin.user_id),
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .unwrap();
    assert_eq!(req_list.sync_level, ImportListSyncLevel::Disabled);

    let mut downgrade_update = make_update("List A", &url_a, ImportListSyncLevel::RemoveAndKeepFiles);
    downgrade_update.action = ImportListAction::BrowseOnly;
    let downgraded = rt
        .import_lists
        .update_for_actor(list_a.id, downgrade_update, Some(&admin))
        .await
        .unwrap();
    assert_eq!(downgraded.sync_level, ImportListSyncLevel::Disabled);
}

#[tokio::test]
async fn import_list_security_audit_regressions() {
    use marquee_core::{
        CoreError, CreateImportListInput, CreatePersonalImportListInput, UpdateImportListInput,
    };
    use marquee_domain::{
        ImportListAction, ImportListMediaFilter, ImportListProviderType, ImportListSyncLevel, TagId,
    };

    let (_dir, rt) = test_runtime_without_ffprobe("import_lists_audit_regressions.sqlite", false).await;
    let (admin, requester, _req_role_id) = setup_admin_and_requester(&rt).await;

    // 1. [C-1] Personal lists reject CustomJson / CustomRss on both create and test.
    for provider in [
        ImportListProviderType::CustomJson,
        ImportListProviderType::CustomRss,
    ] {
        let cfg = serde_json::json!({ "url": "http://127.0.0.1:8080/feed", "limit": 10 });
        let create_err = rt
            .import_lists
            .create_personal(
                CreatePersonalImportListInput {
                    name: "Evil Internal Feed".to_string(),
                    provider,
                    enabled: true,
                    action: ImportListAction::BrowseOnly,
                    media_filter: ImportListMediaFilter::Movie,
                    config: cfg.clone(),
                    secret_override: None,
                    oauth_grant_id: None,
                    show_on_discover: false,
                    discover_sort_order: 10,
                    min_rating: None,
                    min_year: None,
                    max_items_per_sync: 10,
                    sync_interval_minutes: 60,
                },
                &requester,
            )
            .await;
        assert!(
            matches!(create_err, Err(CoreError::Validation { .. })),
            "personal create must reject {provider:?}: {create_err:?}"
        );
        let test_err = rt
            .import_lists
            .test_personal_list(provider, &cfg, None, None, None, false, requester.user_id)
            .await;
        assert!(
            matches!(test_err, Err(CoreError::Validation { .. })),
            "personal test must reject {provider:?}: {test_err:?}"
        );
    }

    // 2. [H-9 / M-9] Validation rejects >100 tag_ids, control chars in name, out-of-range rating/year/interval.
    let too_many_tags: Vec<TagId> = (1..=101).map(TagId::new).collect();
    let tag_err = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                name: "Tag Overflow".to_string(),
                provider: ImportListProviderType::Letterboxd,
                enabled: false,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::Movie,
                config: serde_json::json!({ "username": "alice", "limit": 10 }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 10,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: false,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 10,
                sync_interval_minutes: 60,
                sync_level: ImportListSyncLevel::Disabled,
                request_user_id: None,
                tag_ids: too_many_tags,
            },
            Some(&admin),
        )
        .await;
    assert!(matches!(tag_err, Err(CoreError::Validation { .. })));

    for (name, min_rating, min_year, interval) in [
        ("Bad\nName", None, None, 60),
        ("Bad Rating High", Some(101.0), None, 60),
        ("Bad Rating NaN", Some(f64::NAN), None, 60),
        ("Bad Year", None, Some(1500), 60),
        ("Bad Interval", None, None, 50_000),
    ] {
        let err = rt
            .import_lists
            .create_for_actor(
                CreateImportListInput {
                    name: name.to_string(),
                    provider: ImportListProviderType::Letterboxd,
                    enabled: false,
                    action: ImportListAction::BrowseOnly,
                    media_filter: ImportListMediaFilter::Movie,
                    config: serde_json::json!({ "username": "alice", "limit": 10 }),
                    secret_override: None,
                    trakt_oauth_grant_id: None,
                    oauth_grant_id: None,
                    show_on_discover: false,
                    shared_with_users: false,
                    discover_sort_order: 10,
                    target_library_id: None,
                    quality_profile_id: None,
                    root_folder_id: None,
                    monitored: false,
                    search_on_add: false,
                    min_rating,
                    min_year,
                    max_items_per_sync: 10,
                    sync_interval_minutes: interval,
                    sync_level: ImportListSyncLevel::Disabled,
                    request_user_id: None,
                    tag_ids: vec![],
                },
                Some(&admin),
            )
            .await;
        assert!(
            matches!(err, Err(CoreError::Validation { .. })),
            "expected validation error for ({name}, {min_rating:?}, {min_year:?}, {interval}): {err:?}"
        );
    }

    // 3. [H-1] RemoveAndKeepFiles requires library.delete permission.
    let mut no_del = admin.clone();
    no_del.permissions.remove("library.delete");
    let del_err = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                name: "Delete Escalation".to_string(),
                provider: ImportListProviderType::Letterboxd,
                enabled: false,
                action: ImportListAction::AddToLibrary,
                media_filter: ImportListMediaFilter::Movie,
                config: serde_json::json!({ "username": "alice", "limit": 10 }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 10,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 10,
                sync_interval_minutes: 60,
                sync_level: ImportListSyncLevel::RemoveAndKeepFiles,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&no_del),
        )
        .await;
    assert!(
        matches!(del_err, Err(CoreError::Forbidden(_))),
        "missing library.delete must reject RemoveAndKeepFiles: {del_err:?}"
    );
    // Scoped check: update_for_actor also rejects RemoveAndKeepFiles without library.delete.
    let safe_list = rt
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                name: "Safe Global".to_string(),
                provider: ImportListProviderType::Letterboxd,
                enabled: false,
                action: ImportListAction::AddToLibrary,
                media_filter: ImportListMediaFilter::Movie,
                config: serde_json::json!({ "username": "alice", "limit": 10 }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                shared_with_users: false,
                discover_sort_order: 10,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 10,
                sync_interval_minutes: 60,
                sync_level: ImportListSyncLevel::Disabled,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&admin),
        )
        .await
        .unwrap();
    let up_err = rt
        .import_lists
        .update_for_actor(
            safe_list.id,
            UpdateImportListInput {
                name: "Safe Global".to_string(),
                enabled: false,
                action: ImportListAction::AddToLibrary,
                media_filter: ImportListMediaFilter::Movie,
                config: serde_json::json!({ "username": "alice", "limit": 10 }),
                secret_override: None,
                clear_secret: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                discover_sort_order: 10,
                shared_with_users: false,
                sync_level: ImportListSyncLevel::RemoveAndKeepFiles,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: true,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 10,
                sync_interval_minutes: 60,
                request_user_id: None,
                tag_ids: vec![],
            },
            Some(&no_del),
        )
        .await;
    assert!(
        matches!(up_err, Err(CoreError::Forbidden(_))),
        "update without library.delete must reject RemoveAndKeepFiles: {up_err:?}"
    );
}

#[tokio::test]
async fn scoped_api_key_cannot_create_or_update_personal_create_request_list() {
    let (_dir, rt) = test_runtime_without_ffprobe("personal_scoped_guard.sqlite", false).await;
    let (admin, _requester, _role_id) = setup_admin_and_requester(&rt).await;

    // Create a scoped Admin API key carrying lists.personal + requests.create, but missing
    // requests.auto_approve / full Admin privilege.
    let (_, raw_key) = rt
        .auth
        .create_api_key(
            admin.user_id,
            "Scoped Personal List Key",
            Some(vec![
                "lists.personal".to_string(),
                "requests.create".to_string(),
            ]),
        )
        .await
        .expect("create scoped api key");
    let scoped = rt
        .auth
        .authenticate_api_key(&raw_key)
        .await
        .expect("authenticate scoped api key");

    // Scoped key MUST be rejected on create_personal with CreateRequest.
    let create_err = rt
        .import_lists
        .create_personal(
            CreatePersonalImportListInput {
                name: "Scoped Auto Request".to_string(),
                provider: ImportListProviderType::Tmdb,
                enabled: false,
                action: ImportListAction::CreateRequest,
                media_filter: ImportListMediaFilter::Movie,
                config: sample_tmdb_config(101),
                secret_override: None,
                oauth_grant_id: None,
                show_on_discover: false,
                discover_sort_order: 10,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
            },
            &scoped,
        )
        .await
        .expect_err("scoped API key must not create personal CreateRequest list");
    assert!(matches!(create_err, CoreError::Forbidden(_)));

    // Scoped key CAN create a BrowseOnly list, then MUST be rejected when switching it to CreateRequest.
    let browse_list = rt
        .import_lists
        .create_personal(
            CreatePersonalImportListInput {
                name: "Scoped Browse Only".to_string(),
                provider: ImportListProviderType::Tmdb,
                enabled: false,
                action: ImportListAction::BrowseOnly,
                media_filter: ImportListMediaFilter::Movie,
                config: sample_tmdb_config(102),
                secret_override: None,
                oauth_grant_id: None,
                show_on_discover: false,
                discover_sort_order: 10,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
            },
            &scoped,
        )
        .await
        .expect("scoped key may create BrowseOnly personal list");

    let update_err = rt
        .import_lists
        .update_personal(
            browse_list.id,
            UpdatePersonalImportListInput {
                name: "Scoped Escalate".to_string(),
                enabled: false,
                action: ImportListAction::CreateRequest,
                media_filter: ImportListMediaFilter::Movie,
                config: sample_tmdb_config(102),
                secret_override: None,
                clear_secret: None,
                oauth_grant_id: None,
                show_on_discover: false,
                discover_sort_order: 10,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
            },
            &scoped,
        )
        .await
        .expect_err("scoped API key must not switch personal list to CreateRequest");
    assert!(matches!(update_err, CoreError::Forbidden(_)));

    // Interactive Session principal succeeds on both create_personal and update_personal (CreateRequest).
    let created = rt
        .import_lists
        .create_personal(
            CreatePersonalImportListInput {
                name: "Session Auto Request".to_string(),
                provider: ImportListProviderType::Tmdb,
                enabled: false,
                action: ImportListAction::CreateRequest,
                media_filter: ImportListMediaFilter::Movie,
                config: sample_tmdb_config(103),
                secret_override: None,
                oauth_grant_id: None,
                show_on_discover: false,
                discover_sort_order: 10,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
            },
            &admin,
        )
        .await
        .expect("interactive session may create personal CreateRequest list");
    assert_eq!(created.action, ImportListAction::CreateRequest);

    let updated = rt
        .import_lists
        .update_personal(
            browse_list.id,
            UpdatePersonalImportListInput {
                name: "Session Auto Request Update".to_string(),
                enabled: false,
                action: ImportListAction::CreateRequest,
                media_filter: ImportListMediaFilter::Movie,
                config: sample_tmdb_config(102),
                secret_override: None,
                clear_secret: None,
                oauth_grant_id: None,
                show_on_discover: false,
                discover_sort_order: 10,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
            },
            &admin,
        )
        .await
        .expect("interactive session may switch personal list to CreateRequest");
    assert_eq!(updated.action, ImportListAction::CreateRequest);
}

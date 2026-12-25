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
                password: "password1234".to_string(),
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
                password: Some("password1234".to_string()),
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
                password: Some("password1234".to_string()),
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

    // Create BrowseOnly and CreateRequest personal lists; verify clamping.
    let mut clamped_input =
        personal_create_input("Alice Movies", 200, ImportListAction::BrowseOnly);
    clamped_input.max_items_per_sync = 500;
    clamped_input.sync_interval_minutes = 5;
    let first = rt
        .import_lists
        .create_personal(clamped_input, &alice)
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

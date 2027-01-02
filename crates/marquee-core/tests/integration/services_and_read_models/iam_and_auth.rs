//! IAM last-admin guards, RBAC anti-escalation, secret encryption, and external auth (Plex/Jellyfin/OIDC) tests.

use super::*;

#[tokio::test]
async fn iam_last_admin_guard_roles_and_external_auth_flows() {
    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    // 1. Setup initial Admin
    let (admin, _admin_token) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    // Last-admin lockout protection
    assert!(
        runtime
            .iam
            .delete_user(
                admin.user_id,
                Some(admin.user_id),
                marquee_core::AuditContext::default(),
            )
            .await
            .is_err()
    );
    assert!(
        runtime
            .iam
            .update_user(
                admin.user_id,
                UpdateUserInput {
                    username: None,
                    email: None,
                    password: None,
                    role_ids: None,
                    disabled: Some(true),
                },
                Some(admin.user_id),
                marquee_core::AuditContext::default(),
            )
            .await
            .is_err()
    );

    // 2. Built-in role protection (cannot delete or rename Viewer/User/Moderator, but can edit permissions)
    let roles = runtime.iam.list_roles().await.expect("list roles");
    let viewer = roles
        .iter()
        .find(|r| r.name == "Viewer")
        .expect("Viewer built-in role");
    assert!(
        runtime
            .iam
            .delete_role(
                viewer.id,
                Some(admin.user_id),
                marquee_core::AuditContext::default(),
            )
            .await
            .is_err(),
        "built-in Viewer role must not be deletable"
    );
    assert!(
        runtime
            .iam
            .update_role(
                viewer.id,
                SaveRoleInput {
                    name: "RenamedViewer".to_string(),
                    description: viewer.description.clone(),
                    permissions: viewer.permissions.clone(),
                },
                Some(admin.user_id),
                marquee_core::AuditContext::default(),
            )
            .await
            .is_err(),
        "built-in Viewer role must not be renameable"
    );
    let viewer_updated = runtime
        .iam
        .update_role(
            viewer.id,
            SaveRoleInput {
                name: "Viewer".to_string(),
                description: Some("Customized read-only access".to_string()),
                permissions: vec!["library.view".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::new(
                Some("10.0.0.5".to_string()),
                Some("MarqueeTest/1.0".to_string()),
            ),
        )
        .await
        .expect("updating permissions on built-in non-system role must succeed");
    assert_eq!(viewer_updated.permissions, vec!["library.view".to_string()]);

    // 2b. Custom role + second user + permission overrides
    let custom_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "Curator".to_string(),
                description: Some("Can view and manage library".to_string()),
                permissions: vec!["library.view".to_string(), "library.manage".to_string()],
            },
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create role");

    let curator = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "curator".to_string(),
                email: Some("curator@example.com".to_string()),
                password: Some(secrecy::SecretString::from("CuratorPass123!".to_string())),
                role_ids: vec![custom_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::new(
                Some("10.0.0.5".to_string()),
                Some("MarqueeTest/1.0".to_string()),
            ),
        )
        .await
        .expect("create user");
    assert!(curator.permissions.contains("library.manage"));

    let updated_curator = runtime
        .iam
        .set_user_permission_overrides(
            curator.id,
            vec![PermissionOverrideInput {
                permission: "library.manage".to_string(),
                effect: PermissionEffect::Deny,
            }],
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set overrides");
    assert!(!updated_curator.permissions.contains("library.manage"));

    // 3. Configure external auth providers (Forward-Auth, Jellyfin, OIDC)
    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.forward_auth.enabled = true;
    auth_cfg.forward_auth.auto_provision = true;
    auth_cfg.jellyfin.enabled = true;
    auth_cfg.jellyfin.server_url = mock.uri();
    auth_cfg.jellyfin.auto_provision = true;
    auth_cfg.oidc.enabled = true;
    auth_cfg.oidc.issuer_url = mock.uri();
    auth_cfg.oidc.client_id = "marquee-client".to_string();
    auth_cfg.oidc.auto_provision = true;

    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: Some(secrecy::SecretString::from("oidc-secret".to_string())),
        })
        .await
        .expect("update auth settings");

    // 3a. Forward-Auth auto-provision + session validation
    let (fa_principal, fa_token) = runtime
        .external_auth
        .authenticate_forward_auth(
            "alice",
            Some("alice@example.com"),
            &[],
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("forward auth login");
    assert_eq!(fa_principal.username, "alice");
    let verified = runtime
        .auth
        .authenticate_session(&fa_token)
        .await
        .expect("verify forward auth session");
    assert_eq!(verified.user_id, fa_principal.user_id);

    // 3b. Jellyfin login against wiremock
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "User": { "Id": "jf-user-99", "Name": "bob_jf" },
            "AccessToken": "jf-tok"
        })))
        .mount(&mock)
        .await;

    let (jf_principal, _jf_token) = runtime
        .external_auth
        .jellyfin_login(
            "bob_jf",
            &secrecy::SecretString::from("pass".to_string()),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("jellyfin login");
    assert_eq!(jf_principal.username, "bob_jf");

    // 3c. OIDC PKCE flow against wiremock (AUD-B1-006: requires verified id_token)
    const TEST_ED25519_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIH0KFRVI1322hGatXszw4hURkZEdAax1owkoRdKr5f0C\n-----END PRIVATE KEY-----\n";
    const TEST_ED25519_X: &str = "_CaMrINlCa2FlXb3g7oek3YmLnIiNYH1aDogF6Oakck";

    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": mock.uri(),
            "authorization_endpoint": format!("{}/authorize", mock.uri()),
            "token_endpoint": format!("{}/token", mock.uri()),
            "userinfo_endpoint": format!("{}/userinfo", mock.uri()),
            "jwks_uri": format!("{}/jwks", mock.uri())
        })))
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/jwks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "keys": [{
                "kty": "OKP",
                "crv": "Ed25519",
                "kid": "test-ed-1",
                "alg": "EdDSA",
                "use": "sig",
                "x": TEST_ED25519_X
            }]
        })))
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/userinfo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sub": "sub-carol-42",
            "preferred_username": "carol",
            "email": "carol@example.com"
        })))
        .mount(&mock)
        .await;

    // First verify that an OIDC token response without `id_token` is rejected.
    let no_id_token_guard = Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "oidc-access-123"
        })))
        .mount_as_scoped(&mock)
        .await;

    let oidc_start_reject = runtime
        .external_auth
        .oidc_start("https://marquee.example.com/api/v1/auth/oidc/callback")
        .await
        .expect("oidc start (reject)");
    let missing_id_tok_err = runtime
        .external_auth
        .oidc_callback(
            &oidc_start_reject.state,
            "auth-code-xyz",
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("userinfo-only OIDC login without id_token must be rejected");
    assert!(matches!(
        missing_id_tok_err,
        marquee_core::CoreError::Unauthorized(_)
    ));
    drop(no_id_token_guard);

    // Now return a properly signed EdDSA id_token matching the flow's nonce, iss, and aud.
    let oidc_start = runtime
        .external_auth
        .oidc_start("https://marquee.example.com/api/v1/auth/oidc/callback")
        .await
        .expect("oidc start");
    assert!(oidc_start.authorize_url.contains("code_challenge_method=S256"));
    let parsed_auth_url = url::Url::parse(&oidc_start.authorize_url).expect("parse authorize_url");
    let nonce = parsed_auth_url
        .query_pairs()
        .find(|(k, _)| k == "nonce")
        .map(|(_, v)| v.to_string())
        .expect("nonce in authorize_url");
    let mut jwt_header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::EdDSA);
    jwt_header.kid = Some("test-ed-1".to_string());
    let id_token = jsonwebtoken::encode(
        &jwt_header,
        &json!({
            "iss": mock.uri(),
            "aud": "marquee-client",
            "sub": "sub-carol-42",
            "nonce": nonce,
            "iat": Utc::now().timestamp(),
            "exp": (Utc::now().timestamp() + 300),
            "preferred_username": "carol",
            "email": "carol@example.com"
        }),
        &jsonwebtoken::EncodingKey::from_ed_pem(TEST_ED25519_PEM.as_bytes()).expect("ed pem"),
    )
    .expect("sign id_token");

    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "oidc-access-123",
            "id_token": id_token
        })))
        .mount(&mock)
        .await;

    let (oidc_principal, _oidc_token) = runtime
        .external_auth
        .oidc_callback(
            &oidc_start.state,
            "auth-code-xyz",
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("oidc callback");
    assert_eq!(oidc_principal.username, "carol");

    // 3d. AUD-B1-002, AUD-B1-003, AUD-B1-004, AUD-B1-007, AUD-B1-008 regressions:
    // list_users matches get_user effective permissions for system Admin.
    let admin_detail = runtime.iam.get_user(admin.user_id).await.expect("get admin");
    let listed_admin = runtime
        .iam
        .list_users()
        .await
        .expect("list users")
        .into_iter()
        .find(|u| u.id == admin.user_id)
        .expect("admin in list_users");
    assert_eq!(listed_admin.permissions, admin_detail.permissions);

    // Grant external Plex access (create mode), issue session, then revoke -> session invalidated & audit log well-formed.
    let granted = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-77".to_string(),
                external_username: "plex_friend".to_string(),
                external_email: Some("friend@example.com".to_string()),
                mode: "create".to_string(),
                marquee_user_id: None,
                role: Some("Viewer".to_string()),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::new(
                Some("10.0.0.5".to_string()),
                Some("TestUA/1.0".to_string()),
            ),
        )
        .await
        .expect("grant plex access");
    let granted_uid: marquee_domain::UserId = granted.user_id.parse().expect("valid v7 uid");
    let (_p, friend_tok) = runtime
        .auth
        .issue_session_for_user(granted_uid, "plex", None, None, Some(7))
        .await
        .expect("issue session");
    assert!(runtime.auth.authenticate_session(&friend_tok).await.is_ok());

    // Duplicate email on external create maps to Conflict (not 500).
    let dup_err = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-78".to_string(),
                external_username: "plex_friend_dup".to_string(),
                external_email: Some("friend@example.com".to_string()),
                mode: "create".to_string(),
                marquee_user_id: None,
                role: Some("Viewer".to_string()),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("duplicate email must fail with Conflict");
    assert!(matches!(dup_err, marquee_core::CoreError::Conflict(_)));

    // Revoke external access -> active session must be invalidated immediately.
    runtime
        .external_auth
        .revoke_external_user_access(
            "plex",
            "plex-sub-77",
            Some(admin.user_id),
            marquee_core::AuditContext::new(
                Some("10.0.0.5".to_string()),
                Some("TestUA/1.0".to_string()),
            ),
        )
        .await
        .expect("revoke plex access");
    assert!(
        runtime.auth.authenticate_session(&friend_tok).await.is_err(),
        "Revoking external access must invalidate active sessions"
    );

    // Verify audit log for external revoke has actor user_id, provider="plex", real IP, and target_user_id in details.
    let revoke_audits = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("auth.plex_access_revoked".to_string()),
            ..Default::default()
        })
        .await
        .expect("revoke audit logs");
    assert_eq!(revoke_audits.items.len(), 1);
    let rev_entry = &revoke_audits.items[0];
    assert_eq!(rev_entry.user_id.as_deref(), Some(admin.user_id.to_string().as_str()));
    assert_eq!(rev_entry.provider.as_deref(), Some("plex"));
    assert_eq!(rev_entry.ip_address.as_deref(), Some("10.0.0.5"));
    assert_eq!(
        rev_entry.details.as_ref().and_then(|d| d.get("target_user_id")).and_then(|v| v.as_str()),
        Some(granted.user_id.as_str())
    );

    // Email > 254 chars rejected in IAM create_user.
    let long_email_err = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "long_email_user".to_string(),
                email: Some(format!("{}@example.com", "a".repeat(250))),
                password: None,
                role_ids: vec![],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("email > 254 chars must fail validation");
    assert!(matches!(
        long_email_err,
        marquee_core::CoreError::Validation { .. }
    ));

    // Role CRUD audit log recorded (AUD-B1-008).
    let role_audits = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("iam.role_created".to_string()),
            ..Default::default()
        })
        .await
        .expect("role_created audit logs");
    assert!(!role_audits.items.is_empty());

    // 4. Audit logs recorded & admin recovery works
    let audit = runtime
        .iam
        .list_audit_logs(AuditLogFilter::default())
        .await
        .expect("audit logs");
    assert!(audit.total >= 4);

    runtime
        .auth
        .recover_admin_password("admin", "RecoveredPass999!")
        .await
        .expect("recover admin");
    let (recovered_admin, _) = runtime
        .auth
        .login_local("admin", "RecoveredPass999!", None, None)
        .await
        .expect("login with recovered password");
    assert_eq!(recovered_admin.user_id, admin.user_id);
}
#[tokio::test]
async fn batch6_metadata_origin_guard_and_jellyfin_row_aad_decryption() {
    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    // AUD-B6-001: Storing TMDB/TVDB keys and testing against a different override_base_url
    // without providing an explicit override_api_key must be rejected.
    runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: marquee_core::MetadataSettings {
                tmdb_base_url: mock.uri(),
                tvdb_base_url: mock.uri(),
                ..Default::default()
            },
            tmdb_api_key: Some(secrecy::SecretString::from("stored-tmdb-secret".to_string())),
            tvdb_api_key: Some(secrecy::SecretString::from("stored-tvdb-secret".to_string())),
            tvdb_pin: Some(secrecy::SecretString::from("1234-pin".to_string())),
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .expect("save metadata settings");

    let tmdb_exfil = runtime
        .settings
        .test_tmdb_with_url(None, Some("https://evil.example/3"))
        .await
        .expect_err("must refuse sending stored TMDB key to a different origin");
    assert!(matches!(
        tmdb_exfil,
        marquee_core::CoreError::Validation { .. }
    ));

    let tvdb_exfil = runtime
        .settings
        .test_tvdb_with_url(None, None, Some("https://evil.example/v4"))
        .await
        .expect_err("must refuse sending stored TVDB credentials to a different origin");
    assert!(matches!(
        tvdb_exfil,
        marquee_core::CoreError::Validation { .. }
    ));

    // AUD-B6-002: Jellyfin media server created with per-row AAD decrypts cleanly in list_jellyfin_auth_users
    // using the modern Jellyfin 10.11/12+ Authorization: MediaBrowser header.
    Mock::given(method("GET"))
        .and(path("/Users"))
        .and(wiremock::matchers::header_regex(
            "Authorization",
            r#"^MediaBrowser .*Token="jf-row-aad-secret""#,
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "Id": "jf-user-1",
                "Name": "Alice",
                "Policy": { "IsAdministrator": true, "IsDisabled": false }
            }
        ])))
        .mount(&mock)
        .await;

    let jf_server = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Living Room Jellyfin".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: mock.uri(),
                api_token: Some(secrecy::SecretString::from("jf-row-aad-secret".to_string())),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: false,
                notify_on_delete: false,
                tag_ids: vec![],
                path_mappings: vec![],
            },
            None,
        )
        .await
        .expect("create jellyfin media server");

    // Configure auth jellyfin.server_url to match the media server origin (M-13).
    let mut jf_auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    jf_auth_cfg.jellyfin.server_url = mock.uri();
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: jf_auth_cfg.clone(),
            oidc_client_secret: None,
        })
        .await
        .expect("set jellyfin auth server_url");

    let jf_users = runtime
        .external_auth
        .list_jellyfin_auth_users(Some(jf_server.id))
        .await
        .expect("list_jellyfin_auth_users must decrypt per-row AAD token");
    assert_eq!(jf_users.server_users.len(), 1);
    assert_eq!(jf_users.server_users[0].username, "Alice");

    // Mismatched auth jellyfin.server_url must be rejected (M-13).
    jf_auth_cfg.jellyfin.server_url = "http://127.0.0.1:1".to_string();
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: jf_auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .expect("change jellyfin auth server_url");
    let mismatch_err = runtime
        .external_auth
        .list_jellyfin_auth_users(Some(jf_server.id))
        .await
        .expect_err("mismatched jellyfin server URL must fail");
    assert!(matches!(
        mismatch_err,
        marquee_core::CoreError::Validation { .. }
    ));
}
#[tokio::test]
async fn external_auth_audit_hardening_and_role_sync() {
    use sea_orm::{ActiveModelTrait, Set};

    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    // Seed an initial Admin so we can test last-admin protection, grants, and recovery guard.
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    // 1. OIDC discovery test parity: rejects missing jwks_uri and issuer mismatch, accepts blank issuer.
    {
        let _no_jwks = Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": mock.uri(),
                "authorization_endpoint": format!("{}/authorize", mock.uri()),
                "token_endpoint": format!("{}/token", mock.uri())
            })))
            .mount_as_scoped(&mock)
            .await;
        let err = runtime
            .external_auth
            .test_oidc_discovery(&mock.uri(), false)
            .await
            .expect_err("discovery without jwks_uri must fail test");
        assert!(matches!(err, marquee_core::CoreError::External(_)));
    }
    {
        let _mismatch = Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": "https://wrong-issuer.example.com",
                "authorization_endpoint": format!("{}/authorize", mock.uri()),
                "token_endpoint": format!("{}/token", mock.uri()),
                "jwks_uri": format!("{}/jwks", mock.uri())
            })))
            .mount_as_scoped(&mock)
            .await;
        let err = runtime
            .external_auth
            .test_oidc_discovery(&mock.uri(), false)
            .await
            .expect_err("discovery with mismatched issuer must fail test");
        assert!(matches!(err, marquee_core::CoreError::External(_)));
    }
    {
        let _blank_issuer = Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": "   ",
                "authorization_endpoint": format!("{}/authorize", mock.uri()),
                "token_endpoint": format!("{}/token", mock.uri()),
                "jwks_uri": format!("{}/jwks", mock.uri())
            })))
            .mount_as_scoped(&mock)
            .await;
        let err = runtime
            .external_auth
            .test_oidc_discovery(&mock.uri(), false)
            .await
            .expect_err("blank doc.issuer must be rejected per OIDC Discovery 4.3");
        assert!(matches!(err, marquee_core::CoreError::External(_)));
    }

    // 2. Forward-Auth multi-group role mapping (order-independent) + role sync on subsequent login +
    //    empty-email normalization so two users with "" email both provision cleanly.
    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.forward_auth.enabled = true;
    auth_cfg.forward_auth.auto_provision = true;
    auth_cfg.forward_auth.default_role = "User".to_string();
    auth_cfg.forward_auth.group_role_map = BTreeMap::from([
        ("everyone".to_string(), "Viewer".to_string()),
        ("admins".to_string(), "Admin".to_string()),
    ]);
    auth_cfg.plex.enabled = true;
    auth_cfg.plex.auto_provision = true;
    auth_cfg.plex.require_server_access = false;
    auth_cfg.plex.allowed_machine_ids = vec!["   ".to_string()];
    auth_cfg.jellyfin.enabled = true;
    auth_cfg.jellyfin.server_url = mock.uri();
    auth_cfg.jellyfin.auto_provision = false;
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg.clone(),
            oidc_client_secret: None,
        })
        .await
        .expect("save auth settings");

    // Two users with blank emails must both provision without hitting UNIQUE(email) conflict.
    let (p1, _) = runtime
        .external_auth
        .authenticate_forward_auth(
            "multi_role_user",
            Some("   "),
            &["everyone".to_string(), "admins".to_string()],
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("provision multi-role user");
    assert!(p1.roles.contains(&"Admin".to_string()));
    assert!(p1.roles.contains(&"Viewer".to_string()));

    let (p2, _) = runtime
        .external_auth
        .authenticate_forward_auth(
            "second_blank_email_user",
            Some(""),
            &["everyone".to_string()],
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("second blank email user must not conflict");
    assert_eq!(p2.roles, vec!["Viewer".to_string()]);

    // Subsequent login with updated groups removes `Admin` from provider-sourced roles and keeps `Viewer`.
    let (p1_synced, _) = runtime
        .external_auth
        .authenticate_forward_auth(
            "multi_role_user",
            Some(""),
            &["everyone".to_string()],
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("re-login syncs provider roles");
    assert_eq!(p1_synced.user_id, p1.user_id);
    assert_eq!(p1_synced.roles, vec!["Viewer".to_string()]);

    // 3. `AuthService::recover_admin_password` rejects non-Admin users.
    let non_admin_err = runtime
        .auth
        .recover_admin_password("second_blank_email_user", "NewValidPass123!")
        .await
        .expect_err("recover_admin_password must reject non-Admin users");
    assert!(matches!(non_admin_err, marquee_core::CoreError::Forbidden(_)));

    // 4. Pre-seeded empty `auth.plex_client_id` row updates cleanly (no PK violation) +
    //    concurrent `plex_poll` consumes the PIN atomically (only 1 succeeds) +
    //    whitespace-only `allowed_machine_ids` does not lock out users + empty username falls back to title.
    let now = Utc::now().fixed_offset();
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                use sea_orm::EntityTrait;
                marquee_db::entities::settings::Entity::delete_by_id("auth.plex_client_id")
                    .exec(tx)
                    .await?;
                marquee_db::entities::settings::ActiveModel {
                    key: Set("auth.plex_client_id".to_string()),
                    schema_version: Set(1),
                    value_text: Set("   ".to_string()),
                    encrypted: Set(false),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .expect("seed blank plex_client_id");

    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 4242,
            "code": "ZXCV"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/4242"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "authToken": "plex-tok-ok"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 77701,
            "username": "",
            "title": "HomeKid",
            "email": ""
        })))
        .mount(&mock)
        .await;

    let ext_auth = marquee_core::ExternalAuthService::new(
        runtime.db.clone(),
        runtime.secret_key.clone(),
        runtime.auth.clone(),
        runtime.settings.clone(),
        runtime.http_factory.clone(),
    )
    .with_plex_api_base(mock.uri());

    let pin = ext_auth.plex_start().await.expect("plex_start heals empty client_id row");
    let pin_nonce = pin.poll_nonce.as_deref().unwrap();
    let (r_a, r_b) = tokio::join!(
        ext_auth.plex_poll(pin.pin_id, pin_nonce, marquee_core::AuditContext::default()),
        ext_auth.plex_poll(pin.pin_id, pin_nonce, marquee_core::AuditContext::default()),
    );
    let successes: Vec<_> = [r_a, r_b].into_iter().filter_map(Result::ok).collect();
    assert_eq!(
        successes.len(),
        1,
        "concurrent plex_poll on the same authorized PIN must succeed exactly once"
    );
    assert_eq!(
        successes[0].0.principal.as_ref().unwrap().username,
        "HomeKid"
    );

    // 5. Explicit grants hardening: create rejects already-linked identity, link rejects disabled user,
    //    link update preserves original created_at, and >254 char email fails validation.
    let created_grant = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-guard-1".to_string(),
                external_username: "guard_user".to_string(),
                external_email: Some("guard@example.com".to_string()),
                mode: "create".to_string(),
                marquee_user_id: None,
                role: Some("Viewer".to_string()),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("initial create grant");

    let dup_create_err = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-guard-1".to_string(),
                external_username: "guard_user_2".to_string(),
                external_email: None,
                mode: "create".to_string(),
                marquee_user_id: None,
                role: Some("Viewer".to_string()),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("create mode must reject already-linked identity");
    assert!(matches!(dup_create_err, marquee_core::CoreError::Conflict(_)));

    let updated_grant = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-guard-1".to_string(),
                external_username: "guard_user_renamed".to_string(),
                external_email: Some("guard@example.com".to_string()),
                mode: "link".to_string(),
                marquee_user_id: Some(created_grant.user_id.clone()),
                role: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("re-link grant preserves created_at");
    assert_eq!(updated_grant.created_at, created_grant.created_at);

    let disabled_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "disabled_target".to_string(),
                email: None,
                password: None,
                role_ids: vec![],
                disabled: true,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create disabled user");
    let disabled_link_err = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-sub-disabled".to_string(),
                external_username: "disabled_ext".to_string(),
                external_email: None,
                mode: "link".to_string(),
                marquee_user_id: Some(disabled_user.id.to_string()),
                role: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("linking external identity to disabled user must fail validation");
    assert!(matches!(
        disabled_link_err,
        marquee_core::CoreError::Validation { .. }
    ));

    // 6. Failed Jellyfin login writes `auth.login_failed` audit entry.
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&mock)
        .await;
    let jf_err = runtime
        .external_auth
        .jellyfin_login(
            "baduser",
            &secrecy::SecretString::from("badpass".to_string()),
            marquee_core::AuditContext::new(Some("203.0.113.9".to_string()), None),
        )
        .await
        .expect_err("401 from jellyfin must fail");
    assert!(matches!(jf_err, marquee_core::CoreError::Unauthorized(_)));
    let failed_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("auth.login_failed".to_string()),
            ..Default::default()
        })
        .await
        .expect("list login_failed audits");
    assert!(
        failed_logs
            .items
            .iter()
            .any(|l| l.provider.as_deref() == Some("jellyfin")
                && l.ip_address.as_deref() == Some("203.0.113.9")),
        "failed Jellyfin login must record auth.login_failed audit event"
    );
}
#[tokio::test]
async fn auth_and_iam_stage1a_hardening() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. Setup admin & verify fast-fail on empty tokens/keys and prune_audit_logs bounds.
    let (admin, admin_token) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            Some("127.0.0.1".to_string()),
            Some("TestAgent/1.0".to_string()),
        )
        .await
        .expect("initial setup");

    assert!(runtime.auth.authenticate_session("   ").await.is_err());
    assert!(runtime.auth.authenticate_api_key("   ").await.is_err());
    assert!(matches!(
        runtime.auth.prune_audit_logs(0).await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    // 2. Wrong current password logs `auth.password_change_failed`.
    let bad_pw_err = runtime
        .auth
        .change_password(
            admin.user_id,
            Some("WrongPassword!"),
            "BrandNewPassword123!",
            Some(&admin_token),
            marquee_core::AuditContext::new(Some("10.1.2.3".to_string()), None),
        )
        .await
        .expect_err("wrong current password must fail");
    assert!(matches!(bad_pw_err, marquee_core::CoreError::Unauthorized(_)));
    let pw_fail_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("auth.password_change_failed".to_string()),
            ..Default::default()
        })
        .await
        .expect("list password_change_failed logs");
    assert_eq!(pw_fail_logs.items.len(), 1);
    assert_eq!(pw_fail_logs.items[0].ip_address.as_deref(), Some("10.1.2.3"));

    // 3. Logout records `auth.logout` audit event and revokes session.
    runtime
        .auth
        .logout_with_audit(
            &admin_token,
            marquee_core::AuditContext::new(Some("10.1.2.4".to_string()), None),
        )
        .await
        .expect("logout_with_audit");
    assert!(runtime.auth.authenticate_session(&admin_token).await.is_err());
    let logout_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("auth.logout".to_string()),
            ..Default::default()
        })
        .await
        .expect("list logout logs");
    assert_eq!(logout_logs.items.len(), 1);
    assert_eq!(logout_logs.items[0].ip_address.as_deref(), Some("10.1.2.4"));

    // 4. Disabled user cannot create API keys or change password; API key name rejects control chars.
    let disabled_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "disabled_acct".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ValidPass123!".to_string())),
                role_ids: vec![],
                disabled: true,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create disabled user");
    assert!(matches!(
        runtime
            .auth
            .create_api_key(disabled_user.id, "key1", None)
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));
    assert!(matches!(
        runtime
            .auth
            .create_api_key(admin.user_id, "bad\nkey", None)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
    assert!(matches!(
        runtime
            .auth
            .change_password(
                disabled_user.id,
                Some("ValidPass123!"),
                "NewValidPass456!",
                None,
                marquee_core::AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // 5. Prefix filter escaping: create an API key (event_type = "api_key.created") and verify
    //    `api_key.` matches it while `api%key.` / `api_X.` do not match via unescaped wildcards.
    let (_k, _) = runtime
        .auth
        .create_api_key(admin.user_id, "Ops Key", None)
        .await
        .expect("create api key");
    let api_key_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("api_key.".to_string()),
            ..Default::default()
        })
        .await
        .expect("filter api_key. prefix");
    assert_eq!(api_key_logs.items.len(), 1);
    assert_eq!(api_key_logs.items[0].event_type, "api_key.created");

    let wildcard_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("%.".to_string()),
            ..Default::default()
        })
        .await
        .expect("wildcard prefix must be escaped");
    assert_eq!(wildcard_logs.items.len(), 0);

    // 6. Case-insensitive built-in role collision rejected in IAM roles CRUD.
    let builtin_collide = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "admin".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("lowercase 'admin' must conflict with built-in Admin");
    assert!(matches!(builtin_collide, marquee_core::CoreError::Conflict(_)));

    // 7. Oversized preferences JSON rejected at core IamService boundary.
    let huge_prefs = json!({ "blob": "x".repeat(marquee_core::MAX_PREFERENCES_JSON_BYTES + 64) });
    let pref_err = runtime
        .iam
        .update_user_preferences(admin.user_id, huge_prefs)
        .await
        .expect_err("oversized preferences must fail validation");
    assert!(matches!(pref_err, marquee_core::CoreError::Validation { .. }));

    // 7b. Partial preferences update shallow-merges cleanly (and null removes keys).
    let merged_1 = runtime
        .iam
        .update_user_preferences(admin.user_id, json!({ "email_notifications_enabled": false }))
        .await
        .expect("set email preference");
    assert_eq!(merged_1.get("email_notifications_enabled"), Some(&json!(false)));
    let merged_2 = runtime
        .iam
        .update_user_preferences(
            admin.user_id,
            json!({ "share_watch_profile_in_household": false }),
        )
        .await
        .expect("partial update must preserve existing keys");
    assert_eq!(merged_2.get("email_notifications_enabled"), Some(&json!(false)));
    assert_eq!(
        merged_2.get("share_watch_profile_in_household"),
        Some(&json!(false))
    );
    let merged_3 = runtime
        .iam
        .update_user_preferences(admin.user_id, json!({ "share_watch_profile_in_household": null }))
        .await
        .expect("null removes preference key");
    assert_eq!(merged_3.get("email_notifications_enabled"), Some(&json!(false)));
    assert!(merged_3.get("share_watch_profile_in_household").is_none());

    // 8. Control chars in username rejected & `iam.user_updated` records forensic change flags.
    let ctrl_err = runtime
        .iam
        .update_user(
            disabled_user.id,
            UpdateUserInput {
                username: Some("bad\nuser".to_string()),
                email: None,
                password: None,
                role_ids: None,
                disabled: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("control chars in username must fail");
    assert!(matches!(ctrl_err, marquee_core::CoreError::Validation { .. }));

    runtime
        .iam
        .update_user(
            disabled_user.id,
            UpdateUserInput {
                username: None,
                email: None,
                password: Some(secrecy::SecretString::from("RotatedPass789!".to_string())),
                role_ids: None,
                disabled: Some(false),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("re-enable and rotate password");
    let update_logs = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("iam.user_updated".to_string()),
            ..Default::default()
        })
        .await
        .expect("list user_updated logs");
    let details = update_logs.items[0].details.as_ref().expect("details");
    assert_eq!(details.get("password_changed"), Some(&json!(true)));
    assert_eq!(details.get("disabled"), Some(&json!(false)));
    assert!(!details.to_string().contains("RotatedPass789!"));
}
#[tokio::test]
async fn wave_1b_security_secrets_encryption_data_dir_and_iam_anti_escalation() {
    use marquee_core::{
        AuditContext, AutomationSettings, CreateUserInput, PermissionOverrideInput,
        SaveDownloadClientInput, SaveIndexerInput, SaveMediaServerInput,
        SaveNotificationChannelInput, SaveRemotePathMappingInput, SaveRoleInput, SetupRequest,
        UpdateAuthSettingsInput, UpdateAutomationSettingsInput, UpdateUserInput,
    };
    use marquee_db::entities::{indexers, notification_channels};
    use marquee_domain::{
        DownloadClientType, FreeleechMode, IndexerProtocol, MediaServerType,
        NotificationChannelType, PermissionEffect,
    };
    use sea_orm::EntityTrait;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (runtime, data_dir) = boot_runtime().await;
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .unwrap();

    // 1. Audit 01 #3: AcquisitionService::with_data_dir rejects root, system dirs, symlinks, and data_dir overlaps.
    let acq = runtime
        .acquisition
        .clone()
        .with_data_dir(data_dir.path().to_path_buf());
    let outside_tmp = tempfile::tempdir().unwrap();
    let ok_watch = outside_tmp.path().join("watch");
    std::fs::create_dir_all(&ok_watch).unwrap();

    for bad_path in [
        "/".to_string(),
        "C:\\".to_string(),
        "/etc".to_string(),
        "/proc/self".to_string(),
        data_dir.path().to_string_lossy().to_string(),
        data_dir.path().join("sub").to_string_lossy().to_string(),
        data_dir
            .path()
            .parent()
            .unwrap()
            .to_string_lossy()
            .to_string(),
    ] {
        assert!(
            matches!(
                acq.create_download_client(SaveDownloadClientInput {
                    options: Default::default(),
                    name: "Bad BH".to_string(),
                    client_type: DownloadClientType::TorrentBlackhole,
                    base_url: bad_path.clone(),
                    username: None,
                    secret: None,
                    category_movies: None,
                    category_tv: None,
                    category_anime: None,
                    priority: 1,
                    enabled: true,
                    remove_completed: false,
                    remove_failed: false,
                    add_paused: false,
                    ignore_tls_errors: false,
                    seed_relocate_path: None,
                    tag_ids: vec![],
                })
                .await,
                Err(marquee_core::CoreError::Validation { .. })
            ),
            "blackhole must reject {bad_path}"
        );
        assert!(
            matches!(
                acq.create_remote_path_mapping(SaveRemotePathMappingInput {
                    host: "seedbox".to_string(),
                    remote_path: "/downloads".to_string(),
                    local_path: bad_path.clone(),
                })
                .await,
                Err(marquee_core::CoreError::Validation { .. })
            ),
            "RPM local_path must reject {bad_path}"
        );
    }

    // 2. Audit 04 #1: Two-step same_url_origin secret exfiltration blocked in auth & automation settings.
    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.oidc.issuer_url = "https://idp.trusted.example".to_string();
    auth_cfg.oidc.client_id = "marquee-client".to_string();
    let saved_auth = runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg.clone(),
            oidc_client_secret: Some(secrecy::SecretString::from("oidc-super-secret".to_string())),
        })
        .await
        .unwrap();
    assert!(saved_auth.has_oidc_client_secret);

    // Step 1: clearing issuer_url while omitting secret MUST clear the stored secret automatically.
    let mut cleared_issuer_cfg = auth_cfg.clone();
    cleared_issuer_cfg.oidc.issuer_url = String::new();
    let after_clear = runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: cleared_issuer_cfg,
            oidc_client_secret: None,
        })
        .await
        .unwrap();
    assert!(!after_clear.has_oidc_client_secret);
    assert!(
        runtime
            .settings
            .get_auth_secrets()
            .await
            .unwrap()
            .oidc_client_secret
            .is_none()
    );

    // Also setting a secret with empty issuer_url then setting issuer_url without secret MUST fail.
    let mut no_issuer = auth_cfg.clone();
    no_issuer.oidc.issuer_url = String::new();
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: no_issuer,
            oidc_client_secret: Some(secrecy::SecretString::from("orphan-secret".to_string())),
        })
        .await
        .unwrap();
    let mut evil_issuer = auth_cfg.clone();
    evil_issuer.oidc.issuer_url = "https://attacker.example".to_string();
    assert!(matches!(
        runtime
            .settings
            .update_auth(UpdateAuthSettingsInput {
                settings: evil_issuer,
                oidc_client_secret: None,
            })
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "oidc_client_secret"
    ));

    // Automation cross_seed_webhook_url two-step check.
    let auto = AutomationSettings {
        cross_seed_webhook_url: Some("http://127.0.0.1:2468/api/webhook".to_string()),
        ..Default::default()
    };
    let saved_auto = runtime
        .settings
        .update_automation_with_secrets(UpdateAutomationSettingsInput {
            settings: auto.clone(),
            cross_seed_api_key: Some(secrecy::SecretString::from("cs-secret-1".to_string())),
        })
        .await
        .unwrap();
    assert!(saved_auto.has_cross_seed_api_key);

    let mut cleared_auto = auto.clone();
    cleared_auto.cross_seed_webhook_url = None;
    let after_clear_auto = runtime
        .settings
        .update_automation_with_secrets(UpdateAutomationSettingsInput {
            settings: cleared_auto,
            cross_seed_api_key: None,
        })
        .await
        .unwrap();
    assert!(!after_clear_auto.has_cross_seed_api_key);

    // 3. DELTA-2: Cross-type and TLS downgrade guards on MediaServerService & NotificationService.
    let ms = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Plex Guard".to_string(),
                server_type: MediaServerType::Plex,
                base_url: "https://plex.local:32400".to_string(),
                api_token: Some(secrecy::SecretString::from("plex-tok-secret".to_string())),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: false,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                tag_ids: vec![],
                path_mappings: vec![],
            },
            None,
        )
        .await
        .unwrap();

    // Cross-type update without re-entering token must fail.
    assert!(matches!(
        runtime
            .media_servers
            .update(
                ms.id,
                SaveMediaServerInput {
                    name: "Plex Guard".to_string(),
                    server_type: MediaServerType::Jellyfin,
                    base_url: "https://plex.local:32400".to_string(),
                    api_token: None,
                    plex_discovery_token: None,
                    plex_machine_id: None,
                    allow_insecure_tls: false,
                    enabled: false,
                    notify_on_import: true,
                    notify_on_upgrade: true,
                    notify_on_rename: true,
                    notify_on_delete: true,
                    tag_ids: vec![],
                    path_mappings: vec![],
                },
                None,
            )
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "api_token"
    ));

    // TLS downgrade in test_unsaved without re-entering token must fail.
    assert!(matches!(
        runtime
            .media_servers
            .test_unsaved(
                SaveMediaServerInput {
                    name: "Plex Guard".to_string(),
                    server_type: MediaServerType::Plex,
                    base_url: "https://plex.local:32400".to_string(),
                    api_token: None,
                    plex_discovery_token: None,
                    plex_machine_id: None,
                    allow_insecure_tls: true,
                    enabled: false,
                    notify_on_import: true,
                    notify_on_upgrade: true,
                    notify_on_rename: true,
                    notify_on_delete: true,
                    tag_ids: vec![],
                    path_mappings: vec![],
                },
                Some(ms.id),
                None,
            )
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "api_token"
    ));

    // 4. Audit 04 #2: Encrypt & redact TorrentRss base_url, additional_params, and Slack webhook config.url.
    let rss_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rss"))
        .and(query_param("passkey", "tracker-secret-999"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item><title>Movie.2025.1080p</title><link>https://ex/1.torrent</link></item></channel></rss>"#,
        ))
        .expect(2)
        .mount(&rss_srv)
        .await;

    let rss_url_raw = format!("{}/rss?passkey=tracker-secret-999&freeleech=1", rss_srv.uri());
    let created_rss = acq
        .create_indexer(SaveIndexerInput {
            name: "Private RSS".to_string(),
            protocol: IndexerProtocol::TorrentRss,
            base_url: rss_url_raw.clone(),
            api_key: None,
            categories: vec![],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: false,
            enable_automatic_search: false,
            priority: 10,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            api_path: None,
            additional_params: Some("passkey=param-secret-777&freeleech=1".to_string()),
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // View redacts both base_url and additional_params.
    assert!(!created_rss.base_url.contains("tracker-secret-999"));
    assert!(created_rss.base_url.contains("passkey=REDACTED"));
    assert_eq!(
        created_rss.additional_params.as_deref(),
        Some("passkey=REDACTED&freeleech=1")
    );

    // Raw DB row stores both encrypted with `enc:` prefix.
    let raw_idx = indexers::Entity::find_by_id(created_rss.id.as_i64())
        .one(runtime.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(raw_idx.base_url.starts_with("enc:"));
    assert!(!raw_idx.base_url.contains("tracker-secret-999"));
    assert!(
        raw_idx
            .additional_params
            .as_deref()
            .is_some_and(|s| s.starts_with("enc:") && !s.contains("param-secret-777"))
    );

    // Updating with the redacted URL & additional_params on same origin preserves the real secrets!
    let updated_rss = acq
        .update_indexer(
            created_rss.id,
            SaveIndexerInput {
                name: "Private RSS Renamed".to_string(),
                protocol: IndexerProtocol::TorrentRss,
                base_url: created_rss.base_url.clone(),
                api_key: None,
                categories: vec![],
                enabled: true,
                enable_rss: true,
                enable_interactive_search: false,
                enable_automatic_search: false,
                priority: 5,
                rate_limit_per_min: 60,
                minimum_seeders: 0,
                use_proxy: false,
                download_client_id: None,
                api_path: None,
                additional_params: created_rss.additional_params.clone(),
                retention_days: None,
                allow_insecure_tls: false,
                seed_ratio_limit: None,
                seed_time_limit_mins: None,
                season_pack_seed_time_mins: None,
                freeleech_mode: FreeleechMode::None,
                skip_stalled_strikes: false,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();
    assert!(updated_rss.base_url.contains("passkey=REDACTED"));

    // Live test_indexer & test_indexer_config with redacted URL both send the real decrypted passkey.
    acq.test_indexer(created_rss.id).await.unwrap();
    acq.test_indexer_config(
        Some(created_rss.id),
        IndexerProtocol::TorrentRss,
        &updated_rss.base_url,
        None,
        None,
        false,
        updated_rss.additional_params.clone(),
        None,
    )
    .await
    .unwrap();

    // Notification channel with secret webhook URL is encrypted in DB, redacted in view, and guarded on type/TLS change.
    let hook_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/services/T11111/B22222/super-slack-secret"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&hook_srv)
        .await;
    let slack_url = format!("{}/services/T11111/B22222/super-slack-secret", hook_srv.uri());
    let notif = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Slack Secret Hook".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: true,
            on_health_issue: true,
            on_request_pending: false,
            on_request_approved: false,
            on_request_declined: false,
            on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
            tag_ids: vec![],
            config: ChannelPublicConfig {
                url: Some(slack_url),
                ..Default::default()
            },
            secrets: None,
        })
        .await
        .unwrap();
    assert!(
        notif
            .config
            .url
            .as_deref()
            .is_some_and(|u| u.ends_with("/services/T11111/B22222/REDACTED"))
    );
    let raw_notif = notification_channels::Entity::find_by_id(notif.id.as_i64())
        .one(runtime.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(raw_notif.config_json.contains("\"enc:"));
    assert!(!raw_notif.config_json.contains("super-slack-secret"));

    // Cross-type change or TLS downgrade while submitting the redacted secret URL must be rejected.
    assert!(matches!(
        runtime
            .notifications
            .update(
                notif.id,
                SaveNotificationChannelInput {
                    name: "Slack Secret Hook".to_string(),
                    channel_type: NotificationChannelType::Ntfy,
                    enabled: true,
                    allow_insecure_tls: false,
                    on_grab: true,
                    on_import: true,
                    on_upgrade: true,
                    on_rename: false,
                    on_delete: false,
                    on_download_failed: true,
                    on_health_issue: true,
                    on_request_pending: false,
                    on_request_approved: false,
                    on_request_declined: false,
                    on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
                    tag_ids: vec![],
                    config: notif.config.clone(),
                    secrets: None,
                },
            )
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "secrets"
    ));
    assert!(matches!(
        runtime
            .notifications
            .test_unsaved(
                SaveNotificationChannelInput {
                    name: "Slack Secret Hook".to_string(),
                    channel_type: NotificationChannelType::Webhook,
                    enabled: true,
                    allow_insecure_tls: true,
                    on_grab: true,
                    on_import: true,
                    on_upgrade: true,
                    on_rename: false,
                    on_delete: false,
                    on_download_failed: true,
                    on_health_issue: true,
                    on_request_pending: false,
                    on_request_approved: false,
                    on_request_declined: false,
                    on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
                    tag_ids: vec![],
                    config: notif.config.clone(),
                    secrets: None,
                },
                Some(notif.id),
            )
            .await,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "secrets"
    ));

    // Same-origin test_unsaved with the redacted URL preserves and delivers to the real URL.
    runtime
        .notifications
        .test_unsaved(
            SaveNotificationChannelInput {
                name: "Slack Secret Hook".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: false,
                on_delete: false,
                on_download_failed: true,
                on_health_issue: true,
                on_request_pending: false,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
                tag_ids: vec![],
                config: notif.config.clone(),
                secrets: None,
            },
            Some(notif.id),
        )
        .await
        .unwrap();

    // 5. Audit 02 #3: Delegated system.users anti-escalation checks.
    let roles = runtime.iam.list_roles().await.unwrap();
    let admin_role_id = roles.iter().find(|r| r.name == "Admin").unwrap().id;
    let viewer_role_id = roles.iter().find(|r| r.name == "Viewer").unwrap().id;

    let user_mgr_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "UserAdminDelegated".to_string(),
                description: Some("Delegated user manager".to_string()),
                permissions: vec!["system.users".to_string(), "library.view".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let delegated = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "delegated_mgr".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("DelegatedPass123!".to_string())),
                role_ids: vec![user_mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    // Delegated user CANNOT assign Admin role when creating a user.
    assert!(matches!(
        runtime
            .iam
            .create_user(
                CreateUserInput {
                    username: "escalated_admin".to_string(),
                    email: None,
                    password: Some(secrecy::SecretString::from("EscPass123!".to_string())),
                    role_ids: vec![admin_role_id],
                    disabled: false,
                },
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Delegated user CANNOT create a role with system.settings.
    assert!(matches!(
        runtime
            .iam
            .create_role(
                SaveRoleInput {
                    name: "SneakyAdmin".to_string(),
                    description: None,
                    permissions: vec!["system.settings".to_string()],
                },
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Delegated user CANNOT modify, reset password of, override, or delete the Admin user.
    assert!(matches!(
        runtime
            .iam
            .update_user(
                admin.user_id,
                UpdateUserInput {
                    username: None,
                    email: None,
                    password: Some(secrecy::SecretString::from("HijackedPass123!".to_string())),
                    role_ids: None,
                    disabled: None,
                },
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));
    assert!(matches!(
        runtime
            .iam
            .delete_user(admin.user_id, Some(delegated.id), AuditContext::default())
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));
    assert!(matches!(
        runtime
            .iam
            .set_user_permission_overrides(
                admin.user_id,
                vec![],
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Delegated user CAN create a Viewer user (subset of its permissions: wait — Viewer has calendar.view
    // which delegated does NOT hold! So Viewer must also be rejected, while a role with only library.view succeeds!).
    assert!(matches!(
        runtime
            .iam
            .create_user(
                CreateUserInput {
                    username: "viewer_attempt".to_string(),
                    email: None,
                    password: Some(secrecy::SecretString::from("ViewerPass123!".to_string())),
                    role_ids: vec![viewer_role_id],
                    disabled: false,
                },
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    let lib_only_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "LibViewerOnly".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(delegated.id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let lower_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "lower_user".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("LowerPass123!".to_string())),
                role_ids: vec![lib_only_role.id],
                disabled: false,
            },
            Some(delegated.id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    // Delegated user CANNOT grant system.settings override to lower_user.
    assert!(matches!(
        runtime
            .iam
            .set_user_permission_overrides(
                lower_user.id,
                vec![PermissionOverrideInput {
                    permission: "system.settings".to_string(),
                    effect: PermissionEffect::Grant,
                }],
                Some(delegated.id),
                AuditContext::default(),
            )
            .await,
        Err(marquee_core::CoreError::Forbidden(_))
    ));

    // Delegated user CAN delete lower_user and lib_only_role.
    runtime
        .iam
        .delete_user(lower_user.id, Some(delegated.id), AuditContext::default())
        .await
        .unwrap();
    runtime
        .iam
        .delete_role(
            lib_only_role.id,
            Some(delegated.id),
            AuditContext::default(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn security_audit_auth_lockout_forward_auth_unicode_and_redaction() {
    use std::collections::{BTreeMap, BTreeSet};
    use marquee_core::{
        AuditContext, AutomationSettings, CreateUserInput, SaveDownloadClientInput,
        SaveIndexerInput, SaveMediaServerInput, SaveProwlarrConfigInput, SaveRoleInput,
        SetupRequest, UpdateAuthSettingsInput, UpdateAutomationSettingsInput, UpdateUserInput,
    };
    use marquee_db::entities::{user_identities, user_roles, users};
    use marquee_domain::{DownloadClientType, FreeleechMode, IndexerProtocol, MediaServerType};
    use marquee_integrations::OidcTokenResponse;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

    let (runtime, _dir) = boot_runtime().await;
    let (admin, admin_local_token) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .unwrap();

    // 1. Finding #1: Non-Admin holding `system.settings` + `system.users` CANNOT update auth settings.
    let delegated_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "AuthDelegate".to_string(),
                description: None,
                permissions: vec!["system.settings".to_string(), "system.users".to_string()],
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let delegated = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "auth_delegate".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("DelegatePass123!".to_string())),
                role_ids: vec![delegated_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let mut cfg = runtime.settings.get_auth().await.unwrap().settings;
    let non_admin_caps: BTreeSet<String> = ["system.settings".to_string(), "system.users".to_string()]
        .into_iter()
        .collect();
    let err = runtime
        .settings
        .update_auth_for_actor_context(
            UpdateAuthSettingsInput {
                settings: cfg.clone(),
                oidc_client_secret: None,
            },
            Some(delegated.id),
            Some(&non_admin_caps),
        )
        .await
        .expect_err("non-Admin with system.settings+system.users must be rejected");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 2. Finding #2: Passwordless SSO-only Admin must be protected from lockout even when
    //    `local_auth_enabled` stays `true`, and `group_role_map` with empty `group_claim` /
    //    `groups_header` must NOT satisfy auto_provisions_admin.
    cfg.oidc.enabled = true;
    cfg.oidc.issuer_url = "https://idp.example.com".to_string();
    cfg.oidc.client_id = "marquee-client".to_string();
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: cfg.clone(),
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    // Link an OIDC identity to Admin and clear Admin's password hash (SSO-only Admin).
    let admin_uid_str = admin.user_id.to_string();
    let now = chrono::Utc::now();
    runtime
        .db
        .write_tx(|tx| {
            let uid = admin_uid_str.clone();
            Box::pin(async move {
                let row = users::Entity::find_by_id(&uid).one(tx).await?.unwrap();
                let mut active: users::ActiveModel = row.into();
                active.password_hash = Set(None);
                active.update(tx).await?;
                user_identities::ActiveModel {
                    user_id: Set(uid),
                    provider: Set("oidc".to_string()),
                    provider_issuer: Set("https://idp.example.com".to_string()),
                    provider_subject: Set("oidc-admin-sub".to_string()),
                    metadata_json: Set(None),
                    access_token_enc: Set(None),
                    token_updated_at: Set(None),
                    created_at: Set(now.into()),
                    updated_at: Set(now.into()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    // Disabling OIDC while `local_auth_enabled == true` must STILL be blocked because the sole
    // Admin has no password hash!
    let mut disable_oidc = cfg.clone();
    disable_oidc.local_auth_enabled = true;
    disable_oidc.oidc.enabled = false;
    let lockout_err = runtime
        .settings
        .update_auth_for_actor_context(
            UpdateAuthSettingsInput {
                settings: disable_oidc,
                oidc_client_secret: None,
            },
            Some(admin.user_id),
            None,
        )
        .await
        .expect_err("disabling sole SSO provider of passwordless Admin must be blocked");
    assert!(matches!(lockout_err, marquee_core::CoreError::Validation { .. }));

    // Trying to satisfy auto_provisions_admin with `forward_auth.group_role_map` while
    // `groups_header` is empty (custom mode with blank header) must also fail!
    let mut bad_fa_map = cfg.clone();
    bad_fa_map.oidc.enabled = false;
    bad_fa_map.forward_auth.enabled = true;
    bad_fa_map.forward_auth.preset = "custom".to_string();
    bad_fa_map.forward_auth.user_header = "Remote-User".to_string();
    bad_fa_map.forward_auth.groups_header = "   ".to_string();
    bad_fa_map.forward_auth.auto_provision = true;
    bad_fa_map.forward_auth.default_role = "Viewer".to_string();
    bad_fa_map.forward_auth.group_role_map =
        BTreeMap::from([("admins".to_string(), "Admin".to_string())]);
    let bad_fa_err = runtime
        .settings
        .update_auth_for_actor_context(
            UpdateAuthSettingsInput {
                settings: bad_fa_map,
                oidc_client_secret: None,
            },
            Some(admin.user_id),
            None,
        )
        .await
        .expect_err("forward_auth group_role_map with blank groups_header cannot count as Admin access");
    assert!(matches!(bad_fa_err, marquee_core::CoreError::Validation { .. }));

    // Same for OIDC group_role_map with blank `group_claim`:
    // Remove Admin's OIDC identity temporarily so only `auto_provisions_admin` could rescue lockout,
    // then verify blank `group_claim` fails closed with Validation!
    runtime
        .db
        .write_tx(|tx| {
            let uid = admin_uid_str.clone();
            Box::pin(async move {
                user_identities::Entity::delete_many()
                    .filter(user_identities::Column::UserId.eq(&uid))
                    .exec(tx)
                    .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();
    let mut bad_oidc_map = cfg.clone();
    bad_oidc_map.oidc.enabled = true;
    bad_oidc_map.oidc.issuer_url = "https://other-idp.example.com".to_string();
    bad_oidc_map.oidc.group_claim = "  ".to_string();
    bad_oidc_map.oidc.auto_provision = true;
    bad_oidc_map.oidc.default_role = "Viewer".to_string();
    bad_oidc_map.oidc.group_role_map =
        BTreeMap::from([("admins".to_string(), "Admin".to_string())]);
    let bad_oidc_err = runtime
        .settings
        .update_auth_for_actor_context(
            UpdateAuthSettingsInput {
                settings: bad_oidc_map,
                oidc_client_secret: None,
            },
            Some(admin.user_id),
            None,
        )
        .await
        .expect_err("oidc group_role_map with blank group_claim cannot count as Admin access");
    assert!(matches!(bad_oidc_err, marquee_core::CoreError::Validation { .. }));
    // Restore password on Admin before testing Finding #3 & #15.
    let admin_pw_hash = runtime
        .auth
        .hash_password_for_user("StrongPassword123!")
        .await
        .unwrap();
    runtime
        .db
        .write_tx(|tx| {
            let uid = admin_uid_str.clone();
            let hash = admin_pw_hash.clone();
            Box::pin(async move {
                let row = users::Entity::find_by_id(&uid).one(tx).await?.unwrap();
                let mut active: users::ActiveModel = row.into();
                active.password_hash = Set(Some(hash));
                active.update(tx).await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    // 3. Finding #3 & #4: Forward-Auth stale `source = "forward_auth"` roles fail live check when
    //    `group_role_map` is cleared; last-Admin preserved role promotes to `"manual"` (no 401 loop);
    //    `revoke_sessions_by_provider("forward_auth")` revokes only forward_auth sessions.
    let mut fa_cfg = runtime.settings.get_auth().await.unwrap().settings;
    fa_cfg.forward_auth.enabled = true;
    fa_cfg.forward_auth.preset = "authelia".to_string();
    fa_cfg.forward_auth.auto_provision = true;
    fa_cfg.forward_auth.default_role = "Viewer".to_string();
    fa_cfg.forward_auth.group_role_map =
        BTreeMap::from([("ops".to_string(), "AuthDelegate".to_string())]);
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: fa_cfg.clone(),
            oidc_client_secret: None,
        })
        .await
        .unwrap();

    let (fa_principal, fa_token) = runtime
        .external_auth
        .authenticate_forward_auth(
            "fa_ops_user",
            Some("fa_ops@example.com"),
            &["ops".to_string()],
            AuditContext::default(),
        )
        .await
        .unwrap();
    assert!(fa_principal.roles.contains(&"AuthDelegate".to_string()));
    assert!(
        runtime
            .external_auth
            .verify_forward_auth_live_groups(fa_principal.user_id, &["ops".to_string()])
            .await
            .unwrap()
    );

    // Clear `group_role_map`: Wave 7C proactively removes stale `source = "forward_auth"` role
    // rows atomically inside `update_auth`, and `verify_forward_auth_live_groups` still rejects
    // any stale `source = "forward_auth"` row as defense-in-depth.
    let mut fa_cleared = fa_cfg.clone();
    fa_cleared.forward_auth.group_role_map.clear();
    let (_updated_fa, fa_revoked) = runtime
        .settings
        .update_auth_for_actor_context_with_revocation(
            UpdateAuthSettingsInput {
                settings: fa_cleared.clone(),
                oidc_client_secret: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(fa_revoked, "clearing group_role_map must revoke forward_auth sessions atomically");
    runtime.auth.sessions().invalidate_all().await;
    let remaining_fa_rows = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.eq(fa_principal.user_id.to_string()))
        .filter(user_roles::Column::Source.eq("forward_auth"))
        .all(runtime.db.read().conn())
        .await
        .unwrap();
    assert!(
        remaining_fa_rows.is_empty(),
        "clearing group_role_map must proactively prune stale forward_auth role rows"
    );
    // Defense-in-depth: if a stale `source = "forward_auth"` row ever exists while map is empty,
    // `verify_forward_auth_live_groups` still rejects it.
    let fa_uid_for_stale = fa_principal.user_id.to_string();
    let delegate_rid = delegated_role.id.as_i64();
    runtime
        .db
        .write_tx(|tx| {
            let uid = fa_uid_for_stale.clone();
            Box::pin(async move {
                user_roles::ActiveModel {
                    user_id: Set(uid),
                    role_id: Set(delegate_rid),
                    source: Set("forward_auth".to_string()),
                }
                .insert(tx)
                .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    assert!(
        !runtime
            .external_auth
            .verify_forward_auth_live_groups(fa_principal.user_id, &[])
            .await
            .unwrap(),
        "stale forward_auth role row must fail verify_forward_auth_live_groups when group_role_map is cleared"
    );
    runtime
        .db
        .write_tx(|tx| {
            let uid = fa_uid_for_stale.clone();
            Box::pin(async move {
                user_roles::Entity::delete_many()
                    .filter(user_roles::Column::UserId.eq(uid))
                    .filter(user_roles::Column::RoleId.eq(delegate_rid))
                    .filter(user_roles::Column::Source.eq("forward_auth"))
                    .exec(tx)
                    .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    // Clearing `group_role_map` via `update_auth` atomically revokes `forward_auth` sessions
    // inside `write_tx` (M-17), keeping `admin_local_token` intact.
    assert!(runtime.auth.authenticate_session(&fa_token).await.is_err());
    assert!(
        runtime
            .auth
            .authenticate_session(&admin_local_token)
            .await
            .is_ok()
    );
    let revoked_count = runtime
        .auth
        .revoke_sessions_by_provider("forward_auth")
        .await
        .unwrap();
    assert_eq!(revoked_count, 0);

    // Last-Admin promotion: give Admin its Admin role with `source = "forward_auth"`, clear
    // `group_role_map`, and re-authenticate Admin via forward-auth -> Admin role is promoted to
    // `source = "manual"` so `verify_forward_auth_live_groups` returns `true` (zero 401 loop!).
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: fa_cleared.clone(),
            oidc_client_secret: None,
        })
        .await
        .unwrap();
    runtime
        .db
        .write_tx(|tx| {
            let uid = admin_uid_str.clone();
            Box::pin(async move {
                let rows = user_roles::Entity::find()
                    .filter(user_roles::Column::UserId.eq(&uid))
                    .all(tx)
                    .await?;
                for r in rows {
                    let rid = r.role_id;
                    user_roles::Entity::delete_many()
                        .filter(user_roles::Column::UserId.eq(&uid))
                        .filter(user_roles::Column::RoleId.eq(rid))
                        .filter(user_roles::Column::Source.eq(&r.source))
                        .exec(tx)
                        .await?;
                    user_roles::ActiveModel {
                        user_id: Set(uid.clone()),
                        role_id: Set(rid),
                        source: Set("forward_auth".to_string()),
                    }
                    .insert(tx)
                    .await?;
                }
                user_identities::ActiveModel {
                    user_id: Set(uid),
                    provider: Set("forward_auth".to_string()),
                    provider_issuer: Set(String::new()),
                    provider_subject: Set("admin_fa".to_string()),
                    metadata_json: Set(None),
                    access_token_enc: Set(None),
                    token_updated_at: Set(None),
                    created_at: Set(now.into()),
                    updated_at: Set(now.into()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();
    let (admin_fa_principal, _) = runtime
        .external_auth
        .authenticate_forward_auth("admin_fa", None, &[], AuditContext::default())
        .await
        .unwrap();
    assert!(admin_fa_principal.is_effective_admin());
    assert!(
        runtime
            .external_auth
            .verify_forward_auth_live_groups(admin_fa_principal.user_id, &[])
            .await
            .unwrap(),
        "promoted manual last-Admin role must pass verify_forward_auth_live_groups cleanly"
    );

    // 4. Finding #15: SQLite Unicode case-insensitive username conflict on `update_user`.
    let u1 = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "ÜserOne".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("UnicodePass123!".to_string())),
                role_ids: vec![],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let u2 = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "other_user".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("UnicodePass123!".to_string())),
                role_ids: vec![],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let uni_err = runtime
        .iam
        .update_user(
            u2.id,
            UpdateUserInput {
                username: Some("üserone".to_string()),
                email: None,
                password: None,
                role_ids: None,
                disabled: None,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .expect_err("Unicode case-folding collision on update_user must fail with 409");
    assert!(matches!(uni_err, marquee_core::CoreError::Conflict(_)));
    assert_eq!(u1.username, "ÜserOne");

    // 5. Finding #13a: Redacted Debug on core & integrations secret structs.
    let dbg_auto = format!(
        "{:?}",
        UpdateAutomationSettingsInput {
            settings: AutomationSettings::default(),
            cross_seed_api_key: Some(secrecy::SecretString::from("SUPER_SECRET_CROSS_SEED".to_string())),
        }
    );
    assert!(!dbg_auto.contains("SUPER_SECRET_CROSS_SEED"));
    assert!(dbg_auto.contains("[REDACTED]"));

    let dbg_dc = format!(
        "{:?}",
        SaveDownloadClientInput {
            options: Default::default(),
            name: "qbit".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://localhost:8080".to_string(),
            username: Some("u".to_string()),
            secret: Some("SUPER_SECRET_DC".to_string()),
            category_movies: None,
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        }
    );
    assert!(!dbg_dc.contains("SUPER_SECRET_DC"));

    let dbg_idx = format!(
        "{:?}",
        SaveIndexerInput {
            name: "idx".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: "http://localhost:9696".to_string(),
            api_key: Some(secrecy::SecretString::from("SUPER_SECRET_IDX".to_string())),
            categories: vec![],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 30,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        }
    );
    assert!(!dbg_idx.contains("SUPER_SECRET_IDX"));

    let dbg_prow = format!(
        "{:?}",
        SaveProwlarrConfigInput {
            base_url: "http://prowlarr:9696".to_string(),
            api_key: Some(secrecy::SecretString::from("SUPER_SECRET_PROWLARR".to_string())),
            sync_indexers: true,
            tag_filter: String::new(),
        }
    );
    assert!(!dbg_prow.contains("SUPER_SECRET_PROWLARR"));

    let dbg_ms = format!(
        "{:?}",
        SaveMediaServerInput {
            name: "Plex".to_string(),
            server_type: MediaServerType::Plex,
            base_url: "http://plex:32400".to_string(),
            api_token: Some(secrecy::SecretString::from("SUPER_SECRET_PLEX_API".to_string())),
            plex_discovery_token: Some(secrecy::SecretString::from("SUPER_SECRET_PLEX_DISC".to_string())),
            plex_machine_id: None,
            allow_insecure_tls: false,
            enabled: true,
            notify_on_import: true,
            notify_on_upgrade: true,
            notify_on_rename: false,
            notify_on_delete: false,
            tag_ids: vec![],
            path_mappings: vec![],
        }
    );
    assert!(!dbg_ms.contains("SUPER_SECRET_PLEX_API"));
    assert!(!dbg_ms.contains("SUPER_SECRET_PLEX_DISC"));

    let dbg_oidc = format!(
        "{:?}",
        OidcTokenResponse {
            access_token: Some("SUPER_SECRET_ACCESS".to_string()),
            id_token: Some("SUPER_SECRET_ID".to_string()),
        }
    );
    assert!(!dbg_oidc.contains("SUPER_SECRET_ACCESS"));
    assert!(!dbg_oidc.contains("SUPER_SECRET_ID"));
}

#[tokio::test]
async fn revoke_user_identity_prunes_orphaned_provider_roles_and_protects_last_admin() {
    use marquee_core::AuditContext;
    use marquee_db::entities::{roles, user_identities, user_roles};
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

    let (runtime, _dir) = boot_runtime().await;
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    let mod_role = roles::Entity::find()
        .filter(roles::Column::Name.eq("Moderator"))
        .one(runtime.db.read().conn())
        .await
        .unwrap()
        .expect("Moderator role");
    let viewer_role = roles::Entity::find()
        .filter(roles::Column::Name.eq("Viewer"))
        .one(runtime.db.read().conn())
        .await
        .unwrap()
        .expect("Viewer role");

    let alice = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "alice_idp".to_string(),
                email: Some("alice@example.com".to_string()),
                password: Some(secrecy::SecretString::from("AlicePass123!".to_string())),
                role_ids: vec![marquee_domain::RoleId::new(viewer_role.id)],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();

    let now = Utc::now().fixed_offset();
    let ident_id = runtime
        .db
        .write_tx(|tx| {
            let uid = alice.id.to_string();
            Box::pin(async move {
                let ident = user_identities::ActiveModel {
                    user_id: Set(uid.clone()),
                    provider: Set("oidc".to_string()),
                    provider_issuer: Set("https://idp.example.com".to_string()),
                    provider_subject: Set("alice-sub-1".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                user_roles::ActiveModel {
                    user_id: Set(uid),
                    role_id: Set(mod_role.id),
                    source: Set("oidc".to_string()),
                }
                .insert(tx)
                .await?;
                Ok::<i64, marquee_core::CoreError>(ident.id)
            })
        })
        .await
        .unwrap();

    // Revoking the sole OIDC identity prunes the orphaned `source = "oidc"` role
    // while keeping the manual `Viewer` role intact.
    runtime
        .iam
        .revoke_user_identity_with_actor_permissions(
            alice.id,
            marquee_domain::UserIdentityId::new(ident_id),
            Some(admin.user_id),
            Some(&admin.permissions),
            AuditContext::default(),
        )
        .await
        .expect("revoke alice oidc identity");

    let alice_after = runtime.iam.get_user(alice.id).await.unwrap();
    assert_eq!(alice_after.roles, vec!["Viewer".to_string()]);
    let audit = runtime
        .iam
        .list_audit_logs(AuditLogFilter {
            event_type: Some("iam.user_identity_revoked".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(audit.items[0].details.as_ref().unwrap()["pruned_role_ids"], json!([mod_role.id]));

    // Last-Admin protection: even if the Admin has a local password, revoking the sole OIDC
    // identity that supplies their only Admin role must be blocked with Conflict.
    let admin_role = roles::Entity::find()
        .filter(roles::Column::Name.eq("Admin"))
        .filter(roles::Column::IsSystem.eq(true))
        .one(runtime.db.read().conn())
        .await
        .unwrap()
        .expect("Admin role");
    let admin_oidc_id = runtime
        .db
        .write_tx(|tx| {
            let aid = admin.user_id.to_string();
            Box::pin(async move {
                user_roles::Entity::delete_many()
                    .filter(user_roles::Column::UserId.eq(&aid))
                    .exec(tx)
                    .await?;
                user_roles::ActiveModel {
                    user_id: Set(aid.clone()),
                    role_id: Set(admin_role.id),
                    source: Set("oidc".to_string()),
                }
                .insert(tx)
                .await?;
                let ident = user_identities::ActiveModel {
                    user_id: Set(aid),
                    provider: Set("oidc".to_string()),
                    provider_issuer: Set("https://idp.example.com".to_string()),
                    provider_subject: Set("admin-sub-1".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<i64, marquee_core::CoreError>(ident.id)
            })
        })
        .await
        .unwrap();

    let err = runtime
        .iam
        .revoke_user_identity_with_actor_permissions(
            admin.user_id,
            marquee_domain::UserIdentityId::new(admin_oidc_id),
            Some(admin.user_id),
            None,
            AuditContext::default(),
        )
        .await
        .expect_err("must not drop last Admin via orphaned OIDC role pruning");
    assert!(matches!(err, marquee_core::CoreError::Conflict(_)));
}

#[tokio::test]
async fn scoped_api_key_with_all_permissions_is_not_effective_admin() {
    use marquee_core::ALL_PERMISSIONS;
    use marquee_domain::ImportListAction;

    let (runtime, _dir) = boot_runtime().await;
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    let all_scopes: Vec<String> = ALL_PERMISSIONS.iter().map(|p| p.to_string()).collect();
    let (_summary, raw_key) = runtime
        .auth
        .create_api_key(admin.user_id, "AllPermsScoped", Some(all_scopes))
        .await
        .unwrap();

    let scoped_principal = runtime.auth.authenticate_api_key(&raw_key).await.unwrap();
    assert_eq!(scoped_principal.permissions.len(), ALL_PERMISSIONS.len());
    assert!(
        !scoped_principal.is_effective_admin(),
        "scoped API key must never be effective Admin even with all permissions"
    );

    // Scoped API key cannot delegate an automated import list to an Admin user (H-3).
    let err = runtime
        .import_lists
        .create_for_actor(
            marquee_core::CreateImportListInput {
                name: "Scoped Escalation".to_string(),
                provider: marquee_domain::ImportListProviderType::Tmdb,
                enabled: false,
                action: ImportListAction::CreateRequest,
                media_filter: marquee_domain::ImportListMediaFilter::Movie,
                config: json!({ "list_kind": "popular" }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                discover_sort_order: 0,
                shared_with_users: false,
                sync_level: marquee_domain::ImportListSyncLevel::Disabled,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: false,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
                request_user_id: Some(admin.user_id),
                tag_ids: vec![],
            },
            Some(&scoped_principal),
        )
        .await
        .expect_err("scoped API key must not delegate import list to Admin user");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));
}

#[tokio::test]
async fn oidc_userinfo_fails_closed_when_group_claim_absent_from_id_token() {
    const TEST_ED25519_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIH0KFRVI1322hGatXszw4hURkZEdAax1owkoRdKr5f0C\n-----END PRIVATE KEY-----\n";
    const TEST_ED25519_X: &str = "_CaMrINlCa2FlXb3g7oek3YmLnIiNYH1aDogF6Oakck";

    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    let mut cfg = runtime.settings.get_auth().await.unwrap().settings;
    cfg.oidc.enabled = true;
    cfg.oidc.issuer_url = mock.uri();
    cfg.oidc.client_id = "marquee-client".to_string();
    cfg.oidc.auto_provision = true;
    cfg.oidc.group_claim = "groups".to_string();
    cfg.oidc
        .group_role_map
        .insert("admins".to_string(), "Admin".to_string());
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: cfg,
            oidc_client_secret: Some(secrecy::SecretString::from("oidc-sec".to_string())),
        })
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": mock.uri(),
            "authorization_endpoint": format!("{}/authorize", mock.uri()),
            "token_endpoint": format!("{}/token", mock.uri()),
            "userinfo_endpoint": format!("{}/userinfo", mock.uri()),
            "jwks_uri": format!("{}/jwks", mock.uri())
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/jwks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "keys": [{
                "kty": "OKP",
                "crv": "Ed25519",
                "kid": "test-ed-1",
                "alg": "EdDSA",
                "use": "sig",
                "x": TEST_ED25519_X
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/userinfo"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&mock)
        .await;

    let start = runtime
        .external_auth
        .oidc_start("https://marquee.example.com/api/v1/auth/oidc/callback")
        .await
        .unwrap();
    let nonce = url::Url::parse(&start.authorize_url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "nonce")
        .map(|(_, v)| v.to_string())
        .unwrap();
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::EdDSA);
    header.kid = Some("test-ed-1".to_string());
    let id_token = jsonwebtoken::encode(
        &header,
        &json!({
            "iss": mock.uri(),
            "aud": "marquee-client",
            "sub": "sub-group-test",
            "nonce": nonce,
            "iat": Utc::now().timestamp(),
            "exp": (Utc::now().timestamp() + 300),
            "preferred_username": "group_user"
        }),
        &jsonwebtoken::EncodingKey::from_ed_pem(TEST_ED25519_PEM.as_bytes()).unwrap(),
    )
    .unwrap();
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "acc-tok",
            "id_token": id_token
        })))
        .mount(&mock)
        .await;

    let err = runtime
        .external_auth
        .oidc_callback(&start.state, "code-1", marquee_core::AuditContext::default())
        .await
        .expect_err("userinfo 500 must fail closed when group claim is missing from id_token");
    assert!(matches!(err, marquee_core::CoreError::External(_)));
}

#[tokio::test]
async fn public_backchannel_ssrf_guard_blocks_loopback_and_private_ips() {
    let loopback = url::Url::parse("http://127.0.0.1/token").unwrap();
    let private_ip = url::Url::parse("http://10.0.0.5/jwks").unwrap();
    let localhost = url::Url::parse("https://localhost/userinfo").unwrap();

    for blocked in [&loopback, &private_ip, &localhost] {
        let err = marquee_integrations::http::validate_public_backchannel_url(blocked)
            .await
            .expect_err("non-public back-channel URL must be blocked");
        assert!(err.is::<marquee_integrations::http::SsrfBlockedError>());
    }
}

#[tokio::test]
async fn iam_user_privilege_guard_blocks_request_policy_escalation_and_delegation() {
    use marquee_domain::{
        ImportListAction, ImportListMediaFilter, ImportListProviderType, ImportListSyncLevel,
        MediaType, PermissionEffect, QualityProfileId, QuotaOverrideSpec, RoleProfileGrantSpec,
        UserProfileGrantOverrideSpec,
    };

    let (runtime, _dir) = boot_runtime().await;
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    // Pick two movie quality profiles (standard vs restricted).
    let movie_profiles: Vec<_> = runtime
        .quality
        .list_profiles()
        .await
        .expect("list profiles")
        .into_iter()
        .filter(|p| {
            matches!(
                p.media_type,
                marquee_domain::VirtualMediaType::Movie | marquee_domain::VirtualMediaType::Any
            )
        })
        .collect();
    assert!(
        movie_profiles.len() >= 2,
        "expected at least 2 seeded movie/any quality profiles"
    );
    let basic_profile_id = movie_profiles[0].id;
    let restricted_profile_id = movie_profiles[1].id;

    // Tighten global default request quotas to finite caps (movie=2/7d, tv=2/7d).
    runtime
        .requests
        .update_settings(marquee_core::UpdateRequestSettingsInput {
            enabled: Some(true),
            movie_limit: Some(2),
            movie_window_days: Some(7),
            tv_limit: Some(2),
            tv_window_days: Some(7),
            tv_quota_mode: None,
            allow_requester_note: None,
            auto_search_on_approve: None,
        })
        .await
        .expect("update request settings");

    // Create delegated UserMgr role (NO auto_approve, NO unlimited, NO library.manage, NO requests.manage).
    let user_mgr_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "UserMgr".to_string(),
                description: None,
                permissions: vec![
                    "system.users".to_string(),
                    "library.view".to_string(),
                    "requests.create".to_string(),
                ],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create UserMgr role");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            user_mgr_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: basic_profile_id,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set UserMgr request policy");

    // Create non-system VIP role with identical narrow RBAC perms, but elevated request policies.
    let vip_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "VIP".to_string(),
                description: None,
                permissions: vec!["library.view".to_string(), "requests.create".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create VIP role");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            vip_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: restricted_profile_id,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(0),
                    movie_window_days: Some(7),
                    tv_limit: Some(0),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set VIP request policy");

    let roles = runtime.iam.list_roles().await.unwrap();
    let requester_role_id = roles
        .iter()
        .find(|r| r.name == "Requester")
        .expect("Requester role")
        .id;

    // Create delegated manager `alice`.
    let alice = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "alice_mgr".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("AlicePass123!".to_string())),
                role_ids: vec![user_mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create alice");

    // Create `victim` with basic Requester RBAC role + Admin-granted elevated per-user request policies.
    let victim = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "victim_vip".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("VictimPass123!".to_string())),
                role_ids: vec![requester_role_id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create victim");
    runtime
        .requests
        .put_user_policy_for_actor(
            &admin,
            victim.id,
            marquee_core::UpdateUserRequestPolicyInput {
                profile_overrides: vec![UserProfileGrantOverrideSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: restricted_profile_id,
                    effect: PermissionEffect::Grant,
                    auto_approve: Some(true),
                }],
                quota_override: QuotaOverrideSpec {
                    movie_limit: Some(0),
                    movie_window_days: None,
                    tv_limit: None,
                    tv_window_days: None,
                },
                plex_auto_request_movies: None,
                plex_auto_request_tv: None,
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("grant victim elevated per-user request policy");

    // Create regular `peer` holding only UserMgr-compatible request privileges (no elevated grants).
    let peer_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "BasicPeer".to_string(),
                description: None,
                permissions: vec!["library.view".to_string(), "requests.create".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create BasicPeer role");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            peer_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: basic_profile_id,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(1),
                    movie_window_days: Some(14),
                    tv_limit: Some(1),
                    tv_window_days: Some(14),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set BasicPeer policy");

    // Path A: non-Admin cannot modify their own role assignments (even to assign VIP or any role).
    let err = runtime
        .iam
        .update_user(
            alice.id,
            marquee_core::UpdateUserInput {
                username: None,
                email: None,
                password: None,
                role_ids: Some(vec![user_mgr_role.id, vip_role.id]),
                disabled: None,
            },
            Some(alice.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("Path A: non-Admin self role edit must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // Path B: non-Admin cannot create a sockpuppet assigned the VIP role.
    let err = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "alt_vip".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("AltPass123!".to_string())),
                role_ids: vec![vip_role.id],
                disabled: false,
            },
            Some(alice.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("Path B: sockpuppet with VIP role must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // Path C: non-Admin cannot reset password, override, or delete a user with elevated request policies.
    let err = runtime
        .iam
        .update_user(
            victim.id,
            marquee_core::UpdateUserInput {
                username: None,
                email: None,
                password: Some(secrecy::SecretString::from("Hijacked123!".to_string())),
                role_ids: None,
                disabled: None,
            },
            Some(alice.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("Path C1: password reset of elevated user must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    let err = runtime
        .iam
        .set_user_permission_overrides(
            victim.id,
            vec![marquee_core::PermissionOverrideInput {
                permission: "library.view".to_string(),
                effect: PermissionEffect::Deny,
            }],
            Some(alice.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("Path C2: override edit on elevated user must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    let err = runtime
        .iam
        .delete_user(
            victim.id,
            Some(alice.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("Path C3: deleting elevated user must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // Path D: even a non-Admin with system.settings + system.users + requests.manage
    // (lacking requests.auto_approve / requests.unlimited) cannot delegate an import list to victim.
    let list_mgr_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "ListDelegator".to_string(),
                description: None,
                permissions: vec![
                    "system.settings".to_string(),
                    "system.users".to_string(),
                    "requests.manage".to_string(),
                    "requests.create".to_string(),
                    "library.view".to_string(),
                ],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create ListDelegator role");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            list_mgr_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: basic_profile_id,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set ListDelegator policy");
    let list_mgr = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "list_mgr".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ListMgr123!".to_string())),
                role_ids: vec![list_mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create list_mgr");
    let (_, list_mgr_tok) = runtime
        .auth
        .login_local(
            "list_mgr",
            "ListMgr123!",
            None,
            None,
        )
        .await
        .expect("login list_mgr");
    let list_mgr_principal = runtime
        .auth
        .authenticate_session(&list_mgr_tok)
        .await
        .expect("auth list_mgr");
    let err = runtime
        .import_lists
        .create_for_actor(
            marquee_core::CreateImportListInput {
                name: "Delegation Escalation".to_string(),
                provider: ImportListProviderType::Tmdb,
                enabled: false,
                action: ImportListAction::CreateRequest,
                media_filter: ImportListMediaFilter::Movie,
                config: json!({ "list_kind": "popular" }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                discover_sort_order: 0,
                shared_with_users: false,
                sync_level: ImportListSyncLevel::Disabled,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: false,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
                request_user_id: Some(victim.id),
                tag_ids: vec![],
            },
            Some(&list_mgr_principal),
        )
        .await
        .expect_err("Path D: delegating import list to elevated victim must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // Regression E: global default quota escalation via empty `role_ids: []` (create & update).
    runtime
        .requests
        .update_settings(marquee_core::UpdateRequestSettingsInput {
            enabled: Some(true),
            movie_limit: Some(0), // unlimited global default > alice's 2/7d cap
            movie_window_days: Some(7),
            tv_limit: Some(0),
            tv_window_days: Some(7),
            tv_quota_mode: None,
            allow_requester_note: None,
            auto_search_on_approve: None,
        })
        .await
        .expect("widen global defaults to unlimited");
    let err = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "empty_role_escalation".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("EmptyEsc123!".to_string())),
                role_ids: vec![],
                disabled: false,
            },
            Some(alice.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("empty role_ids inheriting unlimited global default must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // Restore tight global defaults (2/7d) so subsequent peer controls stay within alice's cap.
    runtime
        .requests
        .update_settings(marquee_core::UpdateRequestSettingsInput {
            enabled: Some(true),
            movie_limit: Some(2),
            movie_window_days: Some(7),
            tv_limit: Some(2),
            tv_window_days: Some(7),
            tv_quota_mode: None,
            allow_requester_note: None,
            auto_search_on_approve: None,
        })
        .await
        .expect("restore tight global defaults");

    // Regression F: per-profile `auto_approve: Some(true)` escalation even when actor holds
    // global `requests.auto_approve` but has explicit `auto_approve: Some(false)` on that profile.
    let auto_mgr_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "AutoDeniedOnBasic".to_string(),
                description: None,
                permissions: vec![
                    "system.users".to_string(),
                    "library.view".to_string(),
                    "requests.create".to_string(),
                    "requests.auto_approve".to_string(),
                ],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create AutoDeniedOnBasic role");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            auto_mgr_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: basic_profile_id,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set AutoDeniedOnBasic policy");
    let auto_true_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "AutoAllowedOnBasic".to_string(),
                description: None,
                permissions: vec!["library.view".to_string(), "requests.create".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create AutoAllowedOnBasic role");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            auto_true_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: basic_profile_id,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set AutoAllowedOnBasic policy");
    let auto_mgr = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "auto_mgr".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("AutoMgr123!".to_string())),
                role_ids: vec![auto_mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create auto_mgr");
    let err = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "auto_esc_user".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("AutoEsc123!".to_string())),
                role_ids: vec![auto_true_role.id],
                disabled: false,
            },
            Some(auto_mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("per-profile auto_approve escalation must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // Positive control 1: UserMgr CAN create, update, and delete a peer whose request privileges <= UserMgr's own.
    let peer = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "basic_peer".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("PeerPass123!".to_string())),
                role_ids: vec![peer_role.id],
                disabled: false,
            },
            Some(alice.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("UserMgr must be allowed to create lower-privilege peer");
    let _ = runtime
        .iam
        .update_user(
            peer.id,
            marquee_core::UpdateUserInput {
                username: None,
                email: Some(Some("peer@example.com".to_string())),
                password: None,
                role_ids: None,
                disabled: None,
            },
            Some(alice.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("UserMgr must be allowed to update lower-privilege peer");
    runtime
        .iam
        .delete_user(peer.id, Some(alice.id), marquee_core::AuditContext::default())
        .await
        .expect("UserMgr must be allowed to delete lower-privilege peer");

    // Positive control 2: System Admin CAN update victim and assign VIP role.
    let _ = runtime
        .iam
        .update_user(
            victim.id,
            marquee_core::UpdateUserInput {
                username: None,
                email: Some(Some("victim_admin_ok@example.com".to_string())),
                password: None,
                role_ids: Some(vec![requester_role_id, vip_role.id]),
                disabled: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("Admin must succeed on all IAM mutations");

    // Positive control 3: list_mgr can create an import list targeting self (no elevation).
    let _ = runtime
        .import_lists
        .create_for_actor(
            marquee_core::CreateImportListInput {
                name: "Self Delegation OK".to_string(),
                provider: ImportListProviderType::Tmdb,
                enabled: false,
                action: ImportListAction::CreateRequest,
                media_filter: ImportListMediaFilter::Movie,
                config: json!({ "list_kind": "popular" }),
                secret_override: None,
                trakt_oauth_grant_id: None,
                oauth_grant_id: None,
                show_on_discover: false,
                discover_sort_order: 0,
                shared_with_users: false,
                sync_level: ImportListSyncLevel::Disabled,
                target_library_id: None,
                quality_profile_id: None,
                root_folder_id: None,
                monitored: false,
                search_on_add: false,
                min_rating: None,
                min_year: None,
                max_items_per_sync: 20,
                sync_interval_minutes: 60,
                request_user_id: Some(list_mgr.id),
                tag_ids: vec![],
            },
            Some(&list_mgr_principal),
        )
        .await
        .expect("list_mgr self-delegation must succeed");

    // Sanity check unused profile id import not needed.
    let _ = QualityProfileId::new(basic_profile_id.as_i64());
}

#[tokio::test]
async fn pg_concurrent_iam_user_role_and_auth_settings_lock_ordering() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };

    let db = marquee_core::connect_migrate_and_bootstrap(&pg_url)
        .await
        .expect("connect, migrate, and bootstrap postgres");
    assert_eq!(db.engine(), marquee_db::DbEngine::Postgres);
    let key = std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests());
    let runtime = std::sync::Arc::new(marquee_core::AppRuntime::new(db.clone(), key));

    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let admin_role_id = runtime
        .iam
        .list_roles()
        .await
        .expect("list roles")
        .into_iter()
        .find(|r| r.name == "Admin" && r.is_system)
        .expect("system Admin role")
        .id;

    let user_a = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: format!("pg_lock_a_{suffix}"),
                email: None,
                password: Some(secrecy::SecretString::from("PgLockPass123!".to_string())),
                role_ids: vec![admin_role_id],
                disabled: false,
            },
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create pg temp admin A");
    let user_b = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: format!("pg_lock_b_{suffix}"),
                email: None,
                password: Some(secrecy::SecretString::from("PgLockPass123!".to_string())),
                role_ids: vec![admin_role_id],
                disabled: false,
            },
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create pg temp admin B");

    let role_name_1 = format!("PgLockRoleA_{suffix}");
    let role_name_2 = format!("PgLockRoleB_{suffix}");
    let temp_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: role_name_1.clone(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create pg temp role");

    let original_auth = runtime
        .settings
        .get_auth_public()
        .await
        .expect("save original settings.auth");

    for round in 0..10u32 {
        let next_email = Some(Some(format!("pg_lock_a_{suffix}_{round}@example.com")));
        let next_role_name = if round % 2 == 0 {
            role_name_2.clone()
        } else {
            role_name_1.clone()
        };
        let mut next_auth = original_auth.clone();
        next_auth.session_lifetime_days = if round % 2 == 0 { 30 } else { 31 };

        let rt1 = runtime.clone();
        let rt2 = runtime.clone();
        let rt3 = runtime.clone();
        let uid_a = user_a.id;
        let uid_b = user_b.id;
        let rid = temp_role.id;

        let (r_user, r_role, r_auth) = tokio::join!(
            rt1.iam.update_user(
                uid_a,
                marquee_core::UpdateUserInput {
                    username: None,
                    email: next_email,
                    password: None,
                    role_ids: None,
                    disabled: None,
                },
                Some(uid_b),
                marquee_core::AuditContext::default(),
            ),
            rt2.iam.update_role(
                rid,
                marquee_core::SaveRoleInput {
                    name: next_role_name,
                    description: None,
                    permissions: vec!["library.view".to_string()],
                },
                Some(uid_b),
                marquee_core::AuditContext::default(),
            ),
            rt3.settings.update_auth_for_actor_context(
                marquee_core::UpdateAuthSettingsInput {
                    settings: next_auth,
                    oidc_client_secret: None,
                },
                Some(uid_b),
                None,
            ),
        );

        assert!(
            r_user.is_ok(),
            "round {round} update_user failed (possible PG deadlock): {r_user:?}"
        );
        assert!(
            r_role.is_ok(),
            "round {round} update_role failed (possible PG deadlock): {r_role:?}"
        );
        assert!(
            r_auth.is_ok(),
            "round {round} update_auth failed (possible PG deadlock): {r_auth:?}"
        );
    }

    // Restore settings.auth and remove temporary fixtures cleanly.
    runtime
        .settings
        .update_auth_for_actor_context(
            marquee_core::UpdateAuthSettingsInput {
                settings: original_auth,
                oidc_client_secret: None,
            },
            Some(user_b.id),
            None,
        )
        .await
        .expect("restore original settings.auth");
    runtime
        .iam
        .delete_role(temp_role.id, None, marquee_core::AuditContext::default())
        .await
        .expect("delete pg temp role");
    runtime
        .iam
        .delete_user(user_a.id, None, marquee_core::AuditContext::default())
        .await
        .expect("delete pg temp admin A");
    // Delete temp admin B directly so this test cleans up even on an empty DB with no other Admin.
    db.write_tx(|tx| {
        let uid = user_b.id.to_string();
        Box::pin(async move {
            use sea_orm::EntityTrait;
            marquee_db::entities::users::Entity::delete_by_id(uid)
                .exec(tx)
                .await
                .map(|_| ())
        })
    })
    .await
    .expect("cleanup pg temp admin B");
}

#[tokio::test]
async fn wave6a_iam_role_override_and_session_privilege_guards() {
    use marquee_domain::{
        MediaType, PermissionEffect, QuotaOverrideSpec, RoleProfileGrantSpec,
        UserProfileGrantOverrideSpec, VirtualMediaType,
    };
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    let (runtime, _dir) = boot_runtime().await;
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    let movie_profiles: Vec<_> = runtime
        .quality
        .list_profiles()
        .await
        .expect("list profiles")
        .into_iter()
        .filter(|p| matches!(p.media_type, VirtualMediaType::Movie | VirtualMediaType::Any))
        .collect();
    assert!(movie_profiles.len() >= 2);
    let basic_pid = movie_profiles[0].id;
    let vip_pid = movie_profiles[1].id;

    runtime
        .requests
        .update_settings(marquee_core::UpdateRequestSettingsInput {
            enabled: Some(true),
            movie_limit: Some(2),
            movie_window_days: Some(7),
            tv_limit: Some(2),
            tv_window_days: Some(7),
            tv_quota_mode: None,
            allow_requester_note: None,
            auto_search_on_approve: None,
        })
        .await
        .expect("tighten global defaults");

    // Non-Admin manager with global requests.auto_approve + explicit auto_approve=Some(false) on basic_pid.
    let mgr_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "Wave6AMgr".to_string(),
                description: None,
                permissions: vec![
                    "system.users".to_string(),
                    "library.view".to_string(),
                    "requests.create".to_string(),
                    "requests.auto_approve".to_string(),
                ],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create mgr role");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            mgr_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: basic_pid,
                    auto_approve: Some(false),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set mgr policy");
    let mgr = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "w6a_mgr".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("MgrPass123!".to_string())),
                role_ids: vec![mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create mgr");

    // Role holding requests.auto_approve + basic_pid with auto_approve: None (resolves to true!).
    let inherit_auto_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "InheritAuto".to_string(),
                description: None,
                permissions: vec![
                    "library.view".to_string(),
                    "requests.create".to_string(),
                    "requests.auto_approve".to_string(),
                ],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create InheritAuto");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            inherit_auto_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: basic_pid,
                    auto_approve: None,
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set InheritAuto policy");

    // 1. create_user with InheritAuto must fail post-mutation UserPrivilegeGuard check.
    let err = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "w6a_esc1".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("EscPass123!".to_string())),
                role_ids: vec![inherit_auto_role.id],
                disabled: false,
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("create_user with auto_approve:None + requests.auto_approve must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 2. Role without requests.auto_approve + basic_pid(auto_approve: None) -> Grant override escalates -> blocked!
    let plain_inherit_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "PlainInherit".to_string(),
                description: None,
                permissions: vec!["library.view".to_string(), "requests.create".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create PlainInherit");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            plain_inherit_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: basic_pid,
                    auto_approve: None,
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set PlainInherit policy");
    let plain_user = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "w6a_plain".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("PlainPass123!".to_string())),
                role_ids: vec![plain_inherit_role.id],
                disabled: false,
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create plain_user");
    let err = runtime
        .iam
        .set_user_permission_overrides_with_actor_permissions(
            plain_user.id,
            vec![marquee_core::PermissionOverrideInput {
                permission: "requests.auto_approve".to_string(),
                effect: PermissionEffect::Grant,
            }],
            Some(mgr.id),
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("Granting requests.auto_approve onto auto_approve:None user must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 3. update_user combining PlainInherit + AutoOnlyRole (empty grants) -> post-mutation check blocks it.
    let auto_only_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "AutoOnly".to_string(),
                description: None,
                permissions: vec!["requests.auto_approve".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create AutoOnly");
    let err = runtime
        .iam
        .update_user(
            plain_user.id,
            marquee_core::UpdateUserInput {
                username: None,
                email: None,
                password: None,
                role_ids: Some(vec![plain_inherit_role.id, auto_only_role.id]),
                disabled: None,
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("update_user combining roles to activate auto_approve:None must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 4. Non-Admin CANNOT self-grant permission overrides.
    let err = runtime
        .iam
        .set_user_permission_overrides_with_actor_permissions(
            mgr.id,
            vec![marquee_core::PermissionOverrideInput {
                permission: "library.view".to_string(),
                effect: PermissionEffect::Grant,
            }],
            Some(mgr.id),
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin self-override must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 5. Non-Admin CANNOT edit their own held role, built-in role, or auth-settings-referenced role.
    let err = runtime
        .iam
        .update_role(
            mgr_role.id,
            marquee_core::SaveRoleInput {
                name: "Wave6AMgr".to_string(),
                description: Some("tampered".to_string()),
                permissions: vec!["system.users".to_string()],
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin editing self-held role must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    let viewer_role = runtime
        .iam
        .list_roles()
        .await
        .expect("list roles")
        .into_iter()
        .find(|r| r.name == "Viewer")
        .expect("Viewer role");
    let err = runtime
        .iam
        .update_role(
            viewer_role.id,
            marquee_core::SaveRoleInput {
                name: "Viewer".to_string(),
                description: Some("tampered".to_string()),
                permissions: vec!["library.view".to_string()],
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin editing built-in role must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 6. Non-Admin CANNOT update/delete VIP role holding unheld profile, nor add auto_approve to PlainInherit.
    let vip_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "Wave6AVip".to_string(),
                description: None,
                permissions: vec!["library.view".to_string(), "requests.create".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create Wave6AVip");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            vip_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![RoleProfileGrantSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: vip_pid,
                    auto_approve: Some(true),
                }],
                quota: QuotaOverrideSpec {
                    movie_limit: Some(2),
                    movie_window_days: Some(7),
                    tv_limit: Some(2),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set VIP policy");
    let err = runtime
        .iam
        .update_role(
            vip_role.id,
            marquee_core::SaveRoleInput {
                name: "Wave6AVip".to_string(),
                description: Some("tampered".to_string()),
                permissions: vec!["library.view".to_string()],
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin updating VIP role must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));
    let err = runtime
        .iam
        .delete_role(vip_role.id, Some(mgr.id), marquee_core::AuditContext::default())
        .await
        .expect_err("non-Admin deleting VIP role must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));
    let err = runtime
        .iam
        .update_role(
            plain_inherit_role.id,
            marquee_core::SaveRoleInput {
                name: "PlainInherit".to_string(),
                description: None,
                permissions: vec![
                    "library.view".to_string(),
                    "requests.create".to_string(),
                    "requests.auto_approve".to_string(),
                ],
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("adding requests.auto_approve to auto_approve:None role must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 7. Non-Admin CANNOT update a custom role referenced in settings.auth.
    let auth_ref_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "AuthRefRole".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create AuthRefRole");
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let val = json!({ "oidc": { "default_role": "AuthRefRole" } }).to_string();
                let now = chrono::Utc::now().fixed_offset();
                if marquee_db::entities::settings::Entity::find_by_id(
                    marquee_core::CONFIG_KEY_AUTH,
                )
                .one(tx)
                .await?
                .is_some()
                {
                    let mut am = marquee_db::entities::settings::ActiveModel {
                        key: Set(marquee_core::CONFIG_KEY_AUTH.to_string()),
                        ..Default::default()
                    };
                    am.value_text = Set(val);
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                } else {
                    marquee_db::entities::settings::ActiveModel {
                        key: Set(marquee_core::CONFIG_KEY_AUTH.to_string()),
                        value_text: Set(val),
                        encrypted: Set(false),
                        schema_version: Set(1),
                        updated_at: Set(now),
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .expect("seed settings.auth");
    let err = runtime
        .iam
        .update_role(
            auth_ref_role.id,
            marquee_core::SaveRoleInput {
                name: "AuthRefRoleRenamed".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin renaming settings.auth role must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 8. Non-Admin CANNOT revoke_session or revoke_user_identity on an elevated user.
    let vip_user = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "w6a_vip_user".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("VipPass123!".to_string())),
                role_ids: vec![viewer_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create vip_user");
    runtime
        .requests
        .put_user_policy_for_actor(
            &admin,
            vip_user.id,
            marquee_core::UpdateUserRequestPolicyInput {
                profile_overrides: vec![UserProfileGrantOverrideSpec {
                    media_type: MediaType::Movie,
                    quality_profile_id: vip_pid,
                    effect: PermissionEffect::Grant,
                    auto_approve: Some(true),
                }],
                quota_override: QuotaOverrideSpec {
                    movie_limit: Some(0),
                    movie_window_days: None,
                    tv_limit: None,
                    tv_window_days: None,
                },
                plex_auto_request_movies: None,
                plex_auto_request_tv: None,
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("grant vip_user elevated policy");
    let (_vip_principal, vip_token) = runtime
        .auth
        .login_local("w6a_vip_user", "VipPass123!", None, None)
        .await
        .expect("login vip_user");
    let vip_sid = runtime
        .iam
        .session_id_for_token(&vip_token)
        .await
        .expect("session_id lookup")
        .expect("session exists");
    let ident_id = runtime
        .db
        .write_tx(|tx| {
            let uid = vip_user.id.to_string();
            Box::pin(async move {
                let now = chrono::Utc::now().fixed_offset();
                let row = marquee_db::entities::user_identities::ActiveModel {
                    user_id: Set(uid),
                    provider: Set("plex".to_string()),
                    provider_issuer: Set(String::new()),
                    provider_subject: Set("plex-vip-subj".to_string()),
                    metadata_json: Set(Some("{}".to_string())),
                    access_token_enc: Set(None),
                    token_updated_at: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>(marquee_domain::UserIdentityId::new(row.id))
            })
        })
        .await
        .expect("seed plex identity");

    let err = runtime
        .iam
        .revoke_session(vip_sid, None, Some(mgr.id), marquee_core::AuditContext::default())
        .await
        .expect_err("non-Admin revoking elevated user's session must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    let err = runtime
        .iam
        .revoke_user_identity_with_actor_permissions(
            vip_user.id,
            ident_id,
            Some(mgr.id),
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin revoking elevated user's identity must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 9. Cross-role auto_approve: None escalation via update_role("Helper") must be Forbidden.
    let helper_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "Wave6AHelper".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create Helper role");
    let _puppet = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "w6a_puppet".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("PuppetPass123!".to_string())),
                role_ids: vec![plain_inherit_role.id, helper_role.id],
                disabled: false,
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create puppet with PlainInherit + Helper");
    let err = runtime
        .iam
        .update_role(
            helper_role.id,
            marquee_core::SaveRoleInput {
                name: "Wave6AHelper".to_string(),
                description: None,
                permissions: vec![
                    "library.view".to_string(),
                    "requests.auto_approve".to_string(),
                ],
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("cross-role auto_approve:None activation via update_role must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 10. Non-Admin CANNOT rename a custom role onto a dangling settings.auth role reference.
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let val = json!({ "oidc": { "default_role": "DanglingIdpRole" } }).to_string();
                let mut am = marquee_db::entities::settings::ActiveModel {
                    key: Set(marquee_core::CONFIG_KEY_AUTH.to_string()),
                    ..Default::default()
                };
                am.value_text = Set(val);
                am.updated_at = Set(chrono::Utc::now().fixed_offset());
                am.update(tx).await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .expect("seed dangling settings.auth role");
    let err = runtime
        .iam
        .update_role(
            helper_role.id,
            marquee_core::SaveRoleInput {
                name: "DanglingIdpRole".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(mgr.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("renaming custom role onto dangling settings.auth ref must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));

    // 11. Caller without system.users gets 403 (not 404) when probing unknown session IDs.
    let err = runtime
        .iam
        .revoke_session(
            marquee_domain::SessionId::new_v4(),
            None,
            Some(vip_user.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("unknown session probe without system.users must be Forbidden");
    assert!(matches!(err, marquee_core::CoreError::Forbidden(_)));
}

#[tokio::test]
async fn pg_concurrent_revoke_invite_and_delete_user() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };

    let db = marquee_core::connect_migrate_and_bootstrap(&pg_url)
        .await
        .expect("connect, migrate, and bootstrap postgres");
    assert_eq!(db.engine(), marquee_db::DbEngine::Postgres);
    let key = std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests());
    let runtime = std::sync::Arc::new(marquee_core::AppRuntime::new(db.clone(), key));

    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let admin_role_id = runtime
        .iam
        .list_roles()
        .await
        .expect("list roles")
        .into_iter()
        .find(|r| r.name == "Admin" && r.is_system)
        .expect("Admin role")
        .id;
    let viewer_role_id = runtime
        .iam
        .list_roles()
        .await
        .expect("list roles")
        .into_iter()
        .find(|r| r.name == "Viewer")
        .expect("Viewer role")
        .id;

    let permanent_admin = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: format!("pg_inv_perm_{suffix}"),
                email: None,
                password: Some(secrecy::SecretString::from("PgInvPass123!".to_string())),
                role_ids: vec![admin_role_id],
                disabled: false,
            },
            None,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create permanent admin");
    let (perm_p, _) = runtime
        .auth
        .login_local(&format!("pg_inv_perm_{suffix}"), "PgInvPass123!", None, None)
        .await
        .expect("login permanent admin");

    for i in 0..5 {
        let victim = runtime
            .iam
            .create_user(
                marquee_core::CreateUserInput {
                    username: format!("pg_inv_vic_{suffix}_{i}"),
                    email: None,
                    password: Some(secrecy::SecretString::from("PgInvPass123!".to_string())),
                    role_ids: vec![admin_role_id],
                    disabled: false,
                },
                Some(permanent_admin.id),
                marquee_core::AuditContext::default(),
            )
            .await
            .expect("create victim");
        let (vic_p, _) = runtime
            .auth
            .login_local(&format!("pg_inv_vic_{suffix}_{i}"), "PgInvPass123!", None, None)
            .await
            .expect("login victim");
        let inv = runtime
            .invites
            .create_invite(
                &vic_p,
                marquee_core::CreateInviteInput {
                    label: Some(format!("race-{i}")),
                    role_id: Some(viewer_role_id),
                    allow_local: true,
                    allow_plex: false,
                    profile_overrides: vec![],
                    quota_override: marquee_domain::QuotaOverrideSpec::default(),
                    plex_auto_request_movies: false,
                    plex_auto_request_tv: false,
                    max_uses: Some(1),
                    expires_in_hours: Some(1),
                    target_plex_id: None,
                    target_plex_username: None,
                    target_plex_email: None,
                    email: None,
                    send_email: false,
                },
                marquee_core::AuditContext::default(),
            )
            .await
            .expect("create invite");

        let rt1 = runtime.clone();
        let perm_p1 = perm_p.clone();
        let t_revoke = tokio::spawn(async move {
            rt1.invites
                .revoke_invite(&perm_p1, inv.id, marquee_core::AuditContext::default())
                .await
        });
        let rt2 = runtime.clone();
        let perm_id = permanent_admin.id;
        let t_del = tokio::spawn(async move {
            rt2.iam
                .delete_user(victim.id, Some(perm_id), marquee_core::AuditContext::default())
                .await
        });
        let (r1, r2) = tokio::join!(t_revoke, t_del);
        let r1 = r1.unwrap();
        let r2 = r2.unwrap();
        assert!(r1.is_ok(), "revoke_invite must not deadlock or 500: {r1:?}");
        assert!(r2.is_ok(), "delete_user must not deadlock or 500: {r2:?}");
    }

    db.write_tx(|tx| {
        let uid = permanent_admin.id.to_string();
        Box::pin(async move {
            use sea_orm::EntityTrait;
            marquee_db::entities::users::Entity::delete_by_id(uid)
                .exec(tx)
                .await
                .map(|_| ())
        })
    })
    .await
    .expect("cleanup pg permanent admin");
}

#[tokio::test]
async fn wave7a_forward_auth_trusted_proxies_lockout_and_external_grant_privilege_guard() {
    let (runtime, _dir) = boot_runtime().await;
    let admin = runtime
        .auth
        .initial_setup(
            marquee_core::SetupRequest {
                username: "w7a_admin".into(),
                email: None,
                password: secrecy::SecretString::from("StrongPass123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup")
        .0;

    // 1. Forward-Auth without trusted_proxies (DB empty, env=false) MUST NOT count as a usable
    //    Admin login when disabling local_auth_enabled.
    let mut fa_only = marquee_core::AuthSettings {
        local_auth_enabled: false,
        ..Default::default()
    };
    fa_only.forward_auth.enabled = true;
    fa_only.forward_auth.auto_provision = true;
    fa_only.forward_auth.default_role = "Admin".to_string();

    let err = runtime
        .settings
        .update_auth_for_actor_context_with_proxy(
            marquee_core::UpdateAuthSettingsInput {
                settings: fa_only.clone(),
                oidc_client_secret: None,
            },
            Some(admin.user_id),
            Some(&admin.permissions),
            false,
        )
        .await
        .expect_err("forward-auth with empty trusted_proxies must not prevent local lockout");
    assert!(
        matches!(err, marquee_core::CoreError::Validation { .. }),
        "expected validation error, got {err:?}"
    );

    // 2. Once trusted_proxies is configured in DB GeneralSettings, the same auth update succeeds.
    let mut gen_with_proxy = runtime.settings.get_general().await.expect("get general");
    gen_with_proxy.trusted_proxies = vec!["127.0.0.1/32".to_string()];
    runtime
        .settings
        .update_general_preserving_branch_for_actor_with_proxy(
            gen_with_proxy.clone(),
            Some(admin.user_id),
            false,
        )
        .await
        .expect("set trusted_proxies");

    runtime
        .settings
        .update_auth_for_actor_context_with_proxy(
            marquee_core::UpdateAuthSettingsInput {
                settings: fa_only.clone(),
                oidc_client_secret: None,
            },
            Some(admin.user_id),
            Some(&admin.permissions),
            false,
        )
        .await
        .expect("forward-auth with configured trusted_proxies should succeed");

    // 3. Clearing trusted_proxies via GeneralSettings while Forward-Auth is the sole Admin login
    //    (and env fallback is false) MUST be rejected with Validation on `trusted_proxies`.
    let mut gen_empty = gen_with_proxy.clone();
    gen_empty.trusted_proxies.clear();
    let clear_err = runtime
        .settings
        .update_general_preserving_branch_for_actor_with_proxy(
            gen_empty.clone(),
            Some(admin.user_id),
            false,
        )
        .await
        .expect_err("clearing trusted_proxies while forward-auth is sole Admin login must fail");
    assert!(
        matches!(
            clear_err,
            marquee_core::CoreError::Validation {
                field: Some(ref f),
                ..
            } if f == "trusted_proxies"
        ),
        "expected validation on trusted_proxies, got {clear_err:?}"
    );

    // 4. With env_trusted_proxies = true, clearing DB trusted_proxies is allowed.
    runtime
        .settings
        .update_general_preserving_branch_for_actor_with_proxy(
            gen_empty,
            Some(admin.user_id),
            true,
        )
        .await
        .expect("env TRUSTED_PROXIES fallback allows clearing DB trusted_proxies");

    // Re-enable local + Plex auth for the ExternalAuthService UserPrivilegeGuard checks below.
    let mut plex_auth = marquee_core::AuthSettings::default();
    plex_auth.plex.enabled = true;
    runtime
        .settings
        .update_auth(marquee_core::UpdateAuthSettingsInput {
            settings: plex_auth,
            oidc_client_secret: None,
        })
        .await
        .expect("enable local + plex auth");

    // 5. ExternalAuthService UserPrivilegeGuard: non-Admin with system.settings + system.users
    //    but capped request quota cannot link/create/revoke a higher-request-privilege user/role.
    let manager_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "W7ADelegatedManager".into(),
                description: None,
                permissions: vec![
                    "system.settings".into(),
                    "system.users".into(),
                    "requests.create".into(),
                ],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create manager role");
    let vip_role = runtime
        .iam
        .create_role(
            marquee_core::SaveRoleInput {
                name: "W7AVipRequester".into(),
                description: None,
                permissions: vec!["requests.create".into()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create vip role");

    // Cap manager_role to 1 movie / 7d, give vip_role unlimited (0) quota.
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            manager_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![],
                quota: marquee_domain::QuotaOverrideSpec {
                    movie_limit: Some(1),
                    movie_window_days: Some(7),
                    tv_limit: Some(1),
                    tv_window_days: Some(7),
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set manager quota");
    runtime
        .requests
        .put_role_policy_for_actor(
            &admin,
            vip_role.id,
            marquee_core::UpdateRoleRequestPolicyInput {
                profile_grants: vec![],
                quota: marquee_domain::QuotaOverrideSpec {
                    movie_limit: Some(0),
                    movie_window_days: None,
                    tv_limit: Some(0),
                    tv_window_days: None,
                },
            },
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("set vip unlimited quota");

    let manager_user = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "w7a_manager".into(),
                email: None,
                password: None,
                role_ids: vec![manager_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create manager user");
    let vip_user = runtime
        .iam
        .create_user(
            marquee_core::CreateUserInput {
                username: "w7a_vip".into(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPass123!".to_string())),
                role_ids: vec![vip_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create vip user");

    // 5a. Non-Admin manager cannot link an external Plex ID to vip_user (higher request quota).
    let link_err = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-vip-takeover".into(),
                external_username: "attacker".into(),
                external_email: None,
                mode: "link".into(),
                marquee_user_id: Some(vip_user.id.to_string()),
                role: None,
            },
            Some(manager_user.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin must not link external identity to higher-request-privilege user");
    assert!(
        matches!(link_err, marquee_core::CoreError::Forbidden(_)),
        "expected Forbidden on link, got {link_err:?}"
    );

    // 5b. Non-Admin manager cannot create an external user with vip_role (unlimited quota).
    let create_err = runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-vip-create".into(),
                external_username: "attacker2".into(),
                external_email: None,
                mode: "create".into(),
                marquee_user_id: None,
                role: Some(vip_role.name.clone()),
            },
            Some(manager_user.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin must not create external user with higher-request-privilege role");
    assert!(
        matches!(create_err, marquee_core::CoreError::Forbidden(_)),
        "expected Forbidden on create, got {create_err:?}"
    );

    // 5c. Admin links Plex ID to vip_user -> succeeds; non-Admin manager cannot revoke it.
    runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-vip-legit".into(),
                external_username: "vip_plex".into(),
                external_email: None,
                mode: "link".into(),
                marquee_user_id: Some(vip_user.id.to_string()),
                role: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("admin link vip_user");

    let revoke_err = runtime
        .external_auth
        .revoke_external_user_access(
            "plex",
            "plex-vip-legit",
            Some(manager_user.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin must not revoke identity of higher-request-privilege user");
    assert!(
        matches!(revoke_err, marquee_core::CoreError::Forbidden(_)),
        "expected Forbidden on revoke, got {revoke_err:?}"
    );

    // 5d. Self-lockout protection: manager_user has no local password, only a linked Plex identity;
    //     revoking their own sole usable login identity must fail with 409 Conflict.
    runtime
        .external_auth
        .grant_external_user_access(
            "plex",
            marquee_core::GrantExternalUserInput {
                external_id: "plex-mgr-sole".into(),
                external_username: "mgr_plex".into(),
                external_email: None,
                mode: "link".into(),
                marquee_user_id: Some(manager_user.id.to_string()),
                role: None,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("admin link manager_user sole plex identity");

    let self_lockout_err = runtime
        .external_auth
        .revoke_external_user_access(
            "plex",
            "plex-mgr-sole",
            Some(manager_user.id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("revoking own sole usable login identity must fail with Conflict");
    assert!(
        matches!(self_lockout_err, marquee_core::CoreError::Conflict(_)),
        "expected Conflict on self-lockout, got {self_lockout_err:?}"
    );
}

#[tokio::test]
async fn wave_7b_lockout_sessions_iam_and_api_key_hardening() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use async_trait::async_trait;
    use chrono::{Duration, Utc};
    use marquee_core::{
        AuthPrincipal, CoreError, CreateUserInput, IamLifecycleHook, SaveRoleInput,
        UpdateAuthSettingsInput, UserPrivilegeGuard,
    };
    use marquee_db::entities::{sessions, settings, user_identities, user_roles};
    use marquee_domain::{UserIdentityId, permissions::ROLE_ADMIN};
    use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set};

    struct DenyPostPruneGuard;
    #[async_trait]
    impl UserPrivilegeGuard for DenyPostPruneGuard {
        async fn ensure_actor_can_manage_target_user_tx(
            &self,
            tx: &DatabaseTransaction,
            _live_actor: &AuthPrincipal,
            target_principal: &AuthPrincipal,
        ) -> Result<(), CoreError> {
            let role_count = user_roles::Entity::find()
                .filter(user_roles::Column::UserId.eq(target_principal.user_id.to_string()))
                .all(tx)
                .await?
                .len();
            // Reject once the synced OIDC role is pruned (simulated stricter post-pruning check).
            if role_count == 1 && target_principal.username == "target_prune" {
                return Err(CoreError::Forbidden(
                    "post-pruning privilege guard rejected".into(),
                ));
            }
            Ok(())
        }
    }

    struct CountingIamHook(Arc<AtomicUsize>);
    #[async_trait]
    impl IamLifecycleHook for CountingIamHook {
        async fn after_user_updated_tx(
            &self,
            _tx: &DatabaseTransaction,
            _user_id: marquee_domain::UserId,
            _disabled: bool,
        ) -> Result<(), CoreError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let (runtime, _dir) = boot_runtime().await;
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    // 1. Forward-Auth lockout policy requires trusted proxies (DB or env), and corrupt JSON fails closed.
    let mut auth_cfg = runtime.settings.get_auth().await.unwrap().settings;
    auth_cfg.local_auth_enabled = false;
    auth_cfg.forward_auth.enabled = true;
    auth_cfg.forward_auth.preset = "authelia".to_string();
    auth_cfg.forward_auth.auto_provision = true;
    auth_cfg.forward_auth.default_role = ROLE_ADMIN.to_string();
    let err_no_proxy = runtime
        .settings
        .update_auth_for_actor_context_with_proxy(
            UpdateAuthSettingsInput {
                settings: auth_cfg.clone(),
                oidc_client_secret: None,
            },
            Some(admin.user_id),
            Some(&admin.permissions),
            false,
        )
        .await
        .expect_err("forward-auth without trusted_proxies must not count as usable admin login");
    assert!(matches!(err_no_proxy, CoreError::Validation { .. }));

    let _ok_with_env_proxy = runtime
        .settings
        .update_auth_for_actor_context_with_proxy(
            UpdateAuthSettingsInput {
                settings: auth_cfg.clone(),
                oidc_client_secret: None,
            },
            Some(admin.user_id),
            Some(&admin.permissions),
            true,
        )
        .await
        .expect("forward-auth with env trusted_proxies succeeds");

    // Restore local auth for remaining checks, then verify corrupt settings.auth fails closed.
    auth_cfg.local_auth_enabled = true;
    auth_cfg.forward_auth.enabled = false;
    auth_cfg.oidc.enabled = true;
    auth_cfg.oidc.issuer_url = "https://idp.example.com".to_string();
    auth_cfg.oidc.client_id = "marquee".to_string();
    runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .expect("restore local auth + enable oidc");

    // 2. Non-Admin with `system.users` cannot list a system Admin's sessions.
    let mgr_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "SessionInspector".to_string(),
                description: None,
                permissions: vec!["system.users".to_string(), "library.view".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create mgr role");
    let mgr_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "mgr_sessions".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ManagerPass123!".to_string())),
                role_ids: vec![mgr_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create mgr user");
    let (mgr_principal, _) = runtime
        .auth
        .login_local("mgr_sessions", "ManagerPass123!", None, None)
        .await
        .expect("mgr login");
    let inspect_err = runtime
        .iam
        .list_user_sessions_for_actor(admin.user_id, &mgr_principal)
        .await
        .expect_err("non-Admin must not inspect system Admin sessions");
    assert!(matches!(inspect_err, CoreError::Forbidden(_)));

    // 3. `revoke_user_identity_with_actor_context`: post-pruning guard, self-prune block, hook call.
    let extra_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "OidcSyncedRole".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create oidc role");
    let viewer_role = runtime
        .iam
        .list_roles()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name != ROLE_ADMIN && r.name != "SessionInspector" && r.name != "OidcSyncedRole")
        .expect("viewer/user role");
    let target_prune = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "target_prune".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("TargetPass123!".to_string())),
                role_ids: vec![viewer_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create target_prune");
    let hook_hits = Arc::new(AtomicUsize::new(0));
    let guarded_iam = runtime
        .iam
        .clone()
        .with_user_privilege_guard(Arc::new(DenyPostPruneGuard))
        .with_iam_lifecycle_hook(Arc::new(CountingIamHook(hook_hits.clone())));
    let now = Utc::now().fixed_offset();
    let target_uid_str = target_prune.id.to_string();
    let extra_role_id = extra_role.id.as_i64();
    let oidc_ident_id = runtime
        .db
        .write_tx(|tx| {
            let target_uid_str = target_uid_str.clone();
            Box::pin(async move {
                let oidc_ident = user_identities::ActiveModel {
                    user_id: Set(target_uid_str.clone()),
                    provider: Set("oidc".to_string()),
                    provider_issuer: Set("https://idp.example.com".to_string()),
                    provider_subject: Set("oidc-sub-prune".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                user_roles::ActiveModel {
                    user_id: Set(target_uid_str),
                    role_id: Set(extra_role_id),
                    source: Set("oidc".to_string()),
                }
                .insert(tx)
                .await?;
                Ok::<i64, sea_orm::DbErr>(oidc_ident.id)
            })
        })
        .await
        .expect("insert oidc identity and role");

    // 3a. Non-Admin self-revocation pruning own synced roles -> Forbidden.
    let target_principal = AuthPrincipal {
        user_id: target_prune.id,
        username: target_prune.username.clone(),
        email: None,
        roles: vec![viewer_role.name.clone()],
        permissions: mgr_principal.permissions.clone(),
        auth_method: marquee_core::AuthMethod::Session,
        api_key_id: None,
        session_token_hash: None,
        session_provider: Some("local".to_string()),
        session_subject: None,
        credential_expires_at: None,
        auth_epoch: 0,
    };
    let self_prune_err = guarded_iam
        .revoke_user_identity_with_actor_context(
            target_prune.id,
            UserIdentityId::new(oidc_ident_id),
            Some(target_principal.user_id),
            Some(&target_principal.permissions),
            false,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("non-Admin self-revoke that prunes synced roles must be Forbidden");
    assert!(matches!(self_prune_err, CoreError::Forbidden(_)));

    // 3b. Non-Admin manager triggers post-pruning UserPrivilegeGuard -> Forbidden.
    let guard_err = guarded_iam
        .revoke_user_identity_with_actor_context(
            target_prune.id,
            UserIdentityId::new(oidc_ident_id),
            Some(mgr_user.id),
            Some(&mgr_principal.permissions),
            false,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("post-pruning guard must reject");
    assert!(matches!(guard_err, CoreError::Forbidden(_)));

    // 3c. Admin succeeds and invokes IamLifecycleHook::after_user_updated_tx.
    guarded_iam
        .revoke_user_identity_with_actor_context(
            target_prune.id,
            UserIdentityId::new(oidc_ident_id),
            Some(admin.user_id),
            Some(&admin.permissions),
            false,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("admin revoke identity succeeds");
    assert_eq!(hook_hits.load(Ordering::SeqCst), 1);

    // 4. `change_password` must not preserve an already-expired `current_session_token`.
    let (_, exp_token) = runtime
        .auth
        .login_local("target_prune", "TargetPass123!", None, None)
        .await
        .expect("target login");
    let target_uid_for_sess = target_prune.id.to_string();
    let exp_sid = runtime
        .db
        .write_tx(|tx| {
            let target_uid_for_sess = target_uid_for_sess.clone();
            Box::pin(async move {
                let mut sess_model: sessions::ActiveModel = sessions::Entity::find()
                    .filter(sessions::Column::UserId.eq(&target_uid_for_sess))
                    .one(tx)
                    .await?
                    .unwrap()
                    .into();
                let sid = sess_model.id.clone().unwrap();
                sess_model.expires_at = Set((Utc::now() - Duration::minutes(5)).fixed_offset());
                sess_model.update(tx).await?;
                Ok::<String, sea_orm::DbErr>(sid)
            })
        })
        .await
        .unwrap();
    runtime
        .auth
        .change_password(
            target_prune.id,
            Some("TargetPass123!"),
            "NewTargetPass456!",
            Some(&exp_token),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("change password with expired token succeeds");
    let still_exists = sessions::Entity::find_by_id(&exp_sid)
        .one(runtime.db.read().conn())
        .await
        .unwrap();
    assert!(still_exists.is_none(), "expired session must not be kept alive");

    // 4b. Rotating password change with an expired `current_session_token` must fail Unauthorized.
    let (_, exp_rot_token) = runtime
        .auth
        .login_local("target_prune", "NewTargetPass456!", None, None)
        .await
        .expect("target login for rotate");
    let target_uid_rot = target_prune.id.to_string();
    runtime
        .db
        .write_tx(|tx| {
            let target_uid_rot = target_uid_rot.clone();
            Box::pin(async move {
                let mut sess_model: sessions::ActiveModel = sessions::Entity::find()
                    .filter(sessions::Column::UserId.eq(&target_uid_rot))
                    .one(tx)
                    .await?
                    .unwrap()
                    .into();
                sess_model.expires_at = Set((Utc::now() - Duration::minutes(5)).fixed_offset());
                sess_model.update(tx).await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    let rot_err = runtime
        .auth
        .change_password_and_rotate(
            target_prune.id,
            Some("NewTargetPass456!"),
            "FinalTargetPass789!",
            Some(&exp_rot_token),
            Some(1),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("rotate with expired session must fail Unauthorized");
    assert!(
        matches!(rot_err, CoreError::Unauthorized(_)),
        "expected Unauthorized, got {rot_err:?}"
    );

    // 5. API key expiry > 3650 days rejected on both create and update.
    let too_far = Utc::now() + Duration::days(3651);
    let create_err = runtime
        .auth
        .create_api_key_with_options(
            admin.user_id,
            "too-far",
            None,
            Some(too_far),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("create with +3651d expiry must fail");
    assert!(matches!(create_err, CoreError::Validation { .. }));

    let (created_key, _) = runtime
        .auth
        .create_api_key_with_options(
            admin.user_id,
            "ok-key",
            None,
            Some(Utc::now() + Duration::days(30)),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create valid key");
    let update_err = runtime
        .auth
        .update_api_key_with_audit(
            admin.user_id,
            created_key.id,
            None,
            None,
            Some(Some(too_far)),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("update with +3651d expiry must fail");
    assert!(matches!(update_err, CoreError::Validation { .. }));

    // 6. Corrupt `settings.auth` JSON fails closed (`CoreError::Internal`) in lockout policy loader.
    let target_uid_for_ident = target_prune.id.to_string();
    let corrupt_ident_id = runtime
        .db
        .write_tx(|tx| {
            let target_uid_for_ident = target_uid_for_ident.clone();
            Box::pin(async move {
                let mut auth_row: settings::ActiveModel =
                    settings::Entity::find_by_id("settings.auth")
                        .one(tx)
                        .await?
                        .unwrap()
                        .into();
                auth_row.value_text = Set("{not-json".to_string());
                auth_row.update(tx).await?;
                let ident = user_identities::ActiveModel {
                    user_id: Set(target_uid_for_ident),
                    provider: Set("oidc".to_string()),
                    provider_issuer: Set("https://idp.example.com".to_string()),
                    provider_subject: Set("oidc-sub-corrupt".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<i64, sea_orm::DbErr>(ident.id)
            })
        })
        .await
        .unwrap();
    runtime.config_store.invalidate_key("settings.auth").await;
    let corrupt_err = runtime
        .iam
        .revoke_user_identity_with_actor_context(
            target_prune.id,
            UserIdentityId::new(corrupt_ident_id),
            Some(admin.user_id),
            Some(&admin.permissions),
            false,
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("corrupt settings.auth must fail closed");
    assert!(
        matches!(corrupt_err, CoreError::Internal(_)),
        "expected Internal on corrupt settings.auth, got {corrupt_err:?}"
    );
}

#[tokio::test]
async fn wave_7c_auth_reconciliation_general_live_actor_and_oidc_checks() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use async_trait::async_trait;
    use chrono::{Duration, Utc};
    use marquee_core::{
        CoreError, CreateUserInput, GeneralSettings, IamLifecycleHook, SaveRoleInput,
        UpdateAuthSettingsInput,
    };
    use marquee_db::entities::{sessions, user_roles};
    use marquee_domain::{SessionId, permissions::ROLE_ADMIN};
    use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set};

    struct CountingHook(Arc<AtomicUsize>);
    #[async_trait]
    impl IamLifecycleHook for CountingHook {
        async fn after_user_updated_tx(
            &self,
            _tx: &DatabaseTransaction,
            _user_id: marquee_domain::UserId,
            _disabled: bool,
        ) -> Result<(), CoreError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let (runtime, _dir) = boot_runtime().await;
    let hook_hits = Arc::new(AtomicUsize::new(0));
    let settings_svc = runtime
        .settings
        .clone()
        .with_iam_lifecycle_hook(Arc::new(CountingHook(hook_hits.clone())));
    let (admin, _) = runtime
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPassword123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("initial setup");

    let custom_role = runtime
        .iam
        .create_role(
            SaveRoleInput {
                name: "SyncedCustom".to_string(),
                description: None,
                permissions: vec!["library.view".to_string()],
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create custom role");
    let viewer_role = runtime
        .iam
        .list_roles()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "Viewer" || (r.name != ROLE_ADMIN && r.name != "SyncedCustom"))
        .expect("viewer role");
    let oidc_user = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "oidc_alice".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("AlicePass123!".to_string())),
                role_ids: vec![viewer_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect("create oidc_alice");

    // 1. Enable OIDC, Plex, Jellyfin, and Forward-Auth with group mappings.
    let mut cfg = settings_svc.get_auth().await.unwrap().settings;
    cfg.oidc.enabled = true;
    cfg.oidc.issuer_url = "https://idp.example.com/a".to_string();
    cfg.oidc.client_id = "marquee".to_string();
    cfg.oidc.group_claim = "groups".to_string();
    cfg.oidc.group_role_map
        .insert("grp-custom".to_string(), "SyncedCustom".to_string());
    cfg.oidc.default_role = viewer_role.name.clone();
    cfg.plex.enabled = true;
    cfg.plex.require_server_access = true;
    cfg.plex.allowed_machine_ids = vec!["m1".to_string(), "m2".to_string()];
    cfg.plex.default_role = viewer_role.name.clone();
    cfg.jellyfin.enabled = true;
    cfg.jellyfin.server_url = "https://jf.example.com".to_string();
    cfg.jellyfin.default_role = viewer_role.name.clone();
    settings_svc
        .update_auth_for_actor_context_with_proxy(
            UpdateAuthSettingsInput {
                settings: cfg.clone(),
                oidc_client_secret: Some(secrecy::SecretString::from("secret-1".to_string())),
            },
            Some(admin.user_id),
            Some(&admin.permissions),
            false,
        )
        .await
        .expect("enable providers");

    // Seed provider sessions and an OIDC-synced role (removing viewer_role so alice only holds oidc role).
    let now = Utc::now().fixed_offset();
    let exp = (Utc::now() + Duration::days(1)).fixed_offset();
    let alice_uid_str = oidc_user.id.to_string();
    let custom_rid = custom_role.id.as_i64();
    let viewer_rid = viewer_role.id.as_i64();
    runtime
        .db
        .write_tx(|tx| {
            let alice_uid_str = alice_uid_str.clone();
            Box::pin(async move {
                user_roles::Entity::delete_many()
                    .filter(user_roles::Column::UserId.eq(&alice_uid_str))
                    .filter(user_roles::Column::RoleId.eq(viewer_rid))
                    .exec(tx)
                    .await?;
                user_roles::ActiveModel {
                    user_id: Set(alice_uid_str.clone()),
                    role_id: Set(custom_rid),
                    source: Set("oidc".to_string()),
                }
                .insert(tx)
                .await?;
                for prov in ["oidc", "plex", "jellyfin"] {
                    sessions::ActiveModel {
                        id: Set(SessionId::new_v4().to_string()),
                        user_id: Set(alice_uid_str.clone()),
                        token_hash: Set(format!("hash-{prov}")),
                        auth_provider: Set(Some(prov.to_string())),
                        expires_at: Set(exp),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    // 2. Narrow OIDC (change issuer path -> requires new secret), tighten Plex, change Jellyfin URL.
    let mut next_cfg = cfg.clone();
    next_cfg.oidc.issuer_url = "https://idp.example.com/b".to_string();
    next_cfg.oidc.group_role_map.clear();
    next_cfg.plex.allowed_machine_ids = vec!["m1".to_string()];
    next_cfg.jellyfin.server_url = "https://jf2.example.com".to_string();
    let path_err = settings_svc
        .update_auth_for_actor_context_with_proxy(
            UpdateAuthSettingsInput {
                settings: next_cfg.clone(),
                oidc_client_secret: None,
            },
            Some(admin.user_id),
            Some(&admin.permissions),
            false,
        )
        .await
        .expect_err("changing oidc issuer path without new secret must fail");
    assert!(matches!(path_err, CoreError::Validation { .. }));

    let (_, revoked) = settings_svc
        .update_auth_for_actor_context_with_proxy(
            UpdateAuthSettingsInput {
                settings: next_cfg,
                oidc_client_secret: Some(secrecy::SecretString::from("secret-2".to_string())),
            },
            Some(admin.user_id),
            Some(&admin.permissions),
            false,
        )
        .await
        .expect("update providers with new secret");
    assert!(revoked, "provider change must report sessions_revoked=true");
    assert_eq!(hook_hits.load(Ordering::SeqCst), 1);

    let remaining_sessions = sessions::Entity::find()
        .filter(sessions::Column::UserId.eq(&alice_uid_str))
        .all(runtime.db.read().conn())
        .await
        .unwrap();
    assert!(remaining_sessions.is_empty(), "oidc/plex/jellyfin sessions must be revoked");

    let alice_roles = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.eq(&alice_uid_str))
        .all(runtime.db.read().conn())
        .await
        .unwrap();
    assert_eq!(alice_roles.len(), 1);
    assert_eq!(alice_roles[0].source, "manual");
    assert_eq!(alice_roles[0].role_id, viewer_rid);

    // 3. `settings/general`: live actor check blocks non-session security-field changes inside tx.
    let g = GeneralSettings {
        public_url: "https://marquee.example.com".to_string(),
        ..Default::default()
    };
    let api_key_err = settings_svc
        .update_general_preserving_branch_for_actor_context_with_proxy(
            g.clone(),
            Some(admin.user_id),
            Some(&admin.permissions),
            false, // non-session API key
            true,
            false,
        )
        .await
        .expect_err("non-session caller cannot change public_url");
    assert!(matches!(api_key_err, CoreError::Forbidden(_)));

    let session_ok = settings_svc
        .update_general_preserving_branch_for_actor_context_with_proxy(
            g,
            Some(admin.user_id),
            Some(&admin.permissions),
            true,
            false,
            false,
        )
        .await
        .expect("admin session can change public_url");
    assert_eq!(session_ok.public_url, "https://marquee.example.com");

    // 4. `grants.rs` reads `jellyfin.server_url` inside tx cleanly (empty server_url fails Validation).
    let mut empty_jf = settings_svc.get_auth().await.unwrap().settings;
    empty_jf.jellyfin.enabled = false;
    empty_jf.jellyfin.server_url.clear();
    settings_svc
        .update_auth(UpdateAuthSettingsInput {
            settings: empty_jf,
            oidc_client_secret: None,
        })
        .await
        .unwrap();
    let grant_err = runtime
        .external_auth
        .grant_external_user_access(
            "jellyfin",
            marquee_core::GrantExternalUserInput {
                external_id: "jf-1".into(),
                external_username: "jfuser".into(),
                external_email: None,
                mode: "create".into(),
                marquee_user_id: None,
                role: Some(viewer_role.name.clone()),
            },
            Some(admin.user_id),
            marquee_core::AuditContext::default(),
        )
        .await
        .expect_err("jellyfin grant without server_url must fail validation");
    assert!(matches!(grant_err, CoreError::Validation { .. }));
}

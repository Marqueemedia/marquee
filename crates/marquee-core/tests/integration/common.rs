use std::sync::Arc;

use marquee_core::{AppRuntime, SecretKey, connect_migrate_and_bootstrap};
use marquee_domain::naming::MediaManagementConfig;
use marquee_integrations::HttpClientFactory;
use tempfile::TempDir;

pub async fn test_runtime(db_name: &str) -> (TempDir, Arc<AppRuntime>) {
    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join(db_name);
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = connect_migrate_and_bootstrap(&url)
        .await
        .expect("connect and bootstrap");
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    (dir, Arc::new(AppRuntime::new(db, key)))
}

pub async fn test_runtime_without_ffprobe(
    db_name: &str,
    use_hardlinks: bool,
) -> (TempDir, Arc<AppRuntime>) {
    let (dir, rt) = test_runtime(db_name).await;
    let mut cfg = MediaManagementConfig::preset_trash();
    cfg.use_ffprobe = false;
    cfg.use_hardlinks = use_hardlinks;
    rt.importer
        .update_media_management_config(cfg)
        .await
        .expect("configure media management");
    (dir, rt)
}

pub async fn boot_runtime_with_data_dir(db_name: &str) -> (AppRuntime, TempDir) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join(db_name);
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = connect_migrate_and_bootstrap(&url)
        .await
        .expect("connect_migrate_and_bootstrap");
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let http = HttpClientFactory::new_default();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create test data_dir");
    let runtime = AppRuntime::with_options(
        db,
        key.clone(),
        key.source,
        http,
        data_dir,
    );
    let mut cfg = MediaManagementConfig::preset_trash();
    cfg.use_ffprobe = false;
    runtime
        .importer
        .update_media_management_config(cfg)
        .await
        .expect("disable ffprobe");
    (runtime, dir)
}

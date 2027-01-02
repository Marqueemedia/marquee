//! Live Sonarr (v3/v4) and Radarr (v3/v4/v5) migration service and ephemeral credential vault.
//!
//! Owns `ArrMigrationService`, `JOB_ARR_MIGRATION`, public request/preview/report DTOs, and the
//! instance-owned `EphemeralArrCredentials` store with RAII cleanup. Delegates read-only
//! inspection to `arr_migration::preview`, DB rule commits to `arr_migration::commit_rules`,
//! chunked catalog commits to `arr_migration::commit_catalog`, and job execution to `execute`.
//! Invariants: Core Kernel module (zero sidecar imports); source API keys live strictly in memory
//! and are never written to `jobs.payload_json`, `jobs.result_json`, or logs.

mod commit_catalog;
mod commit_phase2;
mod commit_rules;
mod execute;
mod preview;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
use uuid::Uuid;

use marquee_db::DbPools;
use marquee_db::entities::{libraries, root_folders};
use marquee_domain::{JobId, LibraryId, QueueClass, RootFolderId, UserId};
use marquee_integrations::arr_import::{
    ArrImportClient, ArrRootFolder, ArrSourceKind, ArrSystemStatus, SourceKindMismatchError,
};
pub use marquee_integrations::arr_import::ArrHistoryWindow;
use marquee_integrations::http::{HttpClientFactory, redact_url_secrets};
use marquee_integrations::resilience::HttpResilience;

use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::hooks::ImportListMigrationHook;
use crate::jobs::{EnqueueJobRequest, JobEngine};
use crate::libraries::validation::{
    check_root_folder_lexical_overlap_sync, ensure_no_root_folder_overlap_async,
    load_configured_recycle_bin_path, validate_root_folder_path_async,
};
use crate::media_fs::ensure_recycle_bin_disjoint_from_root_async;
use crate::quality::QualityService;
use crate::settings::SettingsService;

pub use self::execute::ArrMigrationJobHandler;

pub const JOB_ARR_MIGRATION: &str = "arr_migration";
const MAX_ACTIVE_EPHEMERAL_CREDS: usize = 8;
const EPHEMERAL_CRED_TTL: Duration = Duration::from_secs(30 * 60);
pub const MAX_ROOT_MAPPINGS: usize = 64;

pub(super) fn truncate_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        raw.to_string()
    } else {
        raw.chars().take(max_chars).collect()
    }
}

pub(super) fn truncate_opt(raw: Option<String>, max_chars: usize) -> Option<String> {
    raw.map(|s| {
        let t = s.trim();
        truncate_chars(t, max_chars)
    })
    .filter(|s| !s.is_empty())
}

pub(super) fn map_arr_client_error(err: anyhow::Error) -> CoreError {
    if let Some(mismatch) = err.downcast_ref::<SourceKindMismatchError>() {
        CoreError::validation(mismatch.to_string(), Some("source_kind"))
    } else {
        CoreError::External(err.to_string())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrConflictPolicy {
    #[default]
    ReuseIdentical,
    PrefixWithSource,
    Skip,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrCutoverMode {
    #[default]
    Normal,
    ImportUnmonitored,
    EnableReadOnlyMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArrMigrationScope {
    pub import_catalog_and_files: bool,
    pub import_quality_and_cfs: bool,
    pub import_delay_and_release_profiles: bool,
    pub import_exclusions_and_blocklist: bool,
    pub import_remote_path_mappings: bool,
    pub import_naming_and_management: bool,
    pub enqueue_metadata_refresh: bool,
    pub import_download_clients: bool,
    pub import_indexers: bool,
    pub import_media_servers: bool,
    pub import_notifications: bool,
    pub import_import_lists: bool,
    pub history_window: ArrHistoryWindow,
}

impl Default for ArrMigrationScope {
    fn default() -> Self {
        Self {
            import_catalog_and_files: true,
            import_quality_and_cfs: true,
            import_delay_and_release_profiles: true,
            import_exclusions_and_blocklist: true,
            import_remote_path_mappings: true,
            import_naming_and_management: true,
            enqueue_metadata_refresh: true,
            import_download_clients: false,
            import_indexers: false,
            import_media_servers: false,
            import_notifications: false,
            import_import_lists: false,
            history_window: ArrHistoryWindow::None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArrRootFolderMappingInput {
    pub source_root_path: String,
    pub library_id: LibraryId,
    pub target_root_folder_id: Option<RootFolderId>,
    pub create_target_root_path: Option<String>,
    pub path_prefix_from: Option<String>,
    pub path_prefix_to: Option<String>,
    pub version_label: Option<String>,
}

pub struct ArrInspectRequest {
    pub source_kind: Option<ArrSourceKind>,
    pub base_url: String,
    pub api_key: SecretString,
    pub allow_insecure_tls: bool,
}

impl std::fmt::Debug for ArrInspectRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArrInspectRequest")
            .field("source_kind", &self.source_kind)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArrPhase2InfraCounts {
    pub download_clients: u64,
    pub indexers: u64,
    pub prowlarr_indexers: u64,
    #[serde(default)]
    pub media_servers: u64,
    pub notifications: u64,
    pub import_lists: u64,
}

/// Post-migration checklist item for an entity created disabled because `*arr` returned masked
/// (`********`) or missing required credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArrCredentialNeededItem {
    pub category: String,
    pub entity_id: String,
    pub name: String,
    pub provider: String,
    pub missing_fields: Vec<String>,
    pub settings_route: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArrInspectResponse {
    pub source_kind: ArrSourceKind,
    pub status: ArrSystemStatus,
    pub root_folders: Vec<ArrRootFolder>,
    pub tags_count: u64,
    pub quality_definitions_count: u64,
    pub custom_formats_count: u64,
    pub quality_profiles_count: u64,
    pub delay_profiles_count: u64,
    pub release_profiles_count: u64,
    pub remote_path_mappings_count: u64,
    pub movies_count: u64,
    pub movie_files_count: u64,
    pub series_count: u64,
    pub episode_files_count: u64,
    pub collections_count: u64,
    pub exclusions_count: u64,
    pub blocklist_total: u64,
    pub phase2_infra: ArrPhase2InfraCounts,
    pub warnings: Vec<String>,
}

pub struct ArrMigrationPlanRequest {
    pub source_kind: Option<ArrSourceKind>,
    pub base_url: String,
    pub api_key: SecretString,
    pub allow_insecure_tls: bool,
    pub root_mappings: Vec<ArrRootFolderMappingInput>,
    pub conflict_policy: ArrConflictPolicy,
    pub cutover_mode: ArrCutoverMode,
    pub scope: ArrMigrationScope,
}

impl std::fmt::Debug for ArrMigrationPlanRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArrMigrationPlanRequest")
            .field("source_kind", &self.source_kind)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("root_mappings", &self.root_mappings.len())
            .field("conflict_policy", &self.conflict_policy)
            .field("cutover_mode", &self.cutover_mode)
            .finish()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArrMigrationEntityDiff {
    pub to_create: u64,
    pub to_merge_or_reuse: u64,
    pub to_rename: u64,
    pub to_skip: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArrMigrationPreview {
    pub source_kind: ArrSourceKind,
    pub status: ArrSystemStatus,
    pub tags: ArrMigrationEntityDiff,
    pub custom_formats: ArrMigrationEntityDiff,
    pub quality_profiles: ArrMigrationEntityDiff,
    pub delay_profiles: ArrMigrationEntityDiff,
    pub release_profiles: ArrMigrationEntityDiff,
    pub remote_path_mappings: ArrMigrationEntityDiff,
    pub collections: ArrMigrationEntityDiff,
    pub media_items: ArrMigrationEntityDiff,
    pub version_targets: ArrMigrationEntityDiff,
    pub media_files: ArrMigrationEntityDiff,
    pub exclusions: ArrMigrationEntityDiff,
    pub blocklist: ArrMigrationEntityDiff,
    pub download_clients: ArrMigrationEntityDiff,
    pub indexers: ArrMigrationEntityDiff,
    pub media_servers: ArrMigrationEntityDiff,
    pub notifications: ArrMigrationEntityDiff,
    pub import_lists: ArrMigrationEntityDiff,
    pub history: ArrMigrationEntityDiff,
    pub phase2_infra: ArrPhase2InfraCounts,
    pub root_mapping_issues: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArrMigrationStartResponse {
    pub job_id: JobId,
    pub source_kind: ArrSourceKind,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArrMigrationReport {
    pub source_kind: String,
    pub instance_name: Option<String>,
    pub version: String,
    pub tags: ArrMigrationEntityDiff,
    pub custom_formats: ArrMigrationEntityDiff,
    pub quality_profiles: ArrMigrationEntityDiff,
    pub delay_profiles: ArrMigrationEntityDiff,
    pub release_profiles: ArrMigrationEntityDiff,
    pub remote_path_mappings: ArrMigrationEntityDiff,
    pub collections: ArrMigrationEntityDiff,
    pub media_items: ArrMigrationEntityDiff,
    pub version_targets: ArrMigrationEntityDiff,
    pub media_files: ArrMigrationEntityDiff,
    pub exclusions: ArrMigrationEntityDiff,
    pub blocklist: ArrMigrationEntityDiff,
    #[serde(default)]
    pub download_clients: ArrMigrationEntityDiff,
    #[serde(default)]
    pub indexers: ArrMigrationEntityDiff,
    #[serde(default)]
    pub media_servers: ArrMigrationEntityDiff,
    #[serde(default)]
    pub notifications: ArrMigrationEntityDiff,
    #[serde(default)]
    pub import_lists: ArrMigrationEntityDiff,
    #[serde(default)]
    pub history: ArrMigrationEntityDiff,
    // Named `credentials_needed` (not `secrets_needed`) so JobEngine's secret key redactor preserves the checklist.
    #[serde(default)]
    pub credentials_needed: Vec<ArrCredentialNeededItem>,
    pub metadata_refresh_jobs_enqueued: u64,
    pub read_only_mode_enabled: bool,
    pub warnings: Vec<String>,
}

pub(super) struct EphemeralArrCredentials {
    pub(super) base_url: String,
    pub(super) api_key: SecretString,
    pub(super) allow_insecure_tls: bool,
    pub(super) inserted_at: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ArrMigrationJobPayload {
    pub(super) cred_id: String,
    pub(super) source_kind: ArrSourceKind,
    pub(super) redacted_base_url: String,
    pub(super) root_mappings: Vec<ArrRootFolderMappingInput>,
    pub(super) conflict_policy: ArrConflictPolicy,
    pub(super) cutover_mode: ArrCutoverMode,
    pub(super) scope: ArrMigrationScope,
}

/// RAII guard guaranteeing ephemeral credentials are evicted on normal exit, error, or panic.
pub(super) struct EphemeralCredGuard {
    store: Arc<Mutex<HashMap<String, EphemeralArrCredentials>>>,
    cred_id: String,
}

impl Drop for EphemeralCredGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.store.try_lock() {
            map.remove(&self.cred_id);
        } else {
            let store = self.store.clone();
            let id = std::mem::take(&mut self.cred_id);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    store.lock().await.remove(&id);
                });
            }
        }
    }
}

#[derive(Clone)]
pub struct ArrMigrationService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) http: HttpClientFactory,
    pub(super) resilience: HttpResilience,
    pub(super) quality: QualityService,
    pub(super) settings: SettingsService,
    pub(super) config_store: ConfigStore,
    pub(super) jobs: JobEngine,
    pub(super) data_dir: PathBuf,
    pub(super) import_list_hook: Option<Arc<dyn ImportListMigrationHook>>,
    pub(super) creds: Arc<Mutex<HashMap<String, EphemeralArrCredentials>>>,
}

impl ArrMigrationService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        http: HttpClientFactory,
        resilience: HttpResilience,
        quality: QualityService,
        settings: SettingsService,
        config_store: ConfigStore,
        jobs: JobEngine,
        data_dir: PathBuf,
    ) -> Self {
        Self {
            db,
            secret_key,
            http,
            resilience,
            quality,
            settings,
            config_store,
            jobs,
            data_dir,
            import_list_hook: None,
            creds: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_import_list_hook(mut self, hook: Arc<dyn ImportListMigrationHook>) -> Self {
        self.import_list_hook = Some(hook);
        self
    }

    pub(super) fn build_client(
        &self,
        base_url: &str,
        api_key: SecretString,
        allow_insecure_tls: bool,
    ) -> Result<ArrImportClient, CoreError> {
        ArrImportClient::new(self.http.clone(), base_url, api_key, allow_insecure_tls)
            .map(|c| c.with_resilience(self.resilience.clone()))
            .map_err(|e| CoreError::validation(e.to_string(), Some("base_url")))
    }

    pub(super) async fn validate_root_mappings(
        &self,
        source_kind: ArrSourceKind,
        mappings: &[ArrRootFolderMappingInput],
    ) -> Result<(Vec<String>, Vec<String>), CoreError> {
        let mut issues = Vec::new();
        let mut warnings = Vec::new();
        if mappings.len() > MAX_ROOT_MAPPINGS {
            issues.push(format!(
                "Too many root folder mappings ({}); maximum is {MAX_ROOT_MAPPINGS}",
                mappings.len()
            ));
            return Ok((issues, warnings));
        }

        let mut seen_src = BTreeSet::new();
        let mut seen_create_paths: HashMap<String, i64> = HashMap::new();
        let conn = self.db.read().conn();
        let all_existing_root_paths: Vec<String> = root_folders::Entity::find()
            .select_only()
            .column(root_folders::Column::Path)
            .into_tuple::<String>()
            .all(conn)
            .await?;
        let configured_recycle_bin =
            load_configured_recycle_bin_path(Some(&self.config_store)).await?;

        for m in mappings {
            let src = m.source_root_path.trim();
            if src.is_empty() {
                issues.push("Source root folder path must not be empty".to_string());
                continue;
            }
            if src.chars().any(char::is_control)
                || src.split(['/', '\\']).any(|seg| seg == "..")
            {
                issues.push(format!(
                    "Source root path '{src}' must not contain '..' or control characters"
                ));
                continue;
            }
            let src_key = src.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
            if !seen_src.insert(src_key) {
                issues.push(format!("Duplicate mapping for source root '{src}'"));
                continue;
            }

            let p_from = m.path_prefix_from.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let p_to = m.path_prefix_to.as_deref().map(str::trim).filter(|s| !s.is_empty());
            match (p_from, p_to) {
                (Some(from), Some(to)) => {
                    if from.chars().any(char::is_control)
                        || from.split(['/', '\\']).any(|seg| seg == "..")
                    {
                        issues.push(format!(
                            "path_prefix_from '{from}' for '{src}' must not contain '..' or control characters"
                        ));
                        continue;
                    }
                    if to.chars().any(char::is_control)
                        || to.split(['/', '\\']).any(|seg| seg == "..")
                    {
                        issues.push(format!(
                            "path_prefix_to '{to}' for '{src}' must not contain '..' or control characters"
                        ));
                        continue;
                    }
                }
                (Some(_), None) | (None, Some(_)) => {
                    issues.push(format!(
                        "Both path_prefix_from and path_prefix_to must be specified together for '{src}'"
                    ));
                    continue;
                }
                (None, None) => {}
            }

            let Some(lib) = libraries::Entity::find_by_id(m.library_id.as_i64())
                .one(conn)
                .await?
            else {
                issues.push(format!(
                    "Library {} does not exist for source root '{src}'",
                    m.library_id
                ));
                continue;
            };

            let compat = if source_kind.is_sonarr() {
                matches!(lib.media_type.as_str(), "series" | "anime")
            } else {
                lib.media_type == "movie"
            };
            if !compat {
                issues.push(format!(
                    "Library '{}' ({}) is incompatible with {}",
                    lib.name,
                    lib.media_type,
                    source_kind.display_name()
                ));
                continue;
            }

            match (
                m.target_root_folder_id,
                m.create_target_root_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(rf_id), _) => {
                    let Some(rf) = root_folders::Entity::find_by_id(rf_id.as_i64())
                        .one(conn)
                        .await?
                    else {
                        issues.push(format!(
                            "Root folder {rf_id} does not exist for source root '{src}'"
                        ));
                        continue;
                    };
                    if rf.library_id != lib.id {
                        issues.push(format!(
                            "Root folder {rf_id} does not belong to library '{}'",
                            lib.name
                        ));
                    }
                }
                (None, Some(raw_new_path)) => {
                    let clean_new = match validate_root_folder_path_async(
                        raw_new_path,
                        Some(self.data_dir.as_path()),
                        "create_target_root_path",
                    )
                    .await
                    {
                        Ok(p) => p,
                        Err(e) => {
                            issues.push(format!("Target root path '{raw_new_path}': {e}"));
                            continue;
                        }
                    };
                    if let Some(&prev_lib_id) = seen_create_paths.get(&clean_new) {
                        if prev_lib_id != lib.id {
                            issues.push(format!(
                                "Target root path '{clean_new}' is mapped to multiple different libraries in this plan"
                            ));
                        }
                        continue;
                    }
                    let existing_same = root_folders::Entity::find()
                        .filter(root_folders::Column::Path.eq(&clean_new))
                        .one(conn)
                        .await?;
                    if let Some(existing) = existing_same {
                        if existing.library_id != lib.id {
                            issues.push(format!(
                                "Root folder path '{clean_new}' is already assigned to another library"
                            ));
                            continue;
                        }
                    } else {
                        if let Err(e) = ensure_no_root_folder_overlap_async(
                            &clean_new,
                            &all_existing_root_paths,
                            "create_target_root_path",
                        )
                        .await
                        {
                            issues.push(format!("Target root path '{clean_new}': {e}"));
                            continue;
                        }
                        let batch_others: Vec<String> =
                            seen_create_paths.keys().cloned().collect();
                        if let Err(e) = check_root_folder_lexical_overlap_sync(
                            &clean_new,
                            &batch_others,
                            "create_target_root_path",
                        ) {
                            issues.push(format!("Target root path '{clean_new}': {e}"));
                            continue;
                        }
                        if let Some(ref bin) = configured_recycle_bin
                            && let Err(e) = ensure_recycle_bin_disjoint_from_root_async(
                                Path::new(bin),
                                Path::new(&clean_new),
                                "create_target_root_path",
                            )
                            .await
                        {
                            issues.push(format!("Target root path '{clean_new}': {e}"));
                            continue;
                        }
                    }
                    seen_create_paths.insert(clean_new, lib.id);
                }
                (None, None) => {
                    issues.push(format!(
                        "Select an existing root folder or specify create_target_root_path for '{src}'"
                    ));
                }
            }

            if let Some(lbl) = m.version_label.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && lbl.len() > 64
            {
                issues.push(format!(
                    "Version label '{lbl}' for '{src}' exceeds 64 characters"
                ));
            }
            if source_kind.is_sonarr() && lib.media_type == "series" {
                warnings.push(format!(
                    "Sonarr root '{src}' maps to Series library '{}'; any anime shows will keep series_type='anime'",
                    lib.name
                ));
            }
        }
        Ok((issues, warnings))
    }

    /// Validates connection and root mappings, stores credentials strictly in memory, and enqueues
    /// a background `arr_migration` job with a secret-free payload.
    pub async fn start_migration(
        &self,
        req: ArrMigrationPlanRequest,
        actor_user_id: Option<UserId>,
    ) -> Result<ArrMigrationStartResponse, CoreError> {
        if req.scope.import_catalog_and_files && req.root_mappings.is_empty() {
            return Err(CoreError::validation(
                "At least one root folder mapping is required to import catalog and files",
                Some("root_mappings"),
            ));
        }

        let client = self.build_client(&req.base_url, req.api_key.clone(), req.allow_insecure_tls)?;
        let (detected, _status) = client
            .test_and_detect()
            .await
            .map_err(|e| CoreError::External(e.to_string()))?;
        let source_kind = match req.source_kind {
            Some(exp) if exp != detected => {
                return Err(CoreError::validation(
                    format!(
                        "Connected to {}, but expected {}",
                        detected.display_name(),
                        exp.display_name()
                    ),
                    Some("source_kind"),
                ));
            }
            _ => detected,
        };

        let (issues, _) = self
            .validate_root_mappings(source_kind, &req.root_mappings)
            .await?;
        if let Some(first) = issues.first() {
            return Err(CoreError::validation(first.clone(), Some("root_mappings")));
        }

        let cred_id = Uuid::new_v4().to_string();
        {
            let mut guard = self.creds.lock().await;
            guard.retain(|_, v| v.inserted_at.elapsed() < EPHEMERAL_CRED_TTL);
            if guard.len() >= MAX_ACTIVE_EPHEMERAL_CREDS {
                return Err(CoreError::Conflict(
                    "Too many concurrent migration jobs are already queued".to_string(),
                ));
            }
            guard.insert(
                cred_id.clone(),
                EphemeralArrCredentials {
                    base_url: client.base_url().to_string(),
                    api_key: req.api_key,
                    allow_insecure_tls: req.allow_insecure_tls,
                    inserted_at: Instant::now(),
                },
            );
        }

        let payload = ArrMigrationJobPayload {
            cred_id: cred_id.clone(),
            source_kind,
            redacted_base_url: redact_url_secrets(client.base_url()),
            root_mappings: req.root_mappings,
            conflict_policy: req.conflict_policy,
            cutover_mode: req.cutover_mode,
            scope: req.scope,
        };
        let payload_json = serde_json::to_value(payload)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Serialize migration payload: {e}")))?;

        let enq = match self
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_ARR_MIGRATION.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(format!("arr_migration:{}", source_kind.as_str())),
                priority: 5,
                payload: if payload_json.is_object() {
                    payload_json
                } else {
                    json!({})
                },
                max_attempts: 1,
                created_by_user_id: actor_user_id,
            })
            .await
        {
            Ok(r) => r,
            Err(e) => {
                self.creds.lock().await.remove(&cred_id);
                return Err(e);
            }
        };

        if enq.deduplicated {
            self.creds.lock().await.remove(&cred_id);
            return Err(CoreError::Conflict(
                "A migration job for this source app is already queued or running".to_string(),
            ));
        }

        Ok(ArrMigrationStartResponse {
            job_id: enq.job_id,
            source_kind,
        })
    }

    pub(super) async fn take_ephemeral_creds(
        &self,
        cred_id: &str,
    ) -> Option<(EphemeralArrCredentials, EphemeralCredGuard)> {
        let mut guard_map = self.creds.lock().await;
        guard_map.retain(|_, v| v.inserted_at.elapsed() < EPHEMERAL_CRED_TTL);
        let cred = guard_map.remove(cred_id)?;
        let guard = EphemeralCredGuard {
            store: self.creds.clone(),
            cred_id: cred_id.to_string(),
        };
        Some((cred, guard))
    }
}

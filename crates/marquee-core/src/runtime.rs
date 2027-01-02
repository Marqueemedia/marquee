//! Instance-owned application runtime container (`AppRuntime`) and service wiring.
//!
//! Owns construction of all Core and sidecar services, hook/job/outbox handler registration,
//! path-confinement checks (`ensure_path_within_configured_roots`), and cooperative shutdown.
//! Does *not* own HTTP server startup (`marquee-server`) or initial DB seeding (`bootstrap`).
//! Invariants: zero process-global `OnceLock` mutable state; Core services and lifecycle hooks
//! are wired before sidecars so dependencies remain strictly one-way.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use secrecy::SecretString;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use marquee_db::DbPools;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::resilience::HttpResilience;

use crate::acquisition::cdh::{
    CdhJobHandler, MissingUpgradeSweepJobHandler, ProcessDelayedGrabsJobHandler,
    ProwlarrSyncJobHandler, RssSyncJobHandler, TargetSearchJobHandler,
};
use crate::acquisition::{
    AcquisitionService, JOB_COMPLETED_DOWNLOAD_HANDLING, JOB_MISSING_UPGRADE_SWEEP,
    JOB_ORPHAN_DOWNLOADS_AUDIT, JOB_PROCESS_DELAYED_GRABS, JOB_PROWLARR_SYNC, JOB_RSS_SYNC,
    JOB_TARGET_SEARCH, OrphanDownloadsAuditJobHandler,
};
use crate::artwork::{ArtworkService, ArtworkSyncJobHandler, JOB_ARTWORK_SYNC};
use crate::auth::AuthService;
use crate::catalog::{
    AnimeMappingSyncJobHandler, CatalogService, CollectionSyncJobHandler,
    ImdbRatingsSyncJobHandler, JOB_ANIME_MAPPING_SYNC, JOB_COLLECTION_SYNC, JOB_IMDB_RATINGS_SYNC,
    JOB_METADATA_REFRESH, MetadataRefreshJobHandler,
};
use crate::config_store::ConfigStore;
use crate::crypto::{SecretKey, SecretKeySource};
use crate::events::EventBus;
use crate::external_auth::ExternalAuthService;
use crate::iam::{
    AuditLogPruningJobHandler, IamService, JOB_AUDIT_LOG_PRUNING, JOB_SESSION_CLEANUP,
    SessionCleanupJobHandler,
};
use crate::import_lists::{
    ImportListService, ImportListSyncJobHandler, ImportListTargetLifecycleHook,
    JOB_IMPORT_LIST_SYNC, JOB_IMPORT_LIST_SYNC_ALL,
};
use crate::importer::{
    CrossSeedOutboxHandler, ImportService, JOB_ORGANIZE_APPLY, JOB_ORGANIZE_APPLY_BULK,
    JOB_RECYCLE_BIN_CLEANUP, OrganizeApplyBulkJobHandler, OrganizeApplyJobHandler,
    RecycleBinCleanupJobHandler,
};
use crate::invites::{InviteEmailOutboxHandler, InviteIamLifecycleHook, InviteRoleDeleteGuard, InviteService};
use crate::jobs::{
    HousekeepingPruningJobHandler, JOB_HOUSEKEEPING_PRUNING, JOB_MOBILE_CLEANUP, JobEngine,
};
use crate::libraries::LibraryService;
use crate::matchmaker::MatchmakerService;
use crate::activity_monitors::ActivityMonitorService;
use crate::arr_migration::{ArrMigrationJobHandler, ArrMigrationService, JOB_ARR_MIGRATION};
use crate::media_servers::{MediaServerOutboxHandler, MediaServerService};
use crate::mobile_push::{MobileCleanupJobHandler, MobilePushOutboxHandler, MobilePushService};
use crate::notifications::{EmailOutboxHandler, NotificationOutboxHandler, NotificationService};
use crate::outbox::{
    OUTBOX_TOPIC_CROSS_SEED_WEBHOOK, OUTBOX_TOPIC_EMAIL_SEND, OUTBOX_TOPIC_INVITE_EMAIL,
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_MOBILE_PUSH,
    OUTBOX_TOPIC_NOTIFICATION_DISPATCH, OutboxDispatcher, OutboxHandler, RoutingOutboxHandler,
};
use crate::quality::{
    JOB_PROFILE_SYNC, JOB_RECOMPUTE_PROFILE_CUTOFFS, ProfileSyncJobHandler, QualityService,
    RecomputeProfileCutoffsHandler,
};
use crate::read_models::ReadModelService;
use crate::requests::{
    RequestFileLifecycleHook, RequestService, RequestTargetLifecycleHook, RequestUserPrivilegeGuard,
};
use crate::routing::{
    JOB_ROUTING_RECONCILE_APPLY, RoutingReconcileApplyJobHandler, RoutingService,
};
use crate::retention::{
    JOB_RETENTION_EVALUATE, JOB_RETENTION_EXECUTE, JOB_WATCH_ACTIVITY_SYNC,
    RetentionEvaluateJobHandler, RetentionExecuteJobHandler, RetentionService,
    RetentionTargetLifecycleHook, WatchActivitySyncJobHandler,
};
use crate::subtitles::{
    JOB_SUBTITLE_BACKLOG_SWEEP, JOB_SUBTITLE_INVENTORY_BACKFILL, JOB_SUBTITLE_POST_IMPORT,
    JOB_SUBTITLE_SYNC_TIMING, SubtitleBacklogSweepJobHandler, SubtitleFileLifecycleHook,
    SubtitleInventoryBackfillJobHandler, SubtitlePostImportJobHandler, SubtitleService,
    SubtitleSyncTimingJobHandler,
};
use crate::watchlist::{
    JOB_MDBLIST_WATCHLIST_SYNC, JOB_PLEX_WATCHLIST_SYNC, JOB_TRAKT_WATCHLIST_SYNC,
    MdbListWatchlistSyncJobHandler, PlexWatchlistSyncJobHandler, TraktWatchlistSyncJobHandler,
    WatchlistIdentityLifecycleHook, WatchlistService,
};
use crate::scanner::{
    JOB_LIBRARY_RESCAN, JOB_LIBRARY_SCAN, JOB_LIBRARY_SCAN_ALL, LibraryScanJobHandler,
    ScannerService,
};
use crate::settings::SettingsService;
use crate::system::{ConfigBackupJobHandler, JOB_CONFIG_BACKUP, SystemService};
use crate::tags::TagService;
use crate::targets::{
    JOB_TARGET_MOVE, TargetLockRegistry, TargetMoveJobHandler, TargetService,
};

/// Instance-owned runtime container holding all pools, services, semaphores,
/// event buses, and cooperative shutdown primitives (zero process-global `OnceLock` statics).
#[derive(Clone)]
pub struct AppRuntime {
    pub db: DbPools,
    pub secret_key: Arc<SecretKey>,
    pub config_store: ConfigStore,
    pub auth: AuthService,
    pub tags: TagService,
    pub libraries: LibraryService,
    pub quality: QualityService,
    pub routing: RoutingService,
    pub catalog: CatalogService,
    pub artwork: ArtworkService,
    pub targets: TargetService,
    pub scanner: ScannerService,
    pub importer: ImportService,
    pub acquisition: AcquisitionService,
    pub media_servers: MediaServerService,
    pub activity_monitors: ActivityMonitorService,
    pub arr_migration: ArrMigrationService,
    pub mobile_push: MobilePushService,
    pub notifications: NotificationService,
    pub settings: SettingsService,
    pub system: SystemService,
    pub read_models: ReadModelService,
    pub matchmaker: MatchmakerService,
    pub requests: RequestService,
    pub watchlist: WatchlistService,
    pub retention: RetentionService,
    pub subtitles: SubtitleService,
    pub import_lists: ImportListService,
    pub iam: IamService,
    pub external_auth: ExternalAuthService,
    pub invites: InviteService,
    pub http_factory: HttpClientFactory,
    pub http_resilience: HttpResilience,
    pub jobs: JobEngine,
    pub outbox: OutboxDispatcher,
    pub events: EventBus,
    pub shutdown: CancellationToken,
    pub tasks: TaskTracker,
    pub ffprobe_semaphore: Arc<Semaphore>,
    pub started_at: DateTime<Utc>,
}

impl AppRuntime {
    pub fn new(db: DbPools, secret_key: Arc<SecretKey>) -> Self {
        Self::with_http_factory(db, secret_key, HttpClientFactory::new_default())
    }

    pub fn with_http_factory(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        http_factory: HttpClientFactory,
    ) -> Self {
        let data_dir = std::env::var("MARQUEE_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./data"));
        let source = secret_key.source;
        Self::with_options(
            db,
            secret_key,
            source,
            http_factory,
            data_dir,
        )
    }

    pub fn with_options(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        secret_key_source: SecretKeySource,
        http_factory: HttpClientFactory,
        data_dir: PathBuf,
    ) -> Self {
        Self::with_options_and_relay(
            db,
            secret_key,
            secret_key_source,
            http_factory,
            data_dir,
            None,
        )
    }

    pub fn with_options_and_relay(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        secret_key_source: SecretKeySource,
        http_factory: HttpClientFactory,
        data_dir: PathBuf,
        metadata_relay_url: Option<String>,
    ) -> Self {
        Self::with_options_and_relay_auth(
            db,
            secret_key,
            secret_key_source,
            http_factory,
            data_dir,
            metadata_relay_url,
            None,
        )
    }

    pub fn with_options_and_relay_auth(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        secret_key_source: SecretKeySource,
        http_factory: HttpClientFactory,
        data_dir: PathBuf,
        metadata_relay_url: Option<String>,
        metadata_relay_token: Option<SecretString>,
    ) -> Self {
        Self::with_options_and_relays(
            db,
            secret_key,
            secret_key_source,
            http_factory,
            data_dir,
            metadata_relay_url,
            metadata_relay_token,
            None,
            None,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_options_and_relays(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        secret_key_source: SecretKeySource,
        http_factory: HttpClientFactory,
        data_dir: PathBuf,
        metadata_relay_url: Option<String>,
        metadata_relay_token: Option<SecretString>,
        push_relay_url: Option<String>,
        push_relay_token: Option<SecretString>,
        override_push_relay: bool,
    ) -> Self {
        let started_at = Utc::now();
        let tasks = TaskTracker::new();
        let events = EventBus::new();
        let config_store = ConfigStore::new(db.clone(), secret_key.clone());
        let auth = AuthService::new(db.clone())
            .with_task_tracker(tasks.clone())
            .with_config_store(config_store.clone());
        let http_resilience = HttpResilience::new();
        let jobs = JobEngine::new(db.clone(), events.clone());
        let quality = QualityService::new(db.clone())
            .with_jobs(jobs.clone())
            .with_config_store(config_store.clone())
            .with_http(http_factory.clone(), http_resilience.clone());
        let request_target_hook = Arc::new(RequestTargetLifecycleHook);
        let import_list_target_hook = Arc::new(ImportListTargetLifecycleHook);
        let retention_target_hook = Arc::new(RetentionTargetLifecycleHook);
        let tags = TagService::new(db.clone()).with_quality(quality.clone());
        let libraries = LibraryService::new(db.clone())
            .with_data_dir(data_dir.clone())
            .with_config_store(config_store.clone())
            .with_events(events.clone())
            .with_target_hook(request_target_hook.clone())
            .with_target_hook(retention_target_hook.clone());
        let routing = RoutingService::new(db.clone(), config_store.clone(), quality.clone());
        let invite_iam_hook = Arc::new(InviteIamLifecycleHook::new(config_store.clone()));
        let mut settings = SettingsService::new(config_store.clone(), http_factory.clone())
            .with_http_resilience(http_resilience.clone())
            .with_metadata_relay_url(metadata_relay_url)
            .with_metadata_relay_token(metadata_relay_token)
            .with_iam_lifecycle_hook(invite_iam_hook.clone());
        if override_push_relay {
            settings = settings
                .with_push_relay_url(push_relay_url)
                .with_push_relay_token(push_relay_token);
        }
        let artwork = ArtworkService::new(
            db.clone(),
            config_store.clone(),
            settings.clone(),
            secret_key.clone(),
            http_factory.clone(),
            http_resilience.clone(),
            data_dir.clone(),
        );
        let target_locks = Arc::new(TargetLockRegistry::new());
        let catalog = CatalogService::new(db.clone(), events.clone())
            .with_jobs(jobs.clone())
            .with_artwork(artwork.clone())
            .with_target_locks(target_locks.clone())
            .with_target_hook(request_target_hook.clone())
            .with_target_hook(import_list_target_hook.clone())
            .with_target_hook(retention_target_hook.clone());
        let subtitle_file_hook = Arc::new(
            SubtitleFileLifecycleHook::new().with_db_and_jobs(db.clone(), jobs.clone()),
        );
        let targets = TargetService::new(
            db.clone(),
            quality.clone(),
            config_store.clone(),
            events.clone(),
        )
        .with_routing(routing.clone())
        .with_jobs(jobs.clone())
        .with_artwork(artwork.clone())
        .with_target_locks(target_locks.clone())
        .with_target_hook(request_target_hook.clone())
        .with_target_hook(import_list_target_hook.clone())
        .with_target_hook(retention_target_hook.clone())
        .with_file_hook(subtitle_file_hook.clone());
        let outbox = OutboxDispatcher::new(db.clone());
        let ffprobe_semaphore = Arc::new(Semaphore::new(2));
        let scanner = ScannerService::new(
            db.clone(),
            config_store.clone(),
            quality.clone(),
            catalog.clone(),
            targets.clone(),
            settings.clone(),
            events.clone(),
            ffprobe_semaphore.clone(),
        )
        .with_target_locks(target_locks.clone())
        .with_target_hook(request_target_hook.clone())
        .with_target_hook(import_list_target_hook.clone())
        .with_target_hook(retention_target_hook.clone())
        .with_file_hook(subtitle_file_hook.clone());
        let importer = ImportService::new(
            db.clone(),
            config_store.clone(),
            quality.clone(),
            events.clone(),
            ffprobe_semaphore.clone(),
        )
        .with_routing(routing.clone())
        .with_artwork(artwork.clone())
        .with_data_dir(data_dir.clone())
        .with_target_locks(target_locks)
        .with_target_hook(request_target_hook)
        .with_target_hook(import_list_target_hook)
        .with_target_hook(retention_target_hook)
        .with_file_hook(Arc::new(RequestFileLifecycleHook))
        .with_file_hook(subtitle_file_hook);
        let mobile_push = MobilePushService::new(
            db.clone(),
            secret_key.clone(),
            config_store.clone(),
            settings.clone(),
            http_factory.clone(),
            http_resilience.clone(),
        );
        let acquisition = AcquisitionService::new(
            db.clone(),
            secret_key.clone(),
            config_store.clone(),
            quality.clone(),
            importer.clone(),
            events.clone(),
            http_factory.clone(),
            http_resilience.clone(),
        )
        .with_data_dir(data_dir.clone())
        .with_mobile_push(mobile_push.clone());
        let media_servers =
            MediaServerService::new(db.clone(), secret_key.clone(), http_factory.clone())
                .with_config_store(config_store.clone());
        let activity_monitors = ActivityMonitorService::new(
            db.clone(),
            secret_key.clone(),
            http_factory.clone(),
            http_resilience.clone(),
        )
        .with_events(events.clone());
        let notifications =
            NotificationService::new(db.clone(), secret_key.clone(), http_factory.clone())
                .with_data_dir(data_dir.clone())
                .with_settings(settings.clone());
        let read_models = ReadModelService::new(db.clone(), settings.clone());
        let matchmaker = MatchmakerService::new(db.clone(), read_models.clone(), events.clone());

        // Construct Core IAM & ExternalAuth before sidecars so sidecars delegate all
        // auth/RBAC/identity operations strictly one-way onto Core contracts.
        let watchlist_identity_hook = Arc::new(WatchlistIdentityLifecycleHook::new(events.clone()));
        let request_privilege_guard = Arc::new(RequestUserPrivilegeGuard::new(config_store.clone()));
        let iam = IamService::new(db.clone(), auth.clone())
            .with_config_store(config_store.clone())
            .with_role_delete_guard(Arc::new(InviteRoleDeleteGuard::new(config_store.clone())))
            .with_iam_lifecycle_hook(invite_iam_hook.clone())
            .with_user_privilege_guard(request_privilege_guard.clone())
            .with_identity_hook(watchlist_identity_hook.clone());
        let external_auth = ExternalAuthService::new(
            db.clone(),
            secret_key.clone(),
            auth.clone(),
            settings.clone(),
            http_factory.clone(),
        )
        .with_config_store(config_store.clone())
        .with_media_servers(media_servers.clone())
        .with_user_privilege_guard(request_privilege_guard)
        .with_identity_hook(watchlist_identity_hook);

        let requests = RequestService::new(
            db.clone(),
            config_store.clone(),
            catalog.clone(),
            targets.clone(),
            routing.clone(),
            settings.clone(),
            jobs.clone(),
            events.clone(),
        );
        let subtitles = SubtitleService::new(
            db.clone(),
            secret_key.clone(),
            config_store.clone(),
            http_factory.clone(),
            http_resilience.clone(),
            events.clone(),
            ffprobe_semaphore.clone(),
        )
        .with_jobs(jobs.clone())
        .with_issue_hook(Arc::new(requests.clone()));
        let system = SystemService::new(
            db.clone(),
            config_store.clone(),
            settings.clone(),
            started_at,
            secret_key_source,
            data_dir.clone(),
        )
        .with_http_factory(http_factory.clone())
        .with_events(events.clone())
        .with_sessions(auth.sessions().clone())
        .with_orphan_report_cache(acquisition.orphan_report_cache())
        .with_subtitle_health_lookup(Arc::new(subtitles.clone()))
        .with_iam_lifecycle_hook(invite_iam_hook);
        let retention = RetentionService::new(
            db.clone(),
            media_servers.clone(),
            external_auth.clone(),
            config_store.clone(),
            events.clone(),
        );
        let watchlist = WatchlistService::new(
            db.clone(),
            secret_key.clone(),
            settings.clone(),
            requests.clone(),
            http_factory.clone(),
            http_resilience.clone(),
            events.clone(),
        )
        .with_config_store(config_store.clone())
        .with_external_auth(external_auth.clone());
        let retention = retention
            .with_watchlist_lookup(Arc::new(watchlist.clone()))
            .with_request_provenance(Arc::new(requests.clone()))
            .with_watch_completion_hook(Arc::new(requests.clone()))
            .with_targets(targets.clone())
            .with_tags(tags.clone())
            .with_jobs(jobs.clone());
        let import_lists = ImportListService::new(
            db.clone(),
            secret_key.clone(),
            settings.clone(),
            catalog.clone(),
            targets.clone(),
            routing.clone(),
            requests.clone(),
            jobs.clone(),
            http_factory.clone(),
            http_resilience.clone(),
            events.clone(),
        );
        let invites = InviteService::new(
            db.clone(),
            secret_key.clone(),
            auth.clone(),
            external_auth.clone(),
            settings.clone(),
            http_factory.clone(),
        );
        let arr_migration = ArrMigrationService::new(
            db.clone(),
            secret_key.clone(),
            http_factory.clone(),
            http_resilience.clone(),
            quality.clone(),
            settings.clone(),
            config_store.clone(),
            jobs.clone(),
            data_dir.clone(),
        )
        .with_import_list_hook(Arc::new(import_lists.clone()));

        jobs.register_handler_sync(
            JOB_RECOMPUTE_PROFILE_CUTOFFS,
            Arc::new(RecomputeProfileCutoffsHandler),
        );
        jobs.register_handler_sync(JOB_PROFILE_SYNC, Arc::new(ProfileSyncJobHandler));
        jobs.register_handler_sync(JOB_LIBRARY_SCAN, Arc::new(LibraryScanJobHandler));
        jobs.register_handler_sync(JOB_LIBRARY_RESCAN, Arc::new(LibraryScanJobHandler));
        jobs.register_handler_sync(JOB_LIBRARY_SCAN_ALL, Arc::new(LibraryScanJobHandler));
        jobs.register_handler_sync(JOB_METADATA_REFRESH, Arc::new(MetadataRefreshJobHandler));
        jobs.register_handler_sync(JOB_ARTWORK_SYNC, Arc::new(ArtworkSyncJobHandler));
        jobs.register_handler_sync(JOB_COLLECTION_SYNC, Arc::new(CollectionSyncJobHandler));
        jobs.register_handler_sync(JOB_RECYCLE_BIN_CLEANUP, Arc::new(RecycleBinCleanupJobHandler));
        jobs.register_handler_sync(JOB_ORGANIZE_APPLY, Arc::new(OrganizeApplyJobHandler));
        jobs.register_handler_sync(
            JOB_ORGANIZE_APPLY_BULK,
            Arc::new(OrganizeApplyBulkJobHandler),
        );
        jobs.register_handler_sync(JOB_RSS_SYNC, Arc::new(RssSyncJobHandler));
        jobs.register_handler_sync(JOB_PROWLARR_SYNC, Arc::new(ProwlarrSyncJobHandler));
        jobs.register_handler_sync(
            JOB_MISSING_UPGRADE_SWEEP,
            Arc::new(MissingUpgradeSweepJobHandler),
        );
        jobs.register_handler_sync(JOB_TARGET_SEARCH, Arc::new(TargetSearchJobHandler));
        jobs.register_handler_sync(JOB_COMPLETED_DOWNLOAD_HANDLING, Arc::new(CdhJobHandler));
        jobs.register_handler_sync(
            JOB_ORPHAN_DOWNLOADS_AUDIT,
            Arc::new(OrphanDownloadsAuditJobHandler),
        );
        jobs.register_handler_sync(
            JOB_PROCESS_DELAYED_GRABS,
            Arc::new(ProcessDelayedGrabsJobHandler),
        );
        jobs.register_handler_sync(JOB_ANIME_MAPPING_SYNC, Arc::new(AnimeMappingSyncJobHandler));
        jobs.register_handler_sync(JOB_IMDB_RATINGS_SYNC, Arc::new(ImdbRatingsSyncJobHandler));
        jobs.register_handler_sync(JOB_CONFIG_BACKUP, Arc::new(ConfigBackupJobHandler));
        jobs.register_handler_sync(JOB_SESSION_CLEANUP, Arc::new(SessionCleanupJobHandler));
        jobs.register_handler_sync(JOB_AUDIT_LOG_PRUNING, Arc::new(AuditLogPruningJobHandler));
        jobs.register_handler_sync(
            JOB_HOUSEKEEPING_PRUNING,
            Arc::new(HousekeepingPruningJobHandler),
        );
        jobs.register_handler_sync(JOB_MOBILE_CLEANUP, Arc::new(MobileCleanupJobHandler));
        jobs.register_handler_sync(JOB_TARGET_MOVE, Arc::new(TargetMoveJobHandler));
        jobs.register_handler_sync(
            JOB_ROUTING_RECONCILE_APPLY,
            Arc::new(RoutingReconcileApplyJobHandler),
        );
        jobs.register_handler_sync(
            JOB_PLEX_WATCHLIST_SYNC,
            Arc::new(PlexWatchlistSyncJobHandler),
        );
        jobs.register_handler_sync(
            JOB_WATCH_ACTIVITY_SYNC,
            Arc::new(WatchActivitySyncJobHandler),
        );
        jobs.register_handler_sync(
            JOB_RETENTION_EVALUATE,
            Arc::new(RetentionEvaluateJobHandler),
        );
        jobs.register_handler_sync(
            JOB_RETENTION_EXECUTE,
            Arc::new(RetentionExecuteJobHandler),
        );
        jobs.register_handler_sync(
            JOB_IMPORT_LIST_SYNC,
            Arc::new(ImportListSyncJobHandler),
        );
        jobs.register_handler_sync(
            JOB_IMPORT_LIST_SYNC_ALL,
            Arc::new(ImportListSyncJobHandler),
        );
        jobs.register_handler_sync(
            JOB_MDBLIST_WATCHLIST_SYNC,
            Arc::new(MdbListWatchlistSyncJobHandler),
        );
        jobs.register_handler_sync(
            JOB_TRAKT_WATCHLIST_SYNC,
            Arc::new(TraktWatchlistSyncJobHandler),
        );
        jobs.register_handler_sync(
            JOB_SUBTITLE_POST_IMPORT,
            Arc::new(SubtitlePostImportJobHandler),
        );
        jobs.register_handler_sync(
            JOB_SUBTITLE_BACKLOG_SWEEP,
            Arc::new(SubtitleBacklogSweepJobHandler),
        );
        jobs.register_handler_sync(
            JOB_SUBTITLE_SYNC_TIMING,
            Arc::new(SubtitleSyncTimingJobHandler),
        );
        jobs.register_handler_sync(
            JOB_SUBTITLE_INVENTORY_BACKFILL,
            Arc::new(SubtitleInventoryBackfillJobHandler),
        );
        jobs.register_handler_sync(JOB_ARR_MIGRATION, Arc::new(ArrMigrationJobHandler));

        Self {
            db,
            secret_key,
            config_store,
            auth,
            tags,
            libraries,
            quality,
            routing,
            catalog,
            artwork,
            targets,
            scanner,
            importer,
            acquisition,
            media_servers,
            activity_monitors,
            arr_migration,
            mobile_push,
            notifications,
            settings,
            system,
            read_models,
            matchmaker,
            requests,
            watchlist,
            retention,
            subtitles,
            import_lists,
            iam,
            external_auth,
            invites,
            http_factory,
            http_resilience,
            jobs,
            outbox,
            events,
            shutdown: CancellationToken::new(),
            tasks,
            ffprobe_semaphore,
            started_at,
        }
    }

    /// Build the default topic-routing `OutboxHandler` wired to `MediaServerService`,
    /// `NotificationService`, and Cross-Seed webhook delivery.
    pub fn default_outbox_handler(&self) -> Arc<dyn OutboxHandler> {
        Arc::new(
            RoutingOutboxHandler::new()
                .register(
                    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                    Arc::new(MediaServerOutboxHandler::new(self.media_servers.clone())),
                )
                .register(
                    OUTBOX_TOPIC_NOTIFICATION_DISPATCH,
                    Arc::new(NotificationOutboxHandler::new(self.notifications.clone())),
                )
                .register(
                    OUTBOX_TOPIC_CROSS_SEED_WEBHOOK,
                    Arc::new(CrossSeedOutboxHandler::new(
                        self.settings.clone(),
                        self.http_factory.clone(),
                    )),
                )
                .register(
                    OUTBOX_TOPIC_EMAIL_SEND,
                    Arc::new(EmailOutboxHandler::new(
                        self.settings.clone(),
                        self.iam.clone(),
                    )),
                )
                .register(
                    OUTBOX_TOPIC_INVITE_EMAIL,
                    Arc::new(InviteEmailOutboxHandler::new(
                        self.db.clone(),
                        self.secret_key.clone(),
                        self.settings.clone(),
                    )),
                )
                .register(
                    OUTBOX_TOPIC_MOBILE_PUSH,
                    Arc::new(MobilePushOutboxHandler::new(self.mobile_push.clone())),
                ),
        )
    }

    /// Enforce that `target_path` lies within a configured library root folder or download
    /// remote path mapping unless `principal` holds `system.settings`.
    pub async fn ensure_path_within_configured_roots(
        &self,
        principal: &crate::AuthPrincipal,
        target_path: &std::path::Path,
        forbidden_message: &str,
    ) -> Result<(), crate::CoreError> {
        self.ensure_path_within_configured_roots_for_library(
            principal,
            None,
            target_path,
            forbidden_message,
        )
        .await
    }

    /// Scope-aware variant of [`Self::ensure_path_within_configured_roots`]: when
    /// `scoped_library_id` is `Some(lib_id)` and `principal` lacks `system.settings`, only that
    /// library's root folders (plus shared remote path mappings / download client relocate dirs)
    /// are authorized.
    pub async fn ensure_path_within_configured_roots_for_library(
        &self,
        principal: &crate::AuthPrincipal,
        scoped_library_id: Option<marquee_domain::LibraryId>,
        target_path: &std::path::Path,
        forbidden_message: &str,
    ) -> Result<(), crate::CoreError> {
        if principal.has_permission("system.settings") {
            return Ok(());
        }
        let mut allowed_roots: Vec<PathBuf> = self
            .libraries
            .list()
            .await?
            .into_iter()
            .filter(|lib| scoped_library_id.is_none_or(|id| lib.id == id))
            .flat_map(|lib| lib.root_folders.into_iter().map(|rf| PathBuf::from(rf.path)))
            .collect();
        let mappings = self.acquisition.list_remote_path_mappings().await?;
        let rpm_rules: Vec<marquee_integrations::downloads::RemotePathMappingRule> = mappings
            .iter()
            .map(|m| marquee_integrations::downloads::RemotePathMappingRule {
                host: m.host.clone(),
                remote_path: m.remote_path.clone(),
                local_path: m.local_path.clone(),
            })
            .collect();
        for m in mappings {
            let trimmed = m.local_path.trim();
            let p = PathBuf::from(trimmed);
            if !trimmed.is_empty()
                && p.parent().is_some()
                && !crate::media_fs::is_forbidden_system_path_async(p.clone()).await?
            {
                allowed_roots.push(p);
            }
        }
        for dc in self.acquisition.list_download_clients().await? {
            if let Some(raw_seed) = dc
                .seed_relocate_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let base = crate::acquisition::cdh::relocate_base_dir(raw_seed);
                if !base.is_empty() {
                    let cid_str = dc.id.to_string();
                    let mapped = marquee_integrations::downloads::apply_remote_path_mappings(
                        &dc.base_url,
                        &cid_str,
                        &base,
                        &rpm_rules,
                    );
                    let mapped_trimmed = mapped.trim();
                    let mapped_path = PathBuf::from(mapped_trimmed);
                    if !mapped_trimmed.is_empty()
                        && mapped_path.parent().is_some()
                        && !crate::media_fs::is_forbidden_system_path_async(mapped_path.clone())
                            .await?
                    {
                        allowed_roots.push(mapped_path);
                    }
                }
            }
        }
        let check_path = target_path.to_path_buf();
        let within_allowed = tokio::task::spawn_blocking(move || {
            if crate::media_fs::reject_ancestor_symlinks(&check_path).is_err() {
                return false;
            }
            allowed_roots.iter().any(|root| {
                !root.as_os_str().is_empty()
                    && crate::media_fs::ensure_within_root(root, &check_path).is_ok()
            })
        })
        .await
        .map_err(|e| {
            crate::CoreError::Internal(anyhow::anyhow!("path confinement check failed: {e}"))
        })?;
        if !within_allowed {
            return Err(crate::CoreError::Forbidden(forbidden_message.to_string()));
        }
        Ok(())
    }

    /// Propagates whether `TRUSTED_PROXIES` env fallback is configured on the HTTP server so
    /// usable-login lockout checks know whether Forward-Auth can accept requests.
    pub fn set_env_trusted_proxies_configured(&self, configured: bool) {
        self.auth.set_env_trusted_proxies_configured(configured);
    }

    /// Initiate cooperative shutdown and wait up to `drain_timeout` for background
    /// tasks tracked by `TaskTracker` to finish cleanly, then run SQLite maintenance/checkpoint.
    pub async fn shutdown_gracefully(&self, drain_timeout: Duration) -> bool {
        self.shutdown.cancel();
        self.tasks.close();
        let drained = tokio::time::timeout(drain_timeout, self.tasks.wait())
            .await
            .is_ok();
        self.db.checkpoint().await;
        drained
    }
}

/**
 * Pinia store for application shell chrome, navigation libraries, global telemetry, and SSE transport.
 *
 * Owns sidebar/drawer state, library and virtual library lists, queue/unmatched/requests/health badges,
 * and the single reconnecting `/api/v1/events` `EventSource` bus with exponential backoff and
 * `401` session-revocation detection via `notifyUnauthorized`.
 */
import { computed, ref } from 'vue';
import { useDebounceFn, useDocumentVisibility, useIntervalFn, useLocalStorage } from '@vueuse/core';
import { defineStore } from 'pinia';
import { getActivityStatus, type ActivityMonitorStatusItem } from '@/api/activity';
import { getCurrentUser } from '@/api/auth';
import {
  SSE_EVENT_NAMES,
  SseEmitter,
  parseSsePayload,
  type SseEventName,
  type SseHandler,
} from '@/api/events';
import {
  listLibraries,
  listVirtualLibraries,
  type LibraryResponse,
  type VirtualLibrarySummary,
} from '@/api/libraries';
import { getRequestsSummary } from '@/api/requests';
import {
  getQueueSummary,
  getSystemHealthIssues,
  getUnmatchedCount,
  type QueueTelemetrySummary,
  type SystemHealthIssue,
} from '@/api/system';
import { ApiClientError, apiUrl, notifyUnauthorized } from '@/lib/api';
import { useAuthStore } from './auth';
import { useJobsStore } from './jobs';

const DEMO_LIBRARIES: LibraryResponse[] = [
  {
    id: '1',
    name: 'Movies',
    media_type: 'movie',
    default_quality_profile_id: '1',
    scan_quality_profile_mode: 'library_default',
    scan_quality_profile_id: null,
    scan_label_mode: 'auto',
    scan_custom_label: null,
    default_monitor_preset: 'all',
    default_minimum_availability: 'released',
    default_use_season_folders: true,
    monitor_on_scan: true,
    enabled: true,
    is_default: true,
    root_folders: [],
    default_tags: [],
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
  {
    id: '2',
    name: 'TV Shows',
    media_type: 'series',
    default_quality_profile_id: '2',
    scan_quality_profile_mode: 'library_default',
    scan_quality_profile_id: null,
    scan_label_mode: 'auto',
    scan_custom_label: null,
    default_monitor_preset: 'all',
    default_minimum_availability: 'released',
    default_use_season_folders: true,
    monitor_on_scan: true,
    enabled: true,
    is_default: true,
    root_folders: [],
    default_tags: [],
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
  {
    id: '3',
    name: 'Anime',
    media_type: 'anime',
    default_quality_profile_id: '3',
    scan_quality_profile_mode: 'library_default',
    scan_quality_profile_id: null,
    scan_label_mode: 'auto',
    scan_custom_label: null,
    default_monitor_preset: 'all',
    default_minimum_availability: 'released',
    default_use_season_folders: true,
    monitor_on_scan: true,
    enabled: true,
    is_default: true,
    root_folders: [],
    default_tags: [],
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
];

const DEMO_VIRTUAL_LIBRARIES: VirtualLibrarySummary[] = [
  {
    id: '1',
    name: '4K Dolby Vision',
    media_type: 'any',
    enabled: true,
    rules: {},
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
];

const SSE_BASE_BACKOFF_MS = 1_000;
const SSE_MAX_BACKOFF_MS = 30_000;

export const useShellStore = defineStore('shell', () => {
  const collapsed = useLocalStorage<boolean>('marquee.sidebar.collapsed.v2', false);
  const mobileDrawerOpen = ref(false);
  const mobileSearchOpen = ref(false);
  const lastMainRoute = ref('/');
  const lastSettingsRoute = useLocalStorage<string>('marquee.settings.lastRoute.v2', '');
  const settingsFilterQuery = ref('');
  /** Optional per-view Topbar breadcrumb override (e.g. `<Library> / <Title>` on media detail). */
  const pageContext = ref<{ section: string; title: string } | null>(null);

  const libraries = ref<LibraryResponse[]>([]);
  const virtualLibraries = ref<VirtualLibrarySummary[]>([]);
  const queueSummary = ref<QueueTelemetrySummary>({
    active_count: 0,
    downloading_count: 0,
    failed_count: 0,
  });
  const unmatchedCount = ref(0);
  const pendingRequestsCount = ref(0);
  const myPendingRequestsCount = ref(0);
  const activityMonitorEnabled = ref(false);
  const activityMonitors = ref<ActivityMonitorStatusItem[]>([]);
  const healthIssues = ref<SystemHealthIssue[]>([]);
  const sseConnected = ref(false);
  const sseConnecting = ref(false);

  const queueEndpointSupported = ref(true);
  const unmatchedEndpointSupported = ref(true);
  const healthEndpointSupported = ref(true);
  const telemetryInitialized = ref(false);

  let telemetryGeneration = 0;
  let eventSource: EventSource | null = null;
  let sseReconnectTimer: ReturnType<typeof setTimeout> | null = null;
  let sseRetryAttempt = 0;
  let hasConnectedOnce = false;
  let verifyingAuthController: AbortController | null = null;
  let verifyingAuthGen: number | null = null;
  const emitter = new SseEmitter();
  let internalUnsubs: Array<() => void> = [];

  const totalHealthCount = computed(() => healthIssues.value.length);
  const highestHealthSeverity = computed<'err' | 'warn' | null>(() => {
    if (healthIssues.value.some((i) => i.severity === 'error')) return 'err';
    if (healthIssues.value.length > 0) return 'warn';
    return null;
  });

  function healthIssuesForPrefix(prefixes: string[]): SystemHealthIssue[] {
    if (prefixes.length === 0) return [];
    return healthIssues.value.filter(
      (issue) => issue.action_url && prefixes.some((p) => issue.action_url?.startsWith(p)),
    );
  }

  function healthForPrefix(prefixes: string[]): { count: number; tone: 'err' | 'warn' } | null {
    const matched = healthIssuesForPrefix(prefixes);
    if (matched.length === 0) return null;
    const hasErr = matched.some((m) => m.severity === 'error');
    return { count: matched.length, tone: hasErr ? 'err' : 'warn' };
  }

  function toggleCollapsed(): void {
    collapsed.value = !collapsed.value;
  }

  function setMobileDrawer(open: boolean): void {
    mobileDrawerOpen.value = open;
  }

  function setMobileSearch(open: boolean): void {
    mobileSearchOpen.value = open;
  }

  let pageContextPath: string | null = null;
  /** Set by views that own a dynamic Topbar breadcrumb (pass `route.path`); auto-cleared on navigation. */
  function setPageContext(ctx: { section: string; title: string } | null, path: string | null = null): void {
    pageContext.value = ctx;
    pageContextPath = ctx ? path : null;
  }

  function recordRoute(path: string): void {
    if (pageContextPath !== path) pageContext.value = null;
    if (path.startsWith('/settings/')) {
      lastSettingsRoute.value = path;
    } else if (!path.startsWith('/settings') && !path.startsWith('/login') && !path.startsWith('/setup')) {
      lastMainRoute.value = path;
    }
    mobileDrawerOpen.value = false;
    mobileSearchOpen.value = false;
  }

  async function refreshLibraries(): Promise<void> {
    const auth = useAuthStore();
    if (!auth.isAuthenticated || !auth.hasPermission('library.view')) return;
    if (auth.demoPreview) {
      libraries.value = DEMO_LIBRARIES;
      virtualLibraries.value = DEMO_VIRTUAL_LIBRARIES;
      return;
    }
    const gen = telemetryGeneration;
    const [libsResult, vLibsResult] = await Promise.allSettled([
      listLibraries(),
      listVirtualLibraries(),
    ]);
    if (gen !== telemetryGeneration) return;
    if (libsResult.status === 'fulfilled') {
      libraries.value = libsResult.value;
    }
    if (vLibsResult.status === 'fulfilled') {
      virtualLibraries.value = vLibsResult.value;
    }
  }

  async function refreshQueueAndUnmatched(): Promise<void> {
    const auth = useAuthStore();
    if (!auth.isAuthenticated) return;
    if (auth.demoPreview) {
      queueSummary.value = { active_count: 3, downloading_count: 2, failed_count: 0 };
      unmatchedCount.value = 4;
      return;
    }
    const gen = telemetryGeneration;
    if (queueEndpointSupported.value && auth.hasPermission('queue.view')) {
      const res = await getQueueSummary();
      if (gen !== telemetryGeneration) return;
      queueEndpointSupported.value = res.supported;
      queueSummary.value = res.summary;
    }
    if (unmatchedEndpointSupported.value && auth.hasPermission('library.manage')) {
      const res = await getUnmatchedCount();
      if (gen !== telemetryGeneration) return;
      unmatchedEndpointSupported.value = res.supported;
      unmatchedCount.value = res.count;
    }
  }

  async function refreshRequestsSummary(): Promise<void> {
    const auth = useAuthStore();
    if (!auth.isAuthenticated || !auth.hasAnyPermission(['requests.create', 'requests.manage'])) {
      pendingRequestsCount.value = 0;
      myPendingRequestsCount.value = 0;
      return;
    }
    if (auth.demoPreview) {
      pendingRequestsCount.value = 2;
      myPendingRequestsCount.value = 1;
      return;
    }
    const gen = telemetryGeneration;
    try {
      const summary = await getRequestsSummary();
      if (gen !== telemetryGeneration) return;
      pendingRequestsCount.value = summary.pending;
      myPendingRequestsCount.value = summary.my_pending;
    } catch {
      // ignore transient telemetry errors
    }
  }

  async function refreshActivityMonitorStatus(): Promise<void> {
    const auth = useAuthStore();
    if (!auth.isAuthenticated || !auth.hasPermission('queue.view')) {
      activityMonitorEnabled.value = false;
      activityMonitors.value = [];
      return;
    }
    if (auth.demoPreview) {
      activityMonitorEnabled.value = false;
      activityMonitors.value = [];
      return;
    }
    const gen = telemetryGeneration;
    try {
      const status = await getActivityStatus();
      if (gen !== telemetryGeneration) return;
      activityMonitorEnabled.value = status.enabled;
      activityMonitors.value = status.monitors;
    } catch {
      // ignore transient telemetry errors so shell stays responsive
    }
  }

  async function refreshHealth(): Promise<void> {
    const auth = useAuthStore();
    if (!auth.isAuthenticated || !auth.hasPermission('system.settings')) return;
    if (auth.demoPreview) {
      healthIssues.value = [
        {
          id: 'demo-indexer',
          severity: 'warning',
          message: 'One indexer is in temporary backoff.',
          action_url: '/settings/indexers',
        },
      ];
      return;
    }
    const gen = telemetryGeneration;
    if (healthEndpointSupported.value) {
      const res = await getSystemHealthIssues();
      if (gen !== telemetryGeneration) return;
      healthEndpointSupported.value = res.supported;
      healthIssues.value = res.issues;
    }
  }

  function clearSseReconnectTimer(): void {
    if (sseReconnectTimer) {
      clearTimeout(sseReconnectTimer);
      sseReconnectTimer = null;
    }
  }

  function scheduleSseReconnect(gen: number): void {
    if (gen !== telemetryGeneration) return;
    clearSseReconnectTimer();
    const expDelay = Math.min(SSE_MAX_BACKOFF_MS, SSE_BASE_BACKOFF_MS * Math.pow(2, sseRetryAttempt));
    const jitter = Math.floor(Math.random() * Math.min(1_000, expDelay * 0.25));
    sseRetryAttempt = Math.min(sseRetryAttempt + 1, 8);
    sseReconnectTimer = setTimeout(() => {
      sseReconnectTimer = null;
      if (gen !== telemetryGeneration) return;
      connectSse();
    }, expDelay + jitter);
  }

  function canConnectSse(auth: ReturnType<typeof useAuthStore>): boolean {
    return auth.hasAnyPermission([
      'library.view',
      'system.settings',
      'queue.view',
      'requests.create',
      'requests.manage',
      'lists.personal',
    ]);
  }

  async function verifySessionAfterSseErrors(gen: number): Promise<boolean> {
    if (verifyingAuthGen === gen || gen !== telemetryGeneration) return false;
    if (verifyingAuthController) {
      verifyingAuthController.abort();
      verifyingAuthController = null;
    }
    const controller = new AbortController();
    verifyingAuthController = controller;
    verifyingAuthGen = gen;
    try {
      const fresh = await getCurrentUser(controller.signal);
      if (controller.signal.aborted || gen !== telemetryGeneration) return false;
      const auth = useAuthStore();
      auth.syncPrincipal(fresh);
      return canConnectSse(auth);
    } catch (err) {
      if (controller.signal.aborted || gen !== telemetryGeneration) return false;
      if (err instanceof ApiClientError && (err.status === 401 || err.status === 403)) {
        if (!notifyUnauthorized('/api/v1/events')) {
          useAuthStore().handleSessionExpired();
        }
        return false;
      }
      return gen === telemetryGeneration;
    } finally {
      if (verifyingAuthGen === gen) {
        verifyingAuthGen = null;
        verifyingAuthController = null;
      }
    }
  }

  function connectSse(): void {
    const auth = useAuthStore();
    if (
      typeof EventSource === 'undefined' ||
      !auth.isAuthenticated ||
      auth.demoPreview ||
      !canConnectSse(auth)
    ) {
      sseConnected.value = auth.demoPreview;
      sseConnecting.value = false;
      return;
    }
    if (eventSource) return;

    clearSseReconnectTimer();
    const gen = telemetryGeneration;
    sseConnecting.value = true;
    const es = new EventSource(apiUrl('/api/v1/events'), { withCredentials: true });
    eventSource = es;

    es.onopen = () => {
      if (gen !== telemetryGeneration || eventSource !== es) {
        es.close();
        return;
      }
      const isReconnect = hasConnectedOnce;
      hasConnectedOnce = true;
      sseRetryAttempt = 0;
      sseConnected.value = true;
      sseConnecting.value = false;
      if (isReconnect) {
        const reconnectTasks: Array<Promise<unknown>> = [
          refreshLibraries(),
          refreshQueueAndUnmatched(),
          refreshRequestsSummary(),
          refreshActivityMonitorStatus(),
          refreshHealth(),
        ];
        if (auth.hasPermission('system.settings')) {
          reconnectTasks.push(useJobsStore().hydrateRunning());
        }
        void Promise.all(reconnectTasks);
      } else if (auth.hasPermission('system.settings')) {
        void useJobsStore().hydrateRunning();
      }
    };

    es.onerror = () => {
      if (gen !== telemetryGeneration || eventSource !== es) return;
      sseConnected.value = false;
      // Explicitly manage reconnection whenever EventSource closes (e.g. 502/503/401/restart)
      // or errors repeatedly so the stream never gets stuck permanently closed.
      const closed = es.readyState === EventSource.CLOSED;
      if (closed || sseRetryAttempt >= 1) {
        es.close();
        if (eventSource === es) eventSource = null;
        sseConnecting.value = false;
        void verifySessionAfterSseErrors(gen).then((shouldReconnect) => {
          if (shouldReconnect) scheduleSseReconnect(gen);
        });
      } else {
        sseConnecting.value = true;
        sseRetryAttempt += 1;
      }
    };

    const handleQueueRefresh = () => {
      void refreshQueueAndUnmatched();
    };
    const handleLibraryRefresh = useDebounceFn(() => {
      void refreshLibraries();
      void refreshQueueAndUnmatched();
    }, 1500);
    const handleHealthRefresh = () => {
      void refreshHealth();
    };
    const handleRequestsRefresh = useDebounceFn(() => {
      void refreshRequestsSummary();
    }, 400);
    const handleActivityRefresh = useDebounceFn(() => {
      void refreshActivityMonitorStatus();
    }, 800);

    // Fan every typed domain event out to view subscribers (useSseEvent).
    for (const name of SSE_EVENT_NAMES) {
      es.addEventListener(name, (ev) => {
        if (gen !== telemetryGeneration) return;
        const payload = parseSsePayload(String((ev as MessageEvent).data ?? '{}'));
        if (payload) emitter.emit(name, payload as never);
      });
    }

    internalUnsubs.forEach((off) => off());
    internalUnsubs = [
      emitter.on('queue.updated', handleQueueRefresh),
      emitter.on('download.imported', handleLibraryRefresh),
      emitter.on('download.failed', handleQueueRefresh),
      emitter.on('media.updated', handleLibraryRefresh),
      emitter.on('job.completed', handleLibraryRefresh),
      emitter.on('health.updated', handleHealthRefresh),
      emitter.on('request.created', handleRequestsRefresh),
      emitter.on('request.updated', handleRequestsRefresh),
      emitter.on('activity.updated', handleActivityRefresh),
      emitter.on('system.resync', () => {
        handleLibraryRefresh();
        handleHealthRefresh();
        handleRequestsRefresh();
        void refreshActivityMonitorStatus();
      }),
    ];
  }

  /** Subscribe to a typed SSE domain event; returns an unsubscribe function. */
  function onEvent<K extends SseEventName>(name: K, handler: SseHandler<K>): () => void {
    return emitter.on(name, handler);
  }

  function disconnectSse(): void {
    clearSseReconnectTimer();
    if (verifyingAuthController) {
      verifyingAuthController.abort();
      verifyingAuthController = null;
    }
    verifyingAuthGen = null;
    sseRetryAttempt = 0;
    hasConnectedOnce = false;
    if (eventSource) {
      eventSource.close();
      eventSource = null;
    }
    internalUnsubs.forEach((off) => off());
    internalUnsubs = [];
    sseConnected.value = false;
    sseConnecting.value = false;
  }

  const visibility = useDocumentVisibility();

  const queuePoll = useIntervalFn(
    () => {
      if (visibility.value === 'visible') {
        void refreshQueueAndUnmatched();
      }
    },
    15_000,
    { immediate: false },
  );

  const healthPoll = useIntervalFn(
    () => {
      if (visibility.value === 'visible') {
        void refreshHealth();
      }
    },
    60_000,
    { immediate: false },
  );

  async function initShellTelemetry(): Promise<void> {
    if (telemetryInitialized.value) return;
    telemetryInitialized.value = true;
    const gen = ++telemetryGeneration;
    await Promise.all([
      refreshLibraries(),
      refreshQueueAndUnmatched(),
      refreshRequestsSummary(),
      refreshActivityMonitorStatus(),
      refreshHealth(),
    ]);
    // Abort startup if teardownShellTelemetry() ran while initial requests were in flight.
    if (gen !== telemetryGeneration || !telemetryInitialized.value) return;
    connectSse();
    queuePoll.resume();
    healthPoll.resume();
  }

  function teardownShellTelemetry(): void {
    telemetryGeneration += 1;
    telemetryInitialized.value = false;
    disconnectSse();
    queuePoll.pause();
    healthPoll.pause();
    queueEndpointSupported.value = true;
    unmatchedEndpointSupported.value = true;
    healthEndpointSupported.value = true;
    libraries.value = [];
    virtualLibraries.value = [];
    healthIssues.value = [];
    queueSummary.value = { active_count: 0, downloading_count: 0, failed_count: 0 };
    unmatchedCount.value = 0;
    pendingRequestsCount.value = 0;
    myPendingRequestsCount.value = 0;
    activityMonitorEnabled.value = false;
    activityMonitors.value = [];
    lastMainRoute.value = '/';
    lastSettingsRoute.value = '';
    settingsFilterQuery.value = '';
    pageContext.value = null;
    pageContextPath = null;
    mobileDrawerOpen.value = false;
    mobileSearchOpen.value = false;
  }

  return {
    collapsed,
    mobileDrawerOpen,
    mobileSearchOpen,
    lastMainRoute,
    lastSettingsRoute,
    settingsFilterQuery,
    pageContext,
    setPageContext,
    libraries,
    virtualLibraries,
    queueSummary,
    unmatchedCount,
    pendingRequestsCount,
    myPendingRequestsCount,
    activityMonitorEnabled,
    activityMonitors,
    healthIssues,
    totalHealthCount,
    highestHealthSeverity,
    sseConnected,
    sseConnecting,
    telemetryInitialized,
    healthIssuesForPrefix,
    healthForPrefix,
    toggleCollapsed,
    setMobileDrawer,
    setMobileSearch,
    recordRoute,
    refreshLibraries,
    refreshQueueAndUnmatched,
    refreshRequestsSummary,
    refreshActivityMonitorStatus,
    refreshHealth,
    connectSse,
    disconnectSse,
    onEvent,
    initShellTelemetry,
    teardownShellTelemetry,
  };
});

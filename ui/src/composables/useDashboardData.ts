/**
 * Composable for operator Dashboard data loading, SSE live refresh, and quick actions (`DashboardView.vue`).
 *
 * Owns parallel dashboard widget fetching with `AbortController` + sequence guards, debounced SSE
 * refresh timers, onboarding checklist loading, quick request approval, Plex Watchlist sync, and
 * `Scan All` execution. Does *not* own modal state or widget layout (handled by `DashboardView.vue`).
 */
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import type { ChecklistItem } from '@/components/dashboard/DashboardCustomizeBar.vue';
import { getQueue, listDownloadClients, listIndexers, type QueueEntryResponse } from '@/api/acquisition';
import {
  getDashboard,
  getDiscoverShelves,
  getWantedCutoff,
  getWantedMissing,
  type DashboardResponse,
  type DiscoverEntryResponse,
  type WantedItemResponse,
} from '@/api/dashboard';
import { listMediaServers } from '@/api/integrations';
import { browseLibrary, scanAllLibraries, type BrowseTargetCardResponse } from '@/api/libraries';
import {
  approveRequest,
  listRequests,
  type MediaRequestResponse,
} from '@/api/requests';
import { getMetadataSettings } from '@/api/settings';
import {
  getDiskSpace,
  listSchedules,
  type DiskSpaceResponse,
  type JobScheduleResponse,
} from '@/api/system';
import {
  getAccountPlexStatus,
  listWatchlist,
  syncPlexWatchlist,
  type PlexAccountLinkStatusResponse,
  type WatchlistItemResponse,
} from '@/api/watchlist';
import { useSseEvent } from '@/composables/useSseEvent';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useDashboardStore } from '@/stores/dashboard';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';
import { useToastStore } from '@/stores/toasts';

export function useDashboardData() {
  const auth = useAuthStore();
  const shell = useShellStore();
  const jobs = useJobsStore();
  const dashStore = useDashboardStore();
  const toasts = useToastStore();

  const loading = ref(true);
  const scanningAll = ref(false);
  const actionError = ref<string | null>(null);

  const dashboard = ref<DashboardResponse | null>(null);
  const queue = ref<QueueEntryResponse[]>([]);
  const missingItems = ref<WantedItemResponse[]>([]);
  const missingTotal = ref<number | null>(null);
  const cutoffItems = ref<WantedItemResponse[]>([]);
  const cutoffTotal = ref<number | null>(null);
  const recentItems = ref<BrowseTargetCardResponse[]>([]);
  const discoverItems = ref<DiscoverEntryResponse[]>([]);
  const watchlistItems = ref<WatchlistItemResponse[]>([]);
  const plexStatus = ref<PlexAccountLinkStatusResponse | null>(null);
  const syncingPlexWatchlist = ref(false);
  const pendingRequests = ref<MediaRequestResponse[]>([]);
  const approvingRequestId = ref<string | null>(null);
  const diskSpaces = ref<DiskSpaceResponse[]>([]);
  const schedules = ref<JobScheduleResponse[]>([]);

  const recentFilter = ref<'all' | 'movie' | 'tv'>('all');
  const discoverShelf = ref<'trending' | 'tv'>('trending');
  const checklist = ref<ChecklistItem[]>([]);

  const canManageLibrary = computed(() => auth.hasPermission('library.manage') && auth.canWrite);
  const canManageSystem = computed(() => auth.hasPermission('system.settings'));
  const canViewQueue = computed(() => auth.hasPermission('queue.view'));
  const canViewCalendar = computed(() => auth.hasPermission('calendar.view'));
  const canManageRequests = computed(() => auth.canManageRequests);
  const canAccessRequests = computed(() => auth.hasAnyPermission(['requests.create', 'requests.manage']));

  const visibleWidgets = computed(() =>
    dashStore.enabledWidgets.filter((w) => {
      if (w.id === 'requests' && !canAccessRequests.value) return false;
      return true;
    }),
  );

  const queueSpeedBps = computed(() =>
    queue.value.reduce((acc, e) => acc + (e.item.download_speed_bps || 0), 0),
  );

  const filteredRecent = computed(() => {
    if (recentFilter.value === 'all') return recentItems.value.slice(0, 12);
    if (recentFilter.value === 'movie') return recentItems.value.filter((i) => i.media_type === 'movie').slice(0, 12);
    return recentItems.value.filter((i) => i.media_type !== 'movie').slice(0, 12);
  });

  const showChecklist = computed(
    () =>
      canManageSystem.value &&
      !dashStore.checklistDismissed &&
      checklist.value.length > 0 &&
      checklist.value.some((item) => !item.done),
  );

  let dashboardAbort: AbortController | null = null;
  let dashboardLoadSeq = 0;
  let discoverSeq = 0;
  let queueAbort: AbortController | null = null;
  let sseRefreshTimer: ReturnType<typeof setTimeout> | null = null;
  let queueRefreshTimer: ReturnType<typeof setTimeout> | null = null;
  let unmounted = false;

  async function loadDashboardData(options: { includeDiscover?: boolean } = {}): Promise<void> {
    const canViewLibrary = auth.hasPermission('library.view');
    const includeDiscover = (options.includeDiscover ?? true) && canViewLibrary;
    if (dashboardAbort) dashboardAbort.abort();
    const controller = new AbortController();
    dashboardAbort = controller;
    const seq = ++dashboardLoadSeq;
    const signal = controller.signal;

    loading.value = !dashboard.value;
    actionError.value = null;
    const tasks = [
      canViewLibrary ? getDashboard(signal) : Promise.resolve(null),
      auth.hasPermission('queue.view') ? getQueue(signal) : Promise.resolve([] as QueueEntryResponse[]),
      canViewLibrary ? getWantedMissing({ page: 1, page_size: 10 }, signal) : Promise.resolve(null),
      canViewLibrary ? getWantedCutoff({ page: 1, page_size: 10 }, signal) : Promise.resolve(null),
      canViewLibrary
        ? browseLibrary({ page: 1, page_size: 18, sort_by: 'added', sort_dir: 'desc' }, signal)
        : Promise.resolve(null),
      includeDiscover
        ? getDiscoverShelves({ shelf: discoverShelf.value }, signal)
        : Promise.resolve(null),
      canManageSystem.value ? getDiskSpace() : Promise.resolve([] as DiskSpaceResponse[]),
      canManageSystem.value ? listSchedules() : Promise.resolve([] as JobScheduleResponse[]),
      canViewLibrary ? listWatchlist({ page: 1, page_size: 20 }, signal) : Promise.resolve(null),
      canAccessRequests.value
        ? listRequests(
            {
              mine: !auth.hasPermission('requests.manage'),
              status: auth.hasPermission('requests.manage') ? 'pending' : undefined,
              page: 1,
              page_size: 6,
            },
            signal,
          )
        : Promise.resolve(null),
    ] as const;

    const [dashRes, queueRes, missRes, cutRes, recRes, discRes, diskRes, schedRes, wlRes, reqRes] =
      await Promise.allSettled(tasks);

    if (signal.aborted || seq !== dashboardLoadSeq || unmounted) return;

    if (dashRes.status === 'fulfilled' && dashRes.value !== null) {
      dashboard.value = dashRes.value;
    } else if (dashRes.status === 'rejected' && canViewLibrary && !dashboard.value) {
      actionError.value = errorMessage(dashRes.reason, 'Failed to load dashboard summary.');
    }
    if (queueRes.status === 'fulfilled') queue.value = queueRes.value;
    if (missRes.status === 'fulfilled' && missRes.value !== null) {
      missingItems.value = missRes.value.items;
      missingTotal.value = missRes.value.total;
    }
    if (cutRes.status === 'fulfilled' && cutRes.value !== null) {
      cutoffItems.value = cutRes.value.items;
      cutoffTotal.value = cutRes.value.total;
    }
    if (recRes.status === 'fulfilled' && recRes.value !== null) recentItems.value = recRes.value.items;
    if (discRes.status === 'fulfilled' && discRes.value !== null) discoverItems.value = discRes.value;
    if (diskRes.status === 'fulfilled') diskSpaces.value = diskRes.value;
    if (schedRes.status === 'fulfilled') schedules.value = schedRes.value;
    if (wlRes.status === 'fulfilled' && wlRes.value !== null) watchlistItems.value = wlRes.value.items;
    if (reqRes.status === 'fulfilled' && reqRes.value !== null) pendingRequests.value = reqRes.value.items;

    loading.value = false;
  }

  function scheduleSseDashboardRefresh(): void {
    if (sseRefreshTimer !== null) clearTimeout(sseRefreshTimer);
    sseRefreshTimer = setTimeout(() => {
      sseRefreshTimer = null;
      void loadDashboardData({ includeDiscover: false });
    }, 250);
  }

  function scheduleSseQueueRefresh(): void {
    if (!auth.hasPermission('queue.view')) return;
    if (queueRefreshTimer !== null) clearTimeout(queueRefreshTimer);
    queueRefreshTimer = setTimeout(() => {
      queueRefreshTimer = null;
      if (unmounted) return;
      if (queueAbort) queueAbort.abort();
      const controller = new AbortController();
      queueAbort = controller;
      void getQueue(controller.signal)
        .then((q) => {
          if (!controller.signal.aborted && !unmounted) {
            queue.value = q;
          }
        })
        .catch(() => {});
    }, 250);
  }

  async function loadChecklist(): Promise<void> {
    if (!canManageSystem.value || dashStore.checklistDismissed) return;
    const [metaRes, clientRes, idxRes, srvRes] = await Promise.allSettled([
      getMetadataSettings(),
      listDownloadClients(),
      listIndexers(),
      listMediaServers(),
    ]);
    checklist.value = [
      {
        key: 'tmdb',
        label: 'TMDB Metadata',
        to: '/settings/metadata',
        done:
          metaRes.status === 'fulfilled' &&
          (metaRes.value.tmdb_mode
            ? metaRes.value.tmdb_mode !== 'disabled'
            : metaRes.value.has_tmdb_api_key),
      },
      { key: 'libraries', label: 'Libraries', to: '/settings/libraries', done: shell.libraries.length > 0 },
      { key: 'clients', label: 'Download Clients', to: '/settings/downloads', done: clientRes.status === 'fulfilled' && clientRes.value.length > 0 },
      { key: 'indexers', label: 'Indexers', to: '/settings/indexers', done: idxRes.status === 'fulfilled' && idxRes.value.length > 0 },
      { key: 'servers', label: 'Media Servers', to: '/settings/media-servers', done: srvRes.status === 'fulfilled' && srvRes.value.length > 0 },
    ];
  }

  async function switchDiscoverKind(shelf: 'trending' | 'tv'): Promise<void> {
    discoverShelf.value = shelf;
    const seq = ++discoverSeq;
    try {
      const items = await getDiscoverShelves({ shelf });
      if (seq !== discoverSeq || unmounted) return;
      discoverItems.value = items;
    } catch {
      if (seq !== discoverSeq || unmounted) return;
      discoverItems.value = [];
    }
  }

  async function handleScanAll(): Promise<void> {
    if (!canManageLibrary.value || scanningAll.value) return;
    scanningAll.value = true;
    actionError.value = null;
    try {
      const res = await scanAllLibraries();
      jobs.track(String(res.job_id), 'library_scan_all');
      toasts.info('Library scan queued', 'Scanning all libraries in the background.');
    } catch (err) {
      const msg = errorMessage(err, 'Failed to start library scan.');
      actionError.value = msg;
      toasts.error('Scan failed to start', msg);
    } finally {
      scanningAll.value = false;
    }
  }

  async function handleQuickApprove(req: MediaRequestResponse): Promise<void> {
    if (!canManageRequests.value) return;
    approvingRequestId.value = String(req.id);
    try {
      await approveRequest(String(req.id), {});
      toasts.success('Request approved', req.title);
      void shell.refreshRequestsSummary();
      await loadDashboardData({ includeDiscover: false });
    } catch (err) {
      const msg = errorMessage(err, 'Failed to approve request.');
      actionError.value = msg;
      toasts.error('Approval failed', msg);
    } finally {
      approvingRequestId.value = null;
    }
  }

  async function loadPlexStatus(): Promise<void> {
    try {
      plexStatus.value = await getAccountPlexStatus();
    } catch {
      plexStatus.value = null;
    }
  }

  async function handleSyncPlexWatchlist(): Promise<void> {
    if (syncingPlexWatchlist.value) return;
    syncingPlexWatchlist.value = true;
    try {
      await syncPlexWatchlist();
      toasts.info('Plex Watchlist sync queued');
    } catch (err) {
      toasts.error('Plex Watchlist sync failed', errorMessage(err, 'Could not trigger Plex sync.'));
    } finally {
      syncingPlexWatchlist.value = false;
    }
  }

  onMounted(() => {
    if (auth.isRequesterMode) return;
    dashStore.hydrateFromPreferences();
    void loadDashboardData({ includeDiscover: true });
    void loadChecklist();
    void loadPlexStatus();
  });

  onBeforeUnmount(() => {
    unmounted = true;
    if (sseRefreshTimer !== null) {
      clearTimeout(sseRefreshTimer);
      sseRefreshTimer = null;
    }
    if (queueRefreshTimer !== null) {
      clearTimeout(queueRefreshTimer);
      queueRefreshTimer = null;
    }
    if (dashboardAbort) {
      dashboardAbort.abort();
      dashboardAbort = null;
    }
    if (queueAbort) {
      queueAbort.abort();
      queueAbort = null;
    }
  });

  useSseEvent('media.updated', () => {
    if (!auth.isRequesterMode) scheduleSseDashboardRefresh();
  });
  useSseEvent('download.imported', () => {
    if (!auth.isRequesterMode) scheduleSseDashboardRefresh();
  });
  useSseEvent('queue.updated', () => {
    if (!auth.isRequesterMode) scheduleSseQueueRefresh();
  });
  useSseEvent('request.created', () => {
    if (!auth.isRequesterMode) scheduleSseDashboardRefresh();
  });
  useSseEvent('request.updated', () => {
    if (!auth.isRequesterMode) scheduleSseDashboardRefresh();
  });
  useSseEvent('watchlist.updated', () => {
    if (!auth.isRequesterMode) {
      scheduleSseDashboardRefresh();
      void loadPlexStatus();
    }
  });

  return {
    auth,
    shell,
    jobs,
    dashStore,
    loading,
    scanningAll,
    actionError,
    dashboard,
    queue,
    missingItems,
    missingTotal,
    cutoffItems,
    cutoffTotal,
    filteredRecent,
    discoverItems,
    watchlistItems,
    plexStatus,
    syncingPlexWatchlist,
    pendingRequests,
    approvingRequestId,
    diskSpaces,
    schedules,
    recentFilter,
    discoverShelf,
    checklist,
    canManageLibrary,
    canManageSystem,
    canViewQueue,
    canViewCalendar,
    canManageRequests,
    visibleWidgets,
    queueSpeedBps,
    showChecklist,
    loadDashboardData,
    switchDiscoverKind,
    handleScanAll,
    handleQuickApprove,
    handleSyncPlexWatchlist,
  };
}

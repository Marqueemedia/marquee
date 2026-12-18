<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { RouterLink, useRouter } from 'vue-router';
import {
  AlertTriangle,
  ArrowRight,
  Check,
  Loader2,
  Plus,
  RefreshCw,
  SlidersHorizontal,
  X,
} from 'lucide-vue-next';
import DashboardActivityWidgets from '@/components/dashboard/DashboardActivityWidgets.vue';
import DashboardCustomizeBar, {
  type ChecklistItem,
} from '@/components/dashboard/DashboardCustomizeBar.vue';
import DashboardKpiStrip from '@/components/dashboard/DashboardKpiStrip.vue';
import DashboardMediaShelves from '@/components/dashboard/DashboardMediaShelves.vue';
import DashboardWidgetFrame from '@/components/dashboard/DashboardWidgetFrame.vue';
import RequesterDashboardView from '@/components/dashboard/RequesterDashboardView.vue';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import CommandBar from '@/components/primitives/CommandBar.vue';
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
import { listMediaServers, listNotificationChannels } from '@/api/integrations';
import { browseLibrary, scanAllLibraries, type BrowseTargetCardResponse } from '@/api/libraries';
import type { MediaLookupResult } from '@/api/media';
import {
  approveRequest,
  listRequests,
  type MediaRequestResponse,
} from '@/api/requests';
import {
  getAccountPlexStatus,
  listWatchlist,
  syncPlexWatchlist,
  type PlexAccountLinkStatusResponse,
  type WatchlistItemResponse,
} from '@/api/watchlist';
import { getMetadataSettings } from '@/api/settings';
import {
  getDiskSpace,
  listSchedules,
  type DiskSpaceResponse,
  type JobScheduleResponse,
} from '@/api/system';
import { useSseEvent } from '@/composables/useSseEvent';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useDashboardStore } from '@/stores/dashboard';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';
import { useToastStore } from '@/stores/toasts';

const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();
const jobs = useJobsStore();
const dashStore = useDashboardStore();
const toasts = useToastStore();

const loading = ref(true);
const scanningAll = ref(false);
const actionError = ref<string | null>(null);
const addModalOpen = ref(false);
const addModalSeed = ref<{
  mediaType?: 'movie' | 'series' | 'anime';
  query?: string;
  tmdbId?: number;
  selection?: MediaLookupResult;
}>({});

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

const requestModal = ref<{
  open: boolean;
  mediaType: 'movie' | 'series' | 'anime';
  tmdbId: number;
  title: string;
  year: number | null;
  posterUrl: string | null;
  inWatchlist: boolean;
}>({
  open: false,
  mediaType: 'movie',
  tmdbId: 0,
  title: '',
  year: null,
  posterUrl: null,
  inWatchlist: false,
});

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
let sseRefreshTimer: ReturnType<typeof setTimeout> | null = null;
let queueRefreshTimer: ReturnType<typeof setTimeout> | null = null;

async function loadDashboardData(options: { includeDiscover?: boolean } = {}): Promise<void> {
  const includeDiscover = options.includeDiscover ?? true;
  if (dashboardAbort) dashboardAbort.abort();
  const controller = new AbortController();
  dashboardAbort = controller;
  const seq = ++dashboardLoadSeq;
  const signal = controller.signal;

  loading.value = !dashboard.value;
  const tasks = [
    getDashboard(signal),
    auth.hasPermission('queue.view') ? getQueue(signal) : Promise.resolve([] as QueueEntryResponse[]),
    getWantedMissing({ page: 1, page_size: 10 }, signal),
    getWantedCutoff({ page: 1, page_size: 10 }, signal),
    browseLibrary({ page: 1, page_size: 18, sort_by: 'added', sort_dir: 'desc' }, signal),
    includeDiscover
      ? getDiscoverShelves({ shelf: discoverShelf.value }, signal)
      : Promise.resolve(null),
    canManageSystem.value ? getDiskSpace() : Promise.resolve([] as DiskSpaceResponse[]),
    canManageSystem.value ? listSchedules() : Promise.resolve([] as JobScheduleResponse[]),
    listWatchlist({ page: 1, page_size: 20 }, signal),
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

  if (signal.aborted || seq !== dashboardLoadSeq) return;

  if (dashRes.status === 'fulfilled') dashboard.value = dashRes.value;
  if (queueRes.status === 'fulfilled') queue.value = queueRes.value;
  if (missRes.status === 'fulfilled') {
    missingItems.value = missRes.value.items;
    missingTotal.value = missRes.value.total;
  }
  if (cutRes.status === 'fulfilled') {
    cutoffItems.value = cutRes.value.items;
    cutoffTotal.value = cutRes.value.total;
  }
  if (recRes.status === 'fulfilled') recentItems.value = recRes.value.items;
  if (discRes.status === 'fulfilled' && discRes.value !== null) discoverItems.value = discRes.value;
  if (diskRes.status === 'fulfilled') diskSpaces.value = diskRes.value;
  if (schedRes.status === 'fulfilled') schedules.value = schedRes.value;
  if (wlRes.status === 'fulfilled') watchlistItems.value = wlRes.value.items;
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
    void getQueue()
      .then((q) => {
        queue.value = q;
      })
      .catch(() => {});
  }, 250);
}

async function loadChecklist(): Promise<void> {
  if (!canManageSystem.value || dashStore.checklistDismissed) return;
  const [metaRes, clientRes, idxRes, srvRes, notifRes] = await Promise.allSettled([
    getMetadataSettings(),
    listDownloadClients(),
    listIndexers(),
    listMediaServers(),
    listNotificationChannels(),
  ]);
  checklist.value = [
    { key: 'tmdb', label: 'TMDB Metadata', to: '/settings/metadata', done: metaRes.status === 'fulfilled' && metaRes.value.has_tmdb_api_key },
    { key: 'libraries', label: 'Libraries', to: '/settings/libraries', done: shell.libraries.length > 0 },
    { key: 'clients', label: 'Download Clients', to: '/settings/downloads', done: clientRes.status === 'fulfilled' && clientRes.value.length > 0 },
    { key: 'indexers', label: 'Indexers', to: '/settings/indexers', done: idxRes.status === 'fulfilled' && idxRes.value.length > 0 },
    { key: 'servers', label: 'Media Servers', to: '/settings/media-servers', done: srvRes.status === 'fulfilled' && srvRes.value.length > 0 },
    { key: 'notifications', label: 'Notifications', to: '/settings/notifications', done: notifRes.status === 'fulfilled' && notifRes.value.length > 0 },
  ];
}

async function switchDiscoverKind(shelf: 'trending' | 'tv'): Promise<void> {
  discoverShelf.value = shelf;
  try {
    discoverItems.value = await getDiscoverShelves({ shelf });
  } catch {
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

function openAddTitle(seed?: {
  mediaType?: 'movie' | 'series' | 'anime';
  query?: string;
  tmdbId?: number;
  selection?: MediaLookupResult;
}): void {
  addModalSeed.value = seed ?? {};
  addModalOpen.value = true;
}

function handleDiscoverSelect(entry: DiscoverEntryResponse): void {
  if (entry.in_library && entry.media_item_id) {
    void router.push(`/media/${entry.media_item_id}`);
    return;
  }
  const mediaType: 'movie' | 'series' = entry.media_type === 'tv' ? 'series' : 'movie';
  const year = entry.release_date ? Number(entry.release_date.slice(0, 4)) || null : entry.year ?? null;
  if (canManageLibrary.value) {
    openAddTitle({
      mediaType,
      query: entry.title,
      tmdbId: entry.tmdb_id,
      selection: {
        media_type: mediaType,
        title: entry.title,
        year,
        overview: entry.overview ?? null,
        poster_url: entry.poster_url ?? null,
        tmdb_id: entry.tmdb_id,
        tvdb_id: null,
        imdb_id: null,
        local_media_item_id: entry.media_item_id ?? null,
      },
    });
    return;
  }
  if (auth.canCreateRequests) {
    requestModal.value = {
      open: true,
      mediaType,
      tmdbId: entry.tmdb_id,
      title: entry.title,
      year,
      posterUrl: entry.poster_url ?? null,
      inWatchlist: entry.in_watchlist,
    };
  }
}

function handleWatchlistSelect(item: WatchlistItemResponse): void {
  if (item.in_library && item.media_item_id) {
    void router.push(`/media/${item.media_item_id}`);
    return;
  }
  if (canManageLibrary.value) {
    openAddTitle({
      mediaType: item.media_type,
      query: item.title,
      tmdbId: item.tmdb_id,
      selection: {
        media_type: item.media_type,
        title: item.title,
        year: item.year ?? null,
        overview: null,
        poster_url: item.poster_url ?? null,
        tmdb_id: item.tmdb_id,
        tvdb_id: item.tvdb_id ?? null,
        imdb_id: item.imdb_id ?? null,
        local_media_item_id: item.media_item_id ?? null,
      },
    });
    return;
  }
  if (auth.canCreateRequests) {
    requestModal.value = {
      open: true,
      mediaType: item.media_type,
      tmdbId: item.tmdb_id,
      title: item.title,
      year: item.year ?? null,
      posterUrl: item.poster_url ?? null,
      inWatchlist: true,
    };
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
</script>

<template>
  <RequesterDashboardView v-if="auth.isRequesterMode" />

  <div v-else class="space-y-5 min-w-0">
    <CommandBar
      :metrics="
        dashboard
          ? [
              { label: `${dashboard.total_targets} targets` },
              { label: `${dashboard.active_downloads} active`, tone: dashboard.active_downloads > 0 ? 'accent' : 'muted' },
            ]
          : []
      "
    >
      <template #actions>
        <button
          v-if="canManageLibrary"
          type="button"
          class="btn"
          :disabled="scanningAll"
          @click="handleScanAll"
        >
          <Loader2 v-if="scanningAll" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Scan All</span>
        </button>

        <button
          v-if="canManageLibrary"
          type="button"
          class="btn btn-primary"
          @click="openAddTitle()"
        >
          <Plus class="h-3.5 w-3.5" />
          <span>Add Title</span>
        </button>

        <button
          type="button"
          class="btn"
          :class="dashStore.customizeMode ? 'border-accent bg-obi text-fg' : ''"
          @click="dashStore.customizeMode = !dashStore.customizeMode"
        >
          <SlidersHorizontal class="h-3.5 w-3.5" />
          <span>{{ dashStore.customizeMode ? 'Done' : 'Customize' }}</span>
        </button>
      </template>

      <template v-if="jobs.activeScans.length > 0" #banner>
        <div
          v-for="scan in jobs.activeScans"
          :key="scan.jobId"
          class="border border-accent/40 bg-obi px-3 py-2 rounded-ui space-y-1"
        >
          <div class="flex items-center justify-between gap-2 font-mono text-xs">
            <span class="text-fg truncate">{{ scan.message || 'Scanning libraries…' }}</span>
            <span v-if="scan.total > 0" class="tabular-nums text-muted shrink-0">
              {{ scan.current }} / {{ scan.total }}
            </span>
          </div>
          <div class="h-1 w-full bg-chip rounded-[1px] overflow-hidden">
            <div
              class="h-full bg-accent transition-all"
              :style="{ width: `${scan.total > 0 ? Math.min(100, Math.round((scan.current / scan.total) * 100)) : 35}%` }"
            />
          </div>
        </div>
      </template>
    </CommandBar>

    <div
      v-if="actionError"
      role="alert"
      class="flex items-center justify-between gap-2 border border-err/40 bg-err-soft px-3.5 py-2 text-xs text-err rounded-ui"
    >
      <span>{{ actionError }}</span>
      <button
        type="button"
        class="p-1 text-err/80 hover:text-err cursor-pointer"
        aria-label="Dismiss error"
        @click="actionError = null"
      >
        <X class="h-3.5 w-3.5" />
      </button>
    </div>

    <DashboardCustomizeBar
      :show-checklist="showChecklist"
      :checklist="checklist"
    />

    <div
      v-if="loading && !dashboard"
      data-dashboard-skeleton
      role="status"
      aria-label="Loading dashboard"
      class="space-y-4"
    >
      <span class="sr-only">Loading dashboard…</span>
      <div class="grid grid-cols-2 lg:grid-cols-4 gap-3">
        <div
          v-for="n in 4"
          :key="`kpi-sk-${n}`"
          class="rounded-ui border border-border bg-card p-3.5 space-y-2.5"
        >
          <div class="skeleton h-3 w-20 rounded" />
          <div class="skeleton h-6 w-24 rounded" />
          <div class="skeleton h-2.5 w-28 rounded" />
        </div>
      </div>
      <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
        <div
          v-for="n in 2"
          :key="`widget-sk-${n}`"
          class="rounded-ui border border-border bg-card overflow-hidden"
        >
          <div class="border-b border-border bg-obi px-4 py-2.5">
            <div class="skeleton h-3 w-32 rounded" />
          </div>
          <div class="p-4 space-y-3">
            <div class="skeleton h-10 w-full rounded-ui" />
            <div class="skeleton h-10 w-full rounded-ui" />
            <div class="skeleton h-10 w-4/5 rounded-ui" />
          </div>
        </div>
      </div>
    </div>

    <div v-else class="grid grid-cols-1 lg:grid-cols-2 gap-4 items-stretch">
      <DashboardWidgetFrame
        v-for="(widget, idx) in visibleWidgets"
        :key="widget.id"
        :title="widget.title"
        :title-to="widget.id === 'discover' ? '/discover' : widget.id === 'requests' ? '/requests' : null"
        :width="widget.width"
        :customize-mode="dashStore.customizeMode"
        :can-move-up="idx > 0"
        :can-move-down="idx < visibleWidgets.length - 1"
        @move-up="dashStore.moveWidget(widget.id, -1)"
        @move-down="dashStore.moveWidget(widget.id, 1)"
        @toggle-width="dashStore.toggleWidth(widget.id)"
        @hide="dashStore.setEnabled(widget.id, false)"
      >
        <template #header-actions>
          <RouterLink
            v-if="widget.id === 'requests'"
            to="/requests"
            class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline"
          >
            <span>All Requests</span>
            <ArrowRight class="h-3 w-3" />
          </RouterLink>
          <div
            v-else-if="widget.id === 'watchlist'"
            class="flex items-center gap-2 shrink-0"
          >
            <RouterLink
              v-if="plexStatus?.token_stale"
              to="/account/profile"
              class="inline-flex items-center gap-1 font-mono text-[11px] text-warn hover:underline"
            >
              <AlertTriangle class="h-3 w-3" />
              <span>Reconnect Plex</span>
            </RouterLink>
            <button
              v-else-if="plexStatus?.has_token"
              type="button"
              class="inline-flex items-center gap-1 border border-border bg-card px-2 py-0.5 font-mono text-[11px] text-fg hover:border-border-strong rounded-ui cursor-pointer"
              :disabled="syncingPlexWatchlist"
              @click="handleSyncPlexWatchlist"
            >
              <RefreshCw class="h-3 w-3" :class="{ 'animate-spin': syncingPlexWatchlist }" />
              <span>{{ syncingPlexWatchlist ? 'Syncing…' : 'Sync Plex' }}</span>
            </button>
            <RouterLink
              to="/discover"
              class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline"
            >
              <span>Discover</span>
              <ArrowRight class="h-3 w-3" />
            </RouterLink>
          </div>
          <RouterLink
            v-else-if="widget.id === 'upcoming' && canViewCalendar"
            to="/calendar"
            class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline"
          >
            <span>Calendar</span>
            <ArrowRight class="h-3 w-3" />
          </RouterLink>
          <RouterLink
            v-else-if="widget.id === 'queue' && canViewQueue"
            to="/queue"
            class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline"
          >
            <span>Full Queue</span>
            <ArrowRight class="h-3 w-3" />
          </RouterLink>
          <RouterLink
            v-else-if="widget.id === 'triage'"
            to="/wanted"
            class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline"
          >
            <span>Wanted</span>
            <ArrowRight class="h-3 w-3" />
          </RouterLink>
          <div v-else-if="widget.id === 'discover'" class="flex items-center gap-1">
            <button
              type="button"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border rounded-chip cursor-pointer"
              :class="discoverShelf === 'trending' ? 'border-border-strong bg-card text-fg' : 'border-transparent text-muted hover:text-fg'"
              @click="switchDiscoverKind('trending')"
            >
              Movies
            </button>
            <button
              type="button"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border rounded-chip cursor-pointer"
              :class="discoverShelf === 'tv' ? 'border-border-strong bg-card text-fg' : 'border-transparent text-muted hover:text-fg'"
              @click="switchDiscoverKind('tv')"
            >
              TV Shows
            </button>
          </div>
          <div v-else-if="widget.id === 'recent'" class="flex items-center gap-1">
            <button
              v-for="tab in (['all', 'movie', 'tv'] as const)"
              :key="tab"
              type="button"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border rounded-chip cursor-pointer"
              :class="recentFilter === tab ? 'border-border-strong bg-card text-fg' : 'border-transparent text-muted hover:text-fg'"
              @click="recentFilter = tab"
            >
              {{ tab }}
            </button>
          </div>
        </template>

        <DashboardKpiStrip
          v-if="widget.id === 'kpi'"
          :dashboard="dashboard"
          :queue-speed-bps="queueSpeedBps"
          :disk-spaces="diskSpaces"
          :health-issues="shell.healthIssues"
          :can-view-queue="canViewQueue"
          :can-manage-system="canManageSystem"
        />

        <DashboardMediaShelves
          v-else-if="widget.id === 'recent' || widget.id === 'discover' || widget.id === 'watchlist'"
          :kind="widget.id"
          :recent-items="filteredRecent"
          :discover-items="discoverItems"
          :watchlist-items="watchlistItems"
          :can-manage-library="canManageLibrary"
          :can-create-requests="auth.canCreateRequests"
          @select-discover="handleDiscoverSelect"
          @select-watchlist="handleWatchlistSelect"
        />

        <div v-else-if="widget.id === 'requests'" class="space-y-2">
          <div v-if="pendingRequests.length === 0" class="py-6 text-center text-xs text-muted font-mono">
            {{ canManageRequests ? 'No pending requests awaiting approval.' : 'No recent requests.' }}
          </div>
          <div
            v-for="req in pendingRequests"
            :key="String(req.id)"
            class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2"
          >
            <div class="min-w-0 flex-1">
              <div class="truncate text-xs font-semibold text-fg">{{ req.title }}</div>
              <div class="truncate font-mono text-[11px] text-muted">
                {{ req.username }} · {{ req.quality_profile_name }}
                <span v-if="req.seasons.length > 0">
                  · {{ req.seasons.map((s) => `S${String(s.season_number).padStart(2, '0')}`).join(', ') }}
                </span>
              </div>
            </div>
            <button
              v-if="canManageRequests && req.status === 'pending'"
              type="button"
              class="inline-flex shrink-0 items-center gap-1 rounded-ui border border-ok/40 bg-ok-soft px-2.5 py-1 text-[11px] font-medium text-ok hover:bg-ok/20 disabled:opacity-50 cursor-pointer"
              :disabled="approvingRequestId === String(req.id)"
              @click="handleQuickApprove(req)"
            >
              <Loader2 v-if="approvingRequestId === String(req.id)" class="h-3 w-3 animate-spin" />
              <Check v-else class="h-3 w-3" />
              <span>Approve</span>
            </button>
            <span
              v-else
              class="shrink-0 rounded-full bg-obi px-2 py-0.5 font-mono text-[10px] uppercase text-muted"
            >
              {{ req.status.replace('_', ' ') }}
            </span>
          </div>
        </div>

        <DashboardActivityWidgets
          v-else
          :widget-id="widget.id"
          :dashboard="dashboard"
          :queue="queue"
          :missing-items="missingItems"
          :missing-total="missingTotal"
          :cutoff-items="cutoffItems"
          :cutoff-total="cutoffTotal"
          :libraries="shell.libraries"
          :disk-spaces="diskSpaces"
          :health-issues="shell.healthIssues"
          :schedules="schedules"
          :can-manage-system="canManageSystem"
          @refresh="loadDashboardData()"
        />
      </DashboardWidgetFrame>
    </div>

    <AddMediaModal
      :open="addModalOpen"
      :media-type="addModalSeed.mediaType ?? null"
      :initial-query="addModalSeed.query ?? null"
      :initial-tmdb-id="addModalSeed.tmdbId ?? null"
      :initial-selection="addModalSeed.selection ?? null"
      @close="addModalOpen = false"
      @added="(id) => { addModalOpen = false; router.push(`/media/${id}`); }"
    />

    <RequestMediaModal
      :open="requestModal.open"
      :media-type="requestModal.mediaType"
      :tmdb-id="requestModal.tmdbId"
      :title="requestModal.title"
      :year="requestModal.year"
      :poster-url="requestModal.posterUrl"
      :initial-in-watchlist="requestModal.inWatchlist"
      @close="requestModal.open = false"
      @requested="() => { void loadDashboardData({ includeDiscover: false }); }"
      @watchlist-changed="() => { void loadDashboardData({ includeDiscover: false }); }"
    />
  </div>
</template>

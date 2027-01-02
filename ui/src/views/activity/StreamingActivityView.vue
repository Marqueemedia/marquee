<script setup lang="ts">
/**
 * Streaming Activity dashboard backed by connected Tracearr and/or Tautulli monitors.
 *
 * Requires `queue.view` (`queue.manage` unlocks **Stop Stream** and the **Violations** tab).
 * Auto-refreshes live streams every 10s while visible and pauses when the tab is hidden.
 */
import { computed, onMounted, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import { useDocumentVisibility, useIntervalFn } from '@vueuse/core';
import {
  AlertTriangle,
  Film,
  Radio,
  RefreshCw,
  ShieldAlert,
  StopCircle,
  Users,
} from 'lucide-vue-next';
import TerminateStreamModal from '@/components/activity/TerminateStreamModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import type { PageTabItem } from '@/components/primitives/types';
import {
  activityMonitorArtworkUrl,
  getActivityHistory,
  getActivityStats,
  getActivityStreams,
  getActivityUsers,
  getActivityViolations,
  type ActivityHistoryResponse,
  type ActivityStatsResponse,
  type ActivityUsersResponse,
  type ActivityViolationsResponse,
  type AggregatedStreamsResponse,
  type MonitorStreamEntry,
} from '@/api/activity';
import { apiUrl, ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const auth = useAuthStore();
const shell = useShellStore();
const visibility = useDocumentVisibility();

const canManage = computed(() => auth.hasPermission('queue.manage') && auth.canWrite);
const canSettings = computed(() => auth.hasPermission('system.settings'));
const hasViolationsProvider = computed(() =>
  shell.activityMonitors.some((m) => m.capabilities.supports_violations),
);

const activeTab = ref<'streams' | 'history' | 'stats' | 'users' | 'violations'>('streams');
const selectedMonitorId = ref<string>('all');
const autoRefresh = ref(true);
const statusLoading = ref(!shell.activityMonitorEnabled);

const feedback = ref('');
const error = ref('');

// Request sequence counters to drop stale async responses after filter/tab switches.
let streamsSeq = 0;
let historySeq = 0;
let statsSeq = 0;
let usersSeq = 0;
let violationsSeq = 0;
const streamsInFlight = ref(false);
const brokenThumbs = ref<Set<string>>(new Set());

function resolveArtworkUrl(
  monitorId: string | number,
  path?: string | null,
  precomputedUrl?: string | null,
): string | null {
  const key = `${monitorId}:${precomputedUrl || path || ''}`;
  if (brokenThumbs.value.has(key)) return null;
  if (precomputedUrl && precomputedUrl.startsWith('/') && !precomputedUrl.startsWith('//')) {
    return apiUrl(precomputedUrl);
  }
  if (!path) return null;
  return activityMonitorArtworkUrl(String(monitorId), path);
}

function markThumbBroken(
  monitorId: string | number,
  path?: string | null,
  precomputedUrl?: string | null,
): void {
  const key = `${monitorId}:${precomputedUrl || path || ''}`;
  if (!key || brokenThumbs.value.has(key)) return;
  const next = new Set(brokenThumbs.value);
  next.add(key);
  brokenThumbs.value = next;
}

// Streams state
const streamsLoading = ref(false);
const streamsData = ref<AggregatedStreamsResponse | null>(null);
const stopTarget = ref<MonitorStreamEntry | null>(null);

// History state
const historyLoading = ref(false);
const historyData = ref<ActivityHistoryResponse | null>(null);
const historyPage = ref(1);
const historySearch = ref('');
const historyMediaType = ref('all');
const historyDecision = ref('all');

// Stats state
const statsLoading = ref(false);
const statsDays = ref(30);
const statsData = ref<ActivityStatsResponse | null>(null);

// Users state
const usersLoading = ref(false);
const usersData = ref<ActivityUsersResponse | null>(null);
const usersSearch = ref('');

// Violations state
const violationsLoading = ref(false);
const violationsSeverity = ref('all');
const violationsData = ref<ActivityViolationsResponse | null>(null);

const monitorFilterParam = computed(() =>
  selectedMonitorId.value === 'all' ? undefined : selectedMonitorId.value,
);

const tabs = computed<PageTabItem[]>(() => {
  const list: PageTabItem[] = [
    {
      id: 'streams',
      label: 'Now Playing',
      count: streamsData.value?.summary.total ?? undefined,
    },
    { id: 'history', label: 'History' },
    { id: 'stats', label: 'Stats' },
    { id: 'users', label: 'Users' },
  ];
  if (canManage.value && hasViolationsProvider.value) {
    list.push({ id: 'violations', label: 'Violations' });
  }
  return list;
});

function formatBandwidth(kbps: number): string {
  if (kbps >= 1000) return `${(kbps / 1000).toFixed(1)} Mbps`;
  return `${kbps} kbps`;
}

function formatDuration(secs: number): string {
  if (!secs || secs <= 0) return '0m';
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m`;
}

function decisionBadgeClass(decision: string): string {
  if (decision === 'transcode') return 'border-warn/40 bg-warn-soft text-warn';
  if (decision === 'direct_stream') return 'border-info/40 bg-info/10 text-info';
  return 'border-ok/40 bg-ok-soft text-ok';
}

function decisionLabel(decision: string): string {
  if (decision === 'transcode') return 'Transcode';
  if (decision === 'direct_stream') return 'Direct Stream';
  return 'Direct Play';
}

function severityClass(sev: string): string {
  const s = sev.toLowerCase();
  if (s === 'critical' || s === 'high') return 'border-err/40 bg-err-soft text-err';
  if (s === 'medium') return 'border-warn/40 bg-warn-soft text-warn';
  return 'border-border bg-chip text-muted';
}

const trendMaxPlays = computed(() => {
  const pts = statsData.value?.trends ?? [];
  return Math.max(1, ...pts.map((p) => p.plays));
});

async function loadStreams(silent = false): Promise<void> {
  if (!shell.activityMonitorEnabled) return;
  const seq = ++streamsSeq;
  streamsInFlight.value = true;
  if (!silent) streamsLoading.value = true;
  if (!silent) error.value = '';
  try {
    const res = await getActivityStreams({ monitor_id: monitorFilterParam.value });
    if (seq !== streamsSeq) return;
    streamsData.value = res;
  } catch (err) {
    if (seq !== streamsSeq) return;
    if (activeTab.value === 'streams') {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load active streams.';
    }
  } finally {
    if (seq === streamsSeq) {
      streamsInFlight.value = false;
      streamsLoading.value = false;
    }
  }
}

async function loadHistory(): Promise<void> {
  if (!shell.activityMonitorEnabled) return;
  const seq = ++historySeq;
  historyLoading.value = true;
  error.value = '';
  try {
    const res = await getActivityHistory({
      monitor_id: monitorFilterParam.value,
      page: historyPage.value,
      page_size: 25,
      search: historySearch.value.trim() || undefined,
      media_type: historyMediaType.value === 'all' ? undefined : historyMediaType.value,
      transcode_decision: historyDecision.value === 'all' ? undefined : historyDecision.value,
    });
    if (seq !== historySeq) return;
    historyData.value = res;
  } catch (err) {
    if (seq !== historySeq) return;
    if (activeTab.value === 'history') {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load watch history.';
    }
  } finally {
    if (seq === historySeq) historyLoading.value = false;
  }
}

async function loadStats(): Promise<void> {
  if (!shell.activityMonitorEnabled) return;
  const seq = ++statsSeq;
  statsLoading.value = true;
  error.value = '';
  try {
    const res = await getActivityStats({
      monitor_id: monitorFilterParam.value,
      days: statsDays.value,
    });
    if (seq !== statsSeq) return;
    statsData.value = res;
  } catch (err) {
    if (seq !== statsSeq) return;
    if (activeTab.value === 'stats') {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load activity stats.';
    }
  } finally {
    if (seq === statsSeq) statsLoading.value = false;
  }
}

async function loadUsers(): Promise<void> {
  if (!shell.activityMonitorEnabled) return;
  const seq = ++usersSeq;
  usersLoading.value = true;
  error.value = '';
  try {
    const res = await getActivityUsers({
      monitor_id: monitorFilterParam.value,
      page: 1,
      page_size: 50,
      search: usersSearch.value.trim() || undefined,
    });
    if (seq !== usersSeq) return;
    usersData.value = res;
  } catch (err) {
    if (seq !== usersSeq) return;
    if (activeTab.value === 'users') {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load users.';
    }
  } finally {
    if (seq === usersSeq) usersLoading.value = false;
  }
}

async function loadViolations(): Promise<void> {
  if (!shell.activityMonitorEnabled || !canManage.value) return;
  const seq = ++violationsSeq;
  violationsLoading.value = true;
  error.value = '';
  try {
    const res = await getActivityViolations({
      monitor_id: monitorFilterParam.value,
      page: 1,
      page_size: 50,
      severity: violationsSeverity.value === 'all' ? undefined : violationsSeverity.value,
    });
    if (seq !== violationsSeq) return;
    violationsData.value = res;
  } catch (err) {
    if (seq !== violationsSeq) return;
    if (activeTab.value === 'violations') {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load violations.';
    }
  } finally {
    if (seq === violationsSeq) violationsLoading.value = false;
  }
}

function refreshActiveTab(): void {
  if (activeTab.value === 'streams') void loadStreams();
  else if (activeTab.value === 'history') void loadHistory();
  else if (activeTab.value === 'stats') void loadStats();
  else if (activeTab.value === 'users') void loadUsers();
  else if (activeTab.value === 'violations') void loadViolations();
}

async function handleTerminated(message: string): Promise<void> {
  stopTarget.value = null;
  feedback.value = message;
  await loadStreams(true);
}

useIntervalFn(() => {
  if (
    autoRefresh.value &&
    activeTab.value === 'streams' &&
    visibility.value === 'visible' &&
    shell.activityMonitorEnabled &&
    !streamsInFlight.value
  ) {
    void loadStreams(true);
  }
}, 10_000);

watch(
  () => shell.activityMonitors,
  (list) => {
    if (
      selectedMonitorId.value !== 'all' &&
      (list.length <= 1 || !list.some((m) => String(m.id) === selectedMonitorId.value))
    ) {
      selectedMonitorId.value = 'all';
    }
  },
);

watch(tabs, (list) => {
  if (!list.some((t) => t.id === activeTab.value)) {
    activeTab.value = 'streams';
  }
});

watch(activeTab, () => refreshActiveTab());
watch(selectedMonitorId, () => {
  historyPage.value = 1;
  refreshActiveTab();
});
watch(statsDays, () => {
  if (activeTab.value === 'stats') void loadStats();
});

onMounted(async () => {
  try {
    await shell.refreshActivityMonitorStatus();
  } finally {
    statusLoading.value = false;
  }
  if (shell.activityMonitorEnabled) {
    void loadStreams();
  }
});
</script>

<template>
  <div class="space-y-5">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div>
        <h1 class="text-xl font-semibold tracking-tight text-fg">Streaming Activity</h1>
        <p class="mt-0.5 text-sm text-muted">
          Live playback sessions, watch history, stats, and stream control from connected monitors.
        </p>
      </div>

      <div v-if="shell.activityMonitorEnabled" class="flex flex-wrap items-center gap-2">
        <select
          v-if="shell.activityMonitors.length > 1"
          v-model="selectedMonitorId"
          aria-label="Filter by activity monitor"
          class="field h-9 py-1 text-base sm:text-sm w-auto min-w-[160px]"
        >
          <option value="all">All Monitors</option>
          <option
            v-for="m in shell.activityMonitors"
            :key="String(m.id)"
            :value="String(m.id)"
          >
            {{ m.name }}
          </option>
        </select>

        <label
          v-if="activeTab === 'streams'"
          class="inline-flex items-center gap-1.5 text-xs text-muted cursor-pointer px-2"
        >
          <input v-model="autoRefresh" type="checkbox" class="accent-[var(--accent)]" />
          <span>Auto</span>
        </label>

        <button type="button" class="btn btn-sm" @click="refreshActiveTab">
          <RefreshCw class="h-3.5 w-3.5" />
          <span>Refresh</span>
        </button>
      </div>
    </div>

    <div v-if="statusLoading" class="card p-8 text-center text-sm text-muted">
      Checking connected activity monitors...
    </div>

    <div v-else-if="!shell.activityMonitorEnabled" class="card p-8 text-center space-y-3">
      <Radio class="mx-auto h-8 w-8 text-muted" />
      <div class="text-sm font-medium text-fg">No activity monitor connected</div>
      <p class="text-xs text-muted max-w-md mx-auto">
        Connect Tracearr or Tautulli in Settings to monitor live streams, watch history, and user
        activity.
      </p>
      <div v-if="canSettings">
        <RouterLink to="/settings/activity-monitors" class="btn btn-primary btn-sm">
          Configure Activity Monitors
        </RouterLink>
      </div>
    </div>

    <template v-else>
      <PageTabs
        :model-value="activeTab"
        :tabs="tabs"
        aria-label="Streaming activity tabs"
        @update:model-value="activeTab = $event as typeof activeTab"
      />

      <p v-if="error" role="alert" class="alert alert-err">{{ error }}</p>
      <p v-if="feedback" role="status" class="alert alert-ok">{{ feedback }}</p>

      <!-- Now Playing -->
      <div v-if="activeTab === 'streams'" class="space-y-4">
        <div
          v-if="streamsData && streamsData.errors.length > 0"
          class="rounded-ui border border-warn/40 bg-warn-soft p-3 text-xs text-warn space-y-1"
        >
          <div class="flex items-center gap-1.5 font-medium">
            <AlertTriangle class="h-4 w-4 shrink-0" />
            <span>One or more monitors could not be reached</span>
          </div>
          <div v-for="e in streamsData.errors" :key="String(e.monitor_id)">
            <strong>{{ e.monitor_name }}:</strong> {{ e.error }}
          </div>
        </div>

        <div class="grid grid-cols-2 sm:grid-cols-5 gap-3">
          <div class="card p-3">
            <div class="micro-label">Active</div>
            <div class="mt-1 text-xl font-semibold tabular-nums text-fg">
              {{ streamsData?.summary.total ?? 0 }}
            </div>
          </div>
          <div class="card p-3">
            <div class="micro-label">Direct Play</div>
            <div class="mt-1 text-xl font-semibold tabular-nums text-ok">
              {{ streamsData?.summary.direct_play ?? 0 }}
            </div>
          </div>
          <div class="card p-3">
            <div class="micro-label">Direct Stream</div>
            <div class="mt-1 text-xl font-semibold tabular-nums text-info">
              {{ streamsData?.summary.direct_stream ?? 0 }}
            </div>
          </div>
          <div class="card p-3">
            <div class="micro-label">Transcoding</div>
            <div class="mt-1 text-xl font-semibold tabular-nums text-warn">
              {{ streamsData?.summary.transcode ?? 0 }}
            </div>
          </div>
          <div class="card p-3 col-span-2 sm:col-span-1">
            <div class="micro-label">Bandwidth</div>
            <div class="mt-1 text-xl font-semibold tabular-nums text-fg">
              {{ formatBandwidth(streamsData?.summary.total_bandwidth_kbps ?? 0) }}
            </div>
          </div>
        </div>

        <div v-if="streamsLoading && !streamsData" class="card p-8 text-center text-sm text-muted">
          Loading active streams...
        </div>

        <div
          v-else-if="!streamsData || streamsData.streams.length === 0"
          class="card p-8 text-center text-sm text-muted"
        >
          No active streams right now.
        </div>

        <div v-else class="grid grid-cols-1 lg:grid-cols-2 gap-4">
          <div
            v-for="s in streamsData.streams"
            :key="`${s.monitor_id}:${s.stream_id}`"
            class="card p-4 flex gap-3 min-w-0"
          >
            <div
              class="h-24 w-16 shrink-0 rounded-ui overflow-hidden border border-border bg-bg flex items-center justify-center"
            >
              <img
                v-if="resolveArtworkUrl(s.monitor_id, s.thumb_path, s.poster_url)"
                :src="resolveArtworkUrl(s.monitor_id, s.thumb_path, s.poster_url)!"
                :alt="s.full_title"
                class="h-full w-full object-cover"
                loading="lazy"
                @error="markThumbBroken(s.monitor_id, s.thumb_path, s.poster_url)"
              />
              <Film v-else class="h-5 w-5 text-muted" />
            </div>

            <div class="flex-1 min-w-0 space-y-2">
              <div class="flex flex-wrap items-start justify-between gap-2">
                <div class="min-w-0">
                  <RouterLink
                    v-if="s.media_item_id"
                    :to="`/media/${s.media_item_id}`"
                    class="block text-sm font-semibold text-fg hover:text-accent truncate"
                  >
                    {{ s.full_title }}
                  </RouterLink>
                  <div v-else class="text-sm font-semibold text-fg truncate">{{ s.full_title }}</div>
                  <div class="text-xs text-muted truncate">
                    {{ s.username }}
                    <span v-if="s.server_name"> · {{ s.server_name }}</span>
                    <span> · {{ s.monitor_name }}</span>
                  </div>
                </div>
                <span
                  class="rounded-ui border px-2 py-0.5 font-mono text-[10px] uppercase shrink-0"
                  :class="decisionBadgeClass(s.transcode_decision)"
                >
                  {{ decisionLabel(s.transcode_decision) }}
                </span>
              </div>

              <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] font-mono text-muted">
                <span v-if="s.resolution">{{ s.resolution }}</span>
                <span v-if="s.video_codec">
                  {{ s.video_codec }}
                  <template v-if="s.is_transcode && s.stream_video_codec">
                    → {{ s.stream_video_codec }}
                  </template>
                </span>
                <span v-if="s.bitrate_kbps">{{ formatBandwidth(s.bitrate_kbps) }}</span>
                <span v-if="s.player || s.platform">{{ s.player || s.platform }}</span>
                <span v-if="s.ip_address">{{ s.ip_address }}</span>
              </div>

              <div class="space-y-1">
                <div class="h-1.5 w-full rounded-full bg-bg overflow-hidden border border-border/60">
                  <div
                    class="h-full bg-accent transition-all"
                    :style="{ width: `${Math.min(100, Math.max(0, s.progress_percent))}%` }"
                  />
                </div>
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <span class="font-mono text-[10px] text-muted uppercase tabular-nums">
                    {{ s.state }} · {{ s.progress_percent }}%
                  </span>
                  <button
                    v-if="canManage"
                    type="button"
                    class="btn btn-sm text-err"
                    @click="stopTarget = s"
                  >
                    <StopCircle class="h-3.5 w-3.5" />
                    <span>Stop Stream</span>
                  </button>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>

      <!-- History -->
      <div v-else-if="activeTab === 'history'" class="space-y-4">
        <div class="flex flex-wrap items-center gap-2">
          <input
            v-model="historySearch"
            type="search"
            aria-label="Search watch history"
            placeholder="Search title or user..."
            class="field text-base sm:text-sm flex-1 min-w-[180px]"
            @keyup.enter="historyPage = 1; loadHistory()"
          />
          <select v-model="historyMediaType" aria-label="Filter history by media type" class="field text-base sm:text-sm w-auto" @change="historyPage = 1; loadHistory()">
            <option value="all">All Types</option>
            <option value="movie">Movies</option>
            <option value="episode">Episodes</option>
          </select>
          <select v-model="historyDecision" aria-label="Filter history by stream decision" class="field text-base sm:text-sm w-auto" @change="historyPage = 1; loadHistory()">
            <option value="all">All Streams</option>
            <option value="direct_play">Direct Play</option>
            <option value="direct_stream">Direct Stream</option>
            <option value="transcode">Transcode</option>
          </select>
          <button type="button" class="btn btn-sm" @click="historyPage = 1; loadHistory()">Apply</button>
        </div>

        <div v-if="historyLoading" class="card p-8 text-center text-sm text-muted">
          Loading watch history...
        </div>
        <div v-else-if="!historyData || historyData.items.length === 0" class="card p-8 text-center text-sm text-muted">
          No matching history entries.
        </div>
        <div v-else class="card overflow-x-auto">
          <table class="w-full text-left text-xs min-w-[640px]">
            <thead class="border-b border-border bg-obi text-[10px] font-mono uppercase text-muted">
              <tr>
                <th class="px-3 py-2">Title</th>
                <th class="px-3 py-2">User</th>
                <th class="px-3 py-2">Stream</th>
                <th class="px-3 py-2">Player</th>
                <th class="px-3 py-2">Duration</th>
                <th class="px-3 py-2">Played</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border">
              <tr v-for="h in historyData.items" :key="h.id">
                <td class="px-3 py-2 font-medium text-fg">{{ h.full_title }}</td>
                <td class="px-3 py-2 text-muted">{{ h.username }}</td>
                <td class="px-3 py-2">
                  <span
                    class="rounded-ui border px-1.5 py-0.5 font-mono text-[10px] uppercase"
                    :class="decisionBadgeClass(h.transcode_decision)"
                  >
                    {{ decisionLabel(h.transcode_decision) }}
                  </span>
                </td>
                <td class="px-3 py-2 text-muted">{{ h.player || h.platform || '—' }}</td>
                <td class="px-3 py-2 font-mono text-muted tabular-nums">{{ formatDuration(h.duration_secs) }}</td>
                <td class="px-3 py-2 text-muted">
                  {{ h.stopped_at || h.started_at ? formatRelative((h.stopped_at || h.started_at)!) : '—' }}
                </td>
              </tr>
            </tbody>
          </table>
        </div>

        <div v-if="historyData && historyData.total > historyData.page_size" class="flex items-center justify-between text-xs text-muted">
          <span>Page {{ historyData.page }} · {{ historyData.total }} entries</span>
          <div class="flex items-center gap-2">
            <button
              type="button"
              class="btn btn-sm"
              :disabled="historyPage <= 1"
              @click="historyPage -= 1; loadHistory()"
            >
              Previous
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="historyData.page * historyData.page_size >= historyData.total"
              @click="historyPage += 1; loadHistory()"
            >
              Next
            </button>
          </div>
        </div>
      </div>

      <!-- Stats -->
      <div v-else-if="activeTab === 'stats'" class="space-y-4">
        <div class="flex items-center gap-2">
          <button
            v-for="d in [7, 30, 90]"
            :key="d"
            type="button"
            class="btn btn-sm"
            :class="statsDays === d ? 'btn-primary' : ''"
            @click="statsDays = d"
          >
            {{ d }}d
          </button>
        </div>

        <div v-if="statsLoading" class="card p-8 text-center text-sm text-muted">
          Loading statistics...
        </div>
        <template v-else-if="statsData">
          <div class="grid grid-cols-2 sm:grid-cols-4 gap-3">
            <div class="card p-3">
              <div class="micro-label">Sessions</div>
              <div class="mt-1 text-xl font-semibold tabular-nums text-fg">{{ statsData.total_sessions }}</div>
            </div>
            <div class="card p-3">
              <div class="micro-label">Users</div>
              <div class="mt-1 text-xl font-semibold tabular-nums text-fg">{{ statsData.total_users }}</div>
            </div>
            <div class="card p-3">
              <div class="micro-label">Direct Play</div>
              <div class="mt-1 text-xl font-semibold tabular-nums text-ok">{{ statsData.direct_play_count }}</div>
            </div>
            <div class="card p-3">
              <div class="micro-label">Transcodes</div>
              <div class="mt-1 text-xl font-semibold tabular-nums text-warn">{{ statsData.transcode_count }}</div>
            </div>
          </div>

          <div v-if="statsData.trends.length > 0" class="card p-4 space-y-3">
            <div class="micro-label">Playback Trend ({{ statsData.days }}d)</div>
            <div class="flex items-end gap-1 h-28 overflow-x-auto pt-2">
              <div
                v-for="pt in statsData.trends"
                :key="pt.date"
                class="flex-1 min-w-[6px] rounded-t bg-accent/80"
                :style="{ height: `${Math.max(4, (pt.plays / trendMaxPlays) * 100)}%` }"
                :title="`${pt.date}: ${pt.plays} play(s)`"
              />
            </div>
          </div>

          <div class="grid grid-cols-1 md:grid-cols-3 gap-4">
            <div class="card p-4 space-y-2">
              <div class="micro-label">Top Movies</div>
              <div v-if="statsData.top_movies.length === 0" class="text-xs text-muted">No data.</div>
              <div
                v-for="m in statsData.top_movies"
                :key="`mv-${m.title}`"
                class="flex items-center justify-between gap-2 text-xs"
              >
                <span class="truncate text-fg">{{ m.title }}</span>
                <span class="font-mono text-muted tabular-nums shrink-0">{{ m.plays }}</span>
              </div>
            </div>

            <div class="card p-4 space-y-2">
              <div class="micro-label">Top Shows</div>
              <div v-if="statsData.top_shows.length === 0" class="text-xs text-muted">No data.</div>
              <div
                v-for="m in statsData.top_shows"
                :key="`tv-${m.title}`"
                class="flex items-center justify-between gap-2 text-xs"
              >
                <span class="truncate text-fg">{{ m.title }}</span>
                <span class="font-mono text-muted tabular-nums shrink-0">{{ m.plays }}</span>
              </div>
            </div>

            <div class="card p-4 space-y-2">
              <div class="micro-label">Top Users</div>
              <div v-if="statsData.top_users.length === 0" class="text-xs text-muted">No data.</div>
              <div
                v-for="u in statsData.top_users"
                :key="`u-${u.username}`"
                class="flex items-center justify-between gap-2 text-xs"
              >
                <span class="truncate text-fg">{{ u.display_name || u.username }}</span>
                <span class="font-mono text-muted tabular-nums shrink-0">{{ u.plays }}</span>
              </div>
            </div>
          </div>
        </template>
      </div>

      <!-- Users -->
      <div v-else-if="activeTab === 'users'" class="space-y-4">
        <div class="flex items-center gap-2">
          <input
            v-model="usersSearch"
            type="search"
            aria-label="Filter streaming users"
            placeholder="Filter users..."
            class="field text-base sm:text-sm flex-1 min-w-0 max-w-sm"
            @keyup.enter="loadUsers()"
          />
          <button type="button" class="btn btn-sm" @click="loadUsers()">Apply</button>
        </div>

        <div v-if="usersLoading" class="card p-8 text-center text-sm text-muted">Loading users...</div>
        <div v-else-if="!usersData || usersData.items.length === 0" class="card p-8 text-center text-sm text-muted">
          No users reported.
        </div>
        <div v-else class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3">
          <div v-for="u in usersData.items" :key="u.id" class="card p-4 space-y-2 min-w-0">
            <div class="flex items-center gap-2.5">
              <Users class="h-4 w-4 text-muted shrink-0" />
              <div class="min-w-0">
                <div class="text-sm font-semibold text-fg truncate">{{ u.display_name || u.username }}</div>
                <div class="text-xs text-muted truncate">@{{ u.username }}</div>
              </div>
            </div>
            <div class="flex flex-wrap items-center gap-2 text-xs font-mono text-muted">
              <span>{{ u.total_plays }} plays</span>
              <span v-if="u.total_duration_secs">· {{ formatDuration(u.total_duration_secs) }}</span>
              <span
                v-if="u.trust_score !== null && u.trust_score !== undefined"
                class="rounded-ui border border-border bg-bg px-1.5 py-0.5 text-[10px]"
              >
                Trust {{ u.trust_score }}
              </span>
              <span
                v-if="u.total_violations !== null && u.total_violations !== undefined && u.total_violations > 0"
                class="rounded-ui border border-warn/40 bg-warn-soft px-1.5 py-0.5 text-[10px] text-warn"
              >
                {{ u.total_violations }} violation(s)
              </span>
            </div>
            <div v-if="u.last_seen_at" class="text-[11px] text-muted">
              Last active {{ formatRelative(u.last_seen_at) }}
            </div>
          </div>
        </div>
      </div>

      <!-- Violations -->
      <div v-else-if="activeTab === 'violations'" class="space-y-4">
        <div class="flex items-center gap-2">
          <select v-model="violationsSeverity" aria-label="Filter violations by severity" class="field text-base sm:text-sm w-auto" @change="loadViolations()">
            <option value="all">All Severities</option>
            <option value="low">Low</option>
            <option value="medium">Medium</option>
            <option value="high">High</option>
            <option value="critical">Critical</option>
          </select>
        </div>

        <div v-if="violationsLoading" class="card p-8 text-center text-sm text-muted">
          Loading violations...
        </div>
        <div
          v-else-if="violationsData && !violationsData.supported"
          class="card p-8 text-center text-sm text-muted"
        >
          Selected monitor does not support rule violations.
        </div>
        <div
          v-else-if="!violationsData || violationsData.items.length === 0"
          class="card p-8 text-center text-sm text-muted"
        >
          No rule violations reported.
        </div>
        <div v-else class="space-y-2.5">
          <div
            v-for="v in violationsData.items"
            :key="v.id"
            class="card p-4 flex flex-wrap items-start justify-between gap-2"
          >
            <div class="space-y-1 min-w-0">
              <div class="flex flex-wrap items-center gap-2">
                <ShieldAlert class="h-4 w-4 text-warn shrink-0" />
                <span class="text-sm font-semibold text-fg">{{ v.rule_name }}</span>
                <span
                  class="rounded-ui border px-1.5 py-0.5 font-mono text-[10px] uppercase"
                  :class="severityClass(v.severity)"
                >
                  {{ v.severity }}
                </span>
                <span
                  v-if="v.acknowledged"
                  class="rounded-ui border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] uppercase text-ok"
                >
                  Acknowledged
                </span>
              </div>
              <div class="text-xs text-muted">
                <span v-if="v.username">{{ v.username }}</span>
                <span v-if="v.server_name"> · {{ v.server_name }}</span>
                <span> · {{ formatRelative(v.created_at) }}</span>
              </div>
              <div v-if="v.summary" class="text-xs text-fg/90">{{ v.summary }}</div>
            </div>
          </div>
        </div>
      </div>
    </template>

    <TerminateStreamModal
      :open="stopTarget !== null"
      :target="stopTarget"
      @close="stopTarget = null"
      @terminated="handleTerminated"
    />
  </div>
</template>

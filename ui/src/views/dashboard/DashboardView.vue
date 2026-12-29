<script setup lang="ts">
/**
 * Operator & requester Dashboard view.
 *
 * Renders `RequesterDashboardView` when in requester mode, or the customizable operator widget grid.
 * Delegates parallel widget data loading, SSE refresh, checklist probing, quick request approval,
 * and Plex Watchlist sync to `useDashboardData.ts`. Owns modal open/seed state for Add & Request.
 */
import { ref } from 'vue';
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
import DashboardCustomizeBar from '@/components/dashboard/DashboardCustomizeBar.vue';
import DashboardKpiStrip from '@/components/dashboard/DashboardKpiStrip.vue';
import DashboardMediaShelves from '@/components/dashboard/DashboardMediaShelves.vue';
import DashboardWidgetFrame from '@/components/dashboard/DashboardWidgetFrame.vue';
import RequesterDashboardView from '@/components/dashboard/RequesterDashboardView.vue';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import LeavingSoonShelf from '@/components/retention/LeavingSoonShelf.vue';
import type { DiscoverEntryResponse } from '@/api/dashboard';
import type { MediaLookupResult } from '@/api/media';
import type { WatchlistItemResponse } from '@/api/watchlist';
import { useDashboardData } from '@/composables/useDashboardData';

const router = useRouter();

const {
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
} = useDashboardData();

const addModalOpen = ref(false);
const addModalSeed = ref<{
  mediaType?: 'movie' | 'series' | 'anime';
  query?: string;
  tmdbId?: number;
  selection?: MediaLookupResult;
}>({});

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
</script>

<template>
  <RequesterDashboardView v-if="auth.isRequesterMode" />

  <div v-else class="space-y-4 sm:space-y-5 min-w-0">
    <!-- Standard Structured Dashboard Toolbar (Desktop & Mobile) -->
    <section class="border-b border-border pb-3 space-y-2.5 min-w-0">
      <div class="flex items-center justify-between gap-2.5 min-w-0">
        <!-- Left: Clean Typographic Metrics -->
        <div
          v-if="dashboard"
          class="flex flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-[11px] sm:text-xs tabular-nums text-muted min-w-0"
        >
          <span>{{ dashboard.total_targets }} targets</span>
          <span class="text-border-strong" aria-hidden="true">·</span>
          <span class="inline-flex items-center gap-1.5">
            <span
              class="h-1.5 w-1.5 rounded-full shrink-0"
              :class="dashboard.active_downloads > 0 ? 'bg-accent' : 'bg-muted/60'"
            />
            <span>{{ dashboard.active_downloads }} active</span>
          </span>
        </div>
        <div v-else class="min-w-0" />

        <!-- Right: Compact Action Group -->
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            v-if="canManageLibrary"
            type="button"
            class="inline-flex h-9 sm:h-8 items-center gap-1.5 border border-border bg-card px-2.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui transition-colors cursor-pointer disabled:opacity-50"
            aria-label="Scan All Libraries"
            title="Scan All Libraries"
            :disabled="scanningAll"
            @click="handleScanAll"
          >
            <Loader2 v-if="scanningAll" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span class="hidden sm:inline">Scan All</span>
          </button>

          <button
            type="button"
            class="inline-flex h-9 sm:h-8 items-center gap-1.5 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
            :class="
              dashStore.customizeMode
                ? 'border-accent bg-accent-soft text-accent'
                : 'border-border bg-card text-fg hover:border-border-strong'
            "
            @click="dashStore.setCustomizeMode(!dashStore.customizeMode)"
          >
            <SlidersHorizontal class="h-3.5 w-3.5" />
            <span>{{ dashStore.customizeMode ? 'Done' : 'Customize' }}</span>
          </button>

          <button
            v-if="canManageLibrary"
            type="button"
            class="inline-flex h-9 sm:h-8 items-center gap-1.5 bg-accent px-2.5 sm:px-3 text-xs font-semibold text-accent-fg rounded-ui hover:opacity-95 transition-opacity cursor-pointer"
            aria-label="Add Title"
            title="Add Title"
            @click="openAddTitle()"
          >
            <Plus class="h-4 w-4 sm:h-3.5 sm:w-3.5" />
            <span class="hidden sm:inline">Add Title</span>
          </button>
        </div>
      </div>

      <!-- Active Library Scan Progress Banner -->
      <div v-if="jobs.activeScans.length > 0" class="space-y-2">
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
      </div>
    </section>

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

    <LeavingSoonShelf v-if="auth.hasPermission('library.view')" />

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

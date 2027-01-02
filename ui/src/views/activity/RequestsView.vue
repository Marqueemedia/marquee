<script setup lang="ts">
/**
 * Media requests queue and personal request tracker view (`/requests`).
 *
 * Uses `useAuthStore`, `useShellStore`, `useSseEvent`, and `useToastStore` to list, filter,
 * approve, decline, or cancel requests across My Requests, Pending, and All tabs.
 * Route requires `requests.create` or `requests.manage`; review/approval controls require `requests.manage`.
 */
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertCircle,
  Check,
  CheckCircle2,
  Clock,
  Film,
  Inbox,
  Loader2,
  Pencil,
  RefreshCw,
  RotateCcw,
  Search,
  SlidersHorizontal,
  Sparkles,
  Trash2,
  Tv,
  X,
  XCircle,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import IssuesTabPanel from '@/components/activity/IssuesTabPanel.vue';
import EditOrApproveRequestModal from '@/components/media/EditOrApproveRequestModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import CommandBar from '@/components/primitives/CommandBar.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import UiSelect, { type UiSelectOption } from '@/components/primitives/UiSelect.vue';
import type { PageTabItem } from '@/components/primitives/types';
import { getIssueSummary, type MediaIssueSummaryResponse } from '@/api/issues';
import {
  approveRequest,
  bulkRequestAction,
  cancelOrDeleteRequest,
  declineRequest,
  getMyRequestQuota,
  getRequestsSummary,
  listRequestRequesters,
  listRequests,
  retryRequest,
  type MediaRequestResponse,
  type RequestStatus,
  type RequestSummaryResponse,
  type RequesterOptionResponse,
  type UserQuotaStatusResponse,
} from '@/api/requests';
import { useSseEvent } from '@/composables/useSseEvent';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';
import { useToastStore } from '@/stores/toasts';

type RequestTabId = 'pending' | 'all' | 'mine' | 'issues';

interface LiveProgressState {
  stage: string;
  progress_pct: number;
  eta_secs: number | null;
  updatedAt: number;
}

const PROGRESS_TTL_MS = 90_000;

const auth = useAuthStore();
const shell = useShellStore();
const toasts = useToastStore();

const canManage = computed(() => auth.canManageRequests);
const canViewLibrary = computed(() => auth.hasPermission('library.view'));
const busyIds = ref<Set<string>>(new Set());
function setBusy(id: string, busy: boolean): void {
  const next = new Set(busyIds.value);
  if (busy) next.add(id);
  else next.delete(id);
  busyIds.value = next;
}
function isBusy(id: string | number): boolean {
  return busyIds.value.has(String(id));
}
function requestHref(req: MediaRequestResponse): string | null {
  if (req.media_item_id && canViewLibrary.value) {
    return `/media/${req.media_item_id}`;
  }
  if (req.tmdb_id) {
    const kind = req.media_type === 'movie' ? 'movie' : 'tv';
    return `/discover/${kind}/${req.tmdb_id}`;
  }
  return null;
}
const activeTab = ref<RequestTabId>(auth.hasPermission('requests.manage') ? 'pending' : 'mine');
const statusFilter = ref<string>('');
const mediaTypeFilter = ref<string>('');
const requesterFilter = ref<string>('');
const searchQuery = ref<string>('');
const debouncedSearch = ref<string>('');
const requesters = ref<RequesterOptionResponse[]>([]);

const loading = ref(true);
const loadError = ref('');
const actionError = ref('');
const items = ref<MediaRequestResponse[]>([]);
const total = ref(0);
const page = ref(1);
const hasMore = ref(false);
const summary = ref<RequestSummaryResponse | null>(null);
const issueSummary = ref<MediaIssueSummaryResponse | null>(null);
const quota = ref<UserQuotaStatusResponse | null>(null);
const liveProgress = ref<Record<string, LiveProgressState>>({});

// Bulk selection state
const selectedIds = ref<Set<string>>(new Set());
const bulkBusy = ref(false);
const bulkDeclineOpen = ref(false);
const bulkDeclineReason = ref('');
const bulkDeleteOpen = ref(false);

// Edit / Approve-with-overrides modal state
const editApproveOpen = ref(false);
const editApproveMode = ref<'edit' | 'approve'>('edit');
const editApproveTarget = ref<MediaRequestResponse | null>(null);

// Decline modal state
const declineTarget = ref<MediaRequestResponse | null>(null);
const declineReason = ref('');
const declining = ref(false);

// Delete/Cancel confirm state
const deleteTarget = ref<MediaRequestResponse | null>(null);
const deleting = ref(false);

const requesterFilterOptions = computed<UiSelectOption[]>(() => [
  { value: '', label: 'All requesters' },
  ...requesters.value.map((u) => ({
    value: String(u.user_id),
    label: u.disabled ? `${u.username} (disabled)` : u.username,
  })),
]);

const selectedRequests = computed(() =>
  items.value.filter((i) => selectedIds.value.has(String(i.id))),
);
const allVisibleSelected = computed(
  () => items.value.length > 0 && items.value.every((i) => selectedIds.value.has(String(i.id))),
);
const hasSelectedPending = computed(() =>
  selectedRequests.value.some((i) => i.status === 'pending'),
);

function clearSelection(): void {
  selectedIds.value = new Set();
}

function toggleSelect(id: string | number): void {
  const key = String(id);
  const next = new Set(selectedIds.value);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  selectedIds.value = next;
}

function toggleSelectAll(): void {
  if (allVisibleSelected.value) {
    clearSelection();
  } else {
    selectedIds.value = new Set(items.value.map((i) => String(i.id)));
  }
}

function openEditApproveModal(req: MediaRequestResponse, mode: 'edit' | 'approve'): void {
  editApproveTarget.value = req;
  editApproveMode.value = mode;
  editApproveOpen.value = true;
}

function handleModalSaved(updated: MediaRequestResponse): void {
  toasts.success(
    editApproveMode.value === 'approve' ? 'Request approved' : 'Request updated',
    updated.title,
  );
  void shell.refreshRequestsSummary();
  void loadData(false);
}

async function runBulkAction(
  action: 'approve' | 'decline' | 'delete',
  declineReasonVal?: string | null,
): Promise<void> {
  if (bulkBusy.value || selectedIds.value.size === 0) return;
  bulkBusy.value = true;
  actionError.value = '';
  try {
    const res = await bulkRequestAction({
      action,
      request_ids: Array.from(selectedIds.value),
      decline_reason: declineReasonVal ?? null,
    });
    if (res.failed > 0) {
      toasts.info(
        `Bulk ${action}: ${res.succeeded} succeeded, ${res.failed} failed`,
      );
    } else {
      toasts.success(`Bulk ${action}: ${res.succeeded} updated`);
    }
    bulkDeclineOpen.value = false;
    bulkDeclineReason.value = '';
    bulkDeleteOpen.value = false;
    clearSelection();
    void shell.refreshRequestsSummary();
    await loadData(false);
  } catch (err) {
    const msg = errorMessage(err, `Bulk ${action} failed.`);
    actionError.value = msg;
    toasts.error(`Bulk ${action} failed`, msg);
  } finally {
    bulkBusy.value = false;
  }
}

const activeIssueCount = computed(
  () => (issueSummary.value?.open ?? 0) + (issueSummary.value?.remediating ?? 0),
);

const canViewIssues = computed(() => canViewLibrary.value || canManage.value);

const tabs = computed<PageTabItem[]>(() => {
  if (!auth.hasPermission('requests.manage')) {
    const base: PageTabItem[] = [
      {
        id: 'mine',
        label: 'My Requests',
        count: summary.value?.my_total ?? undefined,
      },
    ];
    if (canViewIssues.value) {
      base.push({
        id: 'issues',
        label: 'Issues',
        count: activeIssueCount.value || undefined,
      });
    }
    return base;
  }
  return [
    {
      id: 'pending',
      label: 'Pending Approval',
      count: summary.value?.pending || undefined,
    },
    {
      id: 'all',
      label: 'All Requests',
      count: summary.value?.total ?? undefined,
    },
    {
      id: 'mine',
      label: 'My Requests',
      count: summary.value?.my_total ?? undefined,
    },
    {
      id: 'issues',
      label: 'Issues',
      count: activeIssueCount.value || undefined,
    },
  ];
});

async function refreshIssueSummary(): Promise<void> {
  if (!canViewIssues.value) return;
  try {
    issueSummary.value = await getIssueSummary();
  } catch {
    // Non-blocking: badge simply stays hidden on error.
  }
}

let loadSeq = 0;
let sseReloadTimer: ReturnType<typeof setTimeout> | null = null;
let searchDebounceTimer: ReturnType<typeof setTimeout> | null = null;

async function loadData(resetPage = false): Promise<void> {
  if (activeTab.value === 'issues') return;
  if (resetPage) {
    page.value = 1;
    clearSelection();
  }
  const seq = ++loadSeq;
  loading.value = true;
  loadError.value = '';
  try {
    const queryStatus: RequestStatus | undefined =
      activeTab.value === 'pending'
        ? 'pending'
        : ((statusFilter.value || undefined) as RequestStatus | undefined);
    const isMine = activeTab.value === 'mine' || !auth.hasPermission('requests.manage');
    const [listRes, sumRes, quotaRes] = await Promise.all([
      listRequests({
        mine: isMine,
        user_id: !isMine && requesterFilter.value ? requesterFilter.value : undefined,
        q: debouncedSearch.value.trim() || undefined,
        status: queryStatus,
        media_type: (mediaTypeFilter.value || undefined) as 'movie' | 'series' | 'anime' | undefined,
        page: page.value,
        page_size: 25,
      }),
      getRequestsSummary().catch(() => null),
      getMyRequestQuota().catch(() => null),
    ]);
    if (seq !== loadSeq) return;
    if (listRes.items.length === 0 && page.value > 1) {
      page.value = Math.min(page.value - 1, Math.max(1, Math.ceil(listRes.total / 25)));
      if (sumRes) summary.value = sumRes;
      if (quotaRes) quota.value = quotaRes;
      await loadData(false);
      return;
    }
    items.value = listRes.items;
    total.value = listRes.total;
    hasMore.value = listRes.has_more;
    if (sumRes) summary.value = sumRes;
    if (quotaRes) quota.value = quotaRes;
  } catch (err) {
    if (seq !== loadSeq) return;
    loadError.value = errorMessage(err, 'Failed to load requests.');
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

watch(searchQuery, (val) => {
  if (searchDebounceTimer !== null) clearTimeout(searchDebounceTimer);
  searchDebounceTimer = setTimeout(() => {
    searchDebounceTimer = null;
    debouncedSearch.value = val;
  }, 250);
});

watch([activeTab, statusFilter, mediaTypeFilter, requesterFilter, debouncedSearch], () => {
  void loadData(true);
});

watch(page, () => {
  clearSelection();
});

onMounted(() => {
  void loadData(true);
  void refreshIssueSummary();
  if (canManage.value) {
    void listRequestRequesters()
      .then((list) => {
        requesters.value = list;
      })
      .catch(() => {
        // Non-blocking: requester filter stays hidden if unavailable.
      });
  }
});

onUnmounted(() => {
  if (searchDebounceTimer !== null) {
    clearTimeout(searchDebounceTimer);
    searchDebounceTimer = null;
  }
});

function scheduleSseReload(): void {
  if (sseReloadTimer !== null) clearTimeout(sseReloadTimer);
  sseReloadTimer = setTimeout(() => {
    sseReloadTimer = null;
    void loadData(false);
  }, 300);
}

useSseEvent('request.created', scheduleSseReload);
useSseEvent('request.updated', (payload) => {
  const matched = items.value.find((i) => String(i.id) === String(payload.request_id));
  if (matched?.version_target_id && payload.status !== 'processing' && payload.status !== 'approved' && payload.status !== 'partially_available') {
    const next = { ...liveProgress.value };
    delete next[String(matched.version_target_id)];
    liveProgress.value = next;
  }
  scheduleSseReload();
});
useSseEvent('issue.updated', () => {
  void refreshIssueSummary();
});
useSseEvent('request.progress', (payload) => {
  liveProgress.value = {
    ...liveProgress.value,
    [String(payload.version_target_id)]: {
      stage: payload.stage,
      progress_pct: payload.progress_pct,
      eta_secs: payload.eta_secs,
      updatedAt: Date.now(),
    },
  };
});

function progressForRequest(req: MediaRequestResponse): LiveProgressState | null {
  if (!req.version_target_id) return null;
  if (
    req.status !== 'approved' &&
    req.status !== 'processing' &&
    req.status !== 'partially_available'
  ) {
    return null;
  }
  const entry = liveProgress.value[String(req.version_target_id)];
  if (!entry) return null;
  if (Date.now() - entry.updatedAt > PROGRESS_TTL_MS) return null;
  return entry;
}

function formatEta(secs: number | null): string {
  if (secs == null || !Number.isFinite(secs) || secs <= 0) return '';
  if (secs < 60) return `${Math.round(secs)}s`;
  const mins = Math.round(secs / 60);
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  const remMins = mins % 60;
  return remMins > 0 ? `${hrs}h ${remMins}m` : `${hrs}h`;
}

function formatStage(stage: string): string {
  switch (stage) {
    case 'searching':
      return 'Searching';
    case 'downloading':
      return 'Downloading';
    case 'importing':
      return 'Importing';
    default:
      return stage;
  }
}

onUnmounted(() => {
  if (sseReloadTimer !== null) {
    clearTimeout(sseReloadTimer);
    sseReloadTimer = null;
  }
});

async function handleApprove(req: MediaRequestResponse): Promise<void> {
  const id = String(req.id);
  if (isBusy(id)) return;
  const seqAtStart = loadSeq;
  const prevItems = items.value.slice();
  const prevStatus = req.status;
  setBusy(id, true);
  actionError.value = '';
  // Optimistically reflect approval immediately
  if (activeTab.value === 'pending') {
    items.value = items.value.filter((i) => String(i.id) !== id);
  } else {
    req.status = 'approved';
  }
  try {
    await approveRequest(id, {});
    toasts.success('Request approved', req.title);
    void shell.refreshRequestsSummary();
    await loadData(false);
  } catch (err) {
    if (seqAtStart === loadSeq) {
      req.status = prevStatus;
      items.value = prevItems;
    }
    const msg = errorMessage(err, 'Failed to approve request.');
    actionError.value = msg;
    toasts.error('Approval failed', msg);
  } finally {
    setBusy(id, false);
  }
}

function openDecline(req: MediaRequestResponse): void {
  declineTarget.value = req;
  declineReason.value = '';
}

async function confirmDecline(): Promise<void> {
  if (!declineTarget.value || declining.value) return;
  declining.value = true;
  actionError.value = '';
  const declinedTitle = declineTarget.value.title;
  try {
    await declineRequest(String(declineTarget.value.id), {
      reason: declineReason.value.trim() || null,
    });
    declineTarget.value = null;
    toasts.info('Request declined', declinedTitle);
    void shell.refreshRequestsSummary();
    await loadData(false);
  } catch (err) {
    const msg = errorMessage(err, 'Failed to decline request.');
    actionError.value = msg;
    toasts.error('Decline failed', msg);
  } finally {
    declining.value = false;
  }
}

async function handleRetry(req: MediaRequestResponse): Promise<void> {
  const id = String(req.id);
  if (isBusy(id)) return;
  setBusy(id, true);
  actionError.value = '';
  try {
    await retryRequest(id);
    toasts.info('Request retry queued', req.title);
    void shell.refreshRequestsSummary();
    await loadData(false);
  } catch (err) {
    const msg = errorMessage(err, 'Failed to retry request.');
    actionError.value = msg;
    toasts.error('Retry failed', msg);
  } finally {
    setBusy(id, false);
  }
}

async function confirmDeleteOrCancel(): Promise<void> {
  if (!deleteTarget.value || deleting.value) return;
  deleting.value = true;
  actionError.value = '';
  const removedTitle = deleteTarget.value.title;
  try {
    await cancelOrDeleteRequest(String(deleteTarget.value.id));
    deleteTarget.value = null;
    toasts.info(canManage.value ? 'Request deleted' : 'Request cancelled', removedTitle);
    void shell.refreshRequestsSummary();
    await loadData(false);
  } catch (err) {
    const msg = errorMessage(err, 'Failed to update request.');
    actionError.value = msg;
    toasts.error('Update failed', msg);
  } finally {
    deleting.value = false;
  }
}

const STATUS_FILTER_OPTIONS = [
  { value: '', label: 'All statuses' },
  { value: 'pending', label: 'Pending' },
  { value: 'processing', label: 'Processing' },
  { value: 'partially_available', label: 'Partially Available' },
  { value: 'available', label: 'Available' },
  { value: 'declined', label: 'Declined' },
  { value: 'cancelled', label: 'Cancelled' },
  { value: 'failed', label: 'Failed' },
  { value: 'archived', label: 'Archived' },
];

const MEDIA_TYPE_FILTER_OPTIONS = [
  { value: '', label: 'All types' },
  { value: 'movie', label: 'Movies' },
  { value: 'series', label: 'Series' },
  { value: 'anime', label: 'Anime' },
];

function statusPillClass(status: RequestStatus): string {
  switch (status) {
    case 'available':
      return 'bg-ok-soft text-ok';
    case 'partially_available':
    case 'processing':
    case 'approved':
      return 'bg-accent-soft text-accent';
    case 'pending':
      return 'bg-warn-soft text-warn';
    case 'declined':
    case 'failed':
      return 'bg-err-soft text-err';
    case 'cancelled':
    default:
      return 'bg-obi text-muted';
  }
}

function statusLabel(status: RequestStatus): string {
  switch (status) {
    case 'pending':
      return 'Pending';
    case 'approved':
      return 'Approved';
    case 'processing':
      return 'Processing';
    case 'partially_available':
      return 'Partial';
    case 'available':
      return 'Available';
    case 'declined':
      return 'Declined';
    case 'cancelled':
      return 'Cancelled';
    case 'failed':
      return 'Failed';
    case 'archived':
      return 'Archived';
  }
}

function formatDate(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
}
</script>

<template>
  <div class="space-y-4">
    <CommandBar>
      <template #left>
        <PageTabs
          v-model="activeTab"
          :tabs="tabs"
          aria-label="Request views"
        />
      </template>

      <template #actions>
        <div v-if="activeTab !== 'issues'" class="flex flex-wrap items-center gap-2">
          <div class="relative w-full sm:w-44">
            <Search
              class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-subtle"
            />
            <input
              v-model="searchQuery"
              type="search"
              aria-label="Search requests by title"
              placeholder="Search titles…"
              class="w-full rounded-md border border-border bg-card pl-8 pr-2.5 py-1.5 text-base sm:text-xs text-fg placeholder:text-muted focus:border-accent focus:outline-none"
            />
          </div>

          <UiSelect
            v-if="canManage && activeTab !== 'mine' && requesterFilterOptions.length > 1"
            v-model="requesterFilter"
            :options="requesterFilterOptions"
            aria-label="Filter by requester"
            size="sm"
          />

          <UiSelect
            v-if="activeTab !== 'pending'"
            v-model="statusFilter"
            :options="STATUS_FILTER_OPTIONS"
            aria-label="Filter by status"
            size="sm"
          />

          <UiSelect
            v-model="mediaTypeFilter"
            :options="MEDIA_TYPE_FILTER_OPTIONS"
            aria-label="Filter by media type"
            size="sm"
          />

          <button
            type="button"
            aria-label="Refresh requests"
            class="inline-flex items-center gap-1.5 rounded-md border border-border bg-card px-2.5 py-1.5 text-xs font-medium text-fg hover:bg-obi cursor-pointer"
            :disabled="loading"
            @click="loadData(false)"
          >
            <RefreshCw class="h-3.5 w-3.5" :class="loading ? 'animate-spin' : ''" />
            <span class="hidden sm:inline">Refresh</span>
          </button>
        </div>
      </template>
    </CommandBar>

    <IssuesTabPanel
      v-if="activeTab === 'issues'"
      @summary-changed="refreshIssueSummary"
    />

    <template v-else>
    <!-- Quota summary strip -->
    <div
      v-if="quota"
      class="grid grid-cols-1 gap-2.5 sm:grid-cols-2 rounded-lg border border-border bg-card p-3"
    >
      <div class="flex items-center justify-between gap-3 rounded-md bg-obi/60 px-3 py-2">
        <div class="flex items-center gap-2 text-xs font-medium text-fg">
          <Film class="h-4 w-4 text-accent shrink-0" />
          <span>Movie Quota</span>
        </div>
        <span class="font-mono text-xs text-fg">
          <template v-if="quota.movie.unlimited">Unlimited</template>
          <template v-else>
            {{ quota.movie.remaining ?? 0 }} / {{ quota.movie.limit }} left
            <span class="text-muted">({{ quota.movie.window_days }}d)</span>
          </template>
        </span>
      </div>
      <div class="flex items-center justify-between gap-3 rounded-md bg-obi/60 px-3 py-2">
        <div class="flex items-center gap-2 text-xs font-medium text-fg">
          <Tv class="h-4 w-4 text-accent shrink-0" />
          <span>TV Quota</span>
        </div>
        <span class="font-mono text-xs text-fg">
          <template v-if="quota.tv.unlimited">Unlimited</template>
          <template v-else>
            {{ quota.tv.remaining ?? 0 }} / {{ quota.tv.limit }}
            {{ quota.tv_quota_mode === 'season' ? 'seasons' : 'series' }} left
            <span class="text-muted">({{ quota.tv.window_days }}d)</span>
          </template>
        </span>
      </div>
    </div>

    <div
      v-if="actionError || loadError"
      role="alert"
      class="flex items-start gap-2 rounded-lg border border-err/40 bg-err-soft px-3.5 py-2.5 text-xs text-err"
    >
      <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
      <span>{{ actionError || loadError }}</span>
    </div>

    <!-- Loading -->
    <div
      v-if="loading && items.length === 0"
      data-requests-skeleton
      role="status"
      aria-label="Loading requests"
      class="space-y-2.5"
    >
      <span class="sr-only">Loading requests…</span>
      <div
        v-for="n in 3"
        :key="`req-sk-${n}`"
        class="flex items-start gap-3 rounded-xl border border-border bg-card p-3.5"
      >
        <div class="skeleton h-20 w-14 shrink-0 rounded" />
        <div class="flex-1 min-w-0 space-y-2 pt-1">
          <div class="skeleton h-4 w-48 rounded" />
          <div class="skeleton h-3 w-64 max-w-full rounded" />
          <div class="skeleton h-3 w-32 rounded" />
        </div>
      </div>
    </div>

    <!-- Empty state -->
    <div
      v-else-if="items.length === 0"
      class="flex flex-col items-center justify-center rounded-xl border border-border bg-card py-14 px-4 text-center"
    >
      <Inbox class="h-9 w-9 text-muted/60 mb-3" />
      <h3 class="text-sm font-semibold text-fg">
        {{ activeTab === 'pending' ? 'No pending requests' : 'No requests yet' }}
      </h3>
      <p class="mt-1 max-w-sm text-xs text-muted">
        {{
          activeTab === 'pending'
            ? 'All user requests have been reviewed.'
            : 'Browse Discover or Search to request movies and shows.'
        }}
      </p>
      <RouterLink
        v-if="activeTab !== 'pending'"
        to="/discover"
        class="mt-4 inline-flex items-center gap-1.5 rounded-md bg-accent px-3.5 py-2 text-xs font-medium text-accent-fg hover:opacity-90"
      >
        Browse Discover
      </RouterLink>
    </div>

    <!-- Bulk selection bar (managers only) -->
    <div
      v-if="canManage && items.length > 0"
      data-bulk-requests-bar
      class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border bg-card px-3 py-2 text-xs"
    >
      <label class="inline-flex items-center gap-2 text-fg cursor-pointer select-none">
        <input
          type="checkbox"
          :checked="allVisibleSelected"
          aria-label="Select all visible requests"
          class="h-4 w-4 rounded border-border accent-accent"
          @change="toggleSelectAll"
        />
        <span>
          {{ selectedIds.size > 0 ? `${selectedIds.size} selected` : 'Select all' }}
        </span>
      </label>

      <div v-if="selectedIds.size > 0" class="flex flex-wrap items-center gap-1.5">
        <button
          v-if="hasSelectedPending"
          type="button"
          class="inline-flex items-center gap-1 rounded-md border border-ok/40 bg-ok-soft px-2.5 py-1 text-xs font-medium text-ok hover:bg-ok/20 disabled:opacity-50 cursor-pointer"
          :disabled="bulkBusy"
          @click="runBulkAction('approve')"
        >
          <Check class="h-3.5 w-3.5" />
          <span>Approve</span>
        </button>
        <button
          type="button"
          class="inline-flex items-center gap-1 rounded-md border border-err/40 bg-err-soft px-2.5 py-1 text-xs font-medium text-err hover:opacity-90 disabled:opacity-50 cursor-pointer"
          :disabled="bulkBusy"
          @click="bulkDeclineOpen = true"
        >
          <X class="h-3.5 w-3.5" />
          <span>Decline</span>
        </button>
        <button
          type="button"
          class="inline-flex items-center gap-1 rounded-md border border-border bg-obi px-2.5 py-1 text-xs font-medium text-muted hover:text-err hover:border-err/40 disabled:opacity-50 cursor-pointer"
          :disabled="bulkBusy"
          @click="bulkDeleteOpen = true"
        >
          <Trash2 class="h-3.5 w-3.5" />
          <span>Delete</span>
        </button>
        <button
          type="button"
          class="rounded-md px-2 py-1 text-xs text-muted hover:text-fg cursor-pointer"
          :disabled="bulkBusy"
          @click="clearSelection"
        >
          Clear
        </button>
      </div>
    </div>

    <!-- Request cards -->
    <div v-if="items.length > 0" class="space-y-2.5">
      <article
        v-for="req in items"
        :key="String(req.id)"
        class="flex flex-col gap-3 rounded-xl border border-border bg-card p-3.5 sm:flex-row sm:items-start sm:justify-between"
      >
        <div class="flex items-start gap-3 min-w-0 flex-1">
          <input
            v-if="canManage"
            type="checkbox"
            :checked="selectedIds.has(String(req.id))"
            :aria-label="`Select request ${req.title}`"
            class="mt-1 h-4 w-4 shrink-0 rounded border-border accent-accent cursor-pointer"
            @change="toggleSelect(req.id)"
          />
          <!-- Poster -->
          <component
            :is="requestHref(req) ? RouterLink : 'div'"
            :to="requestHref(req) ?? undefined"
            class="h-20 w-14 shrink-0 overflow-hidden rounded border border-border bg-obi flex items-center justify-center"
          >
            <img
              v-if="req.poster_url"
              :src="req.poster_url"
              :alt="req.title"
              class="h-full w-full object-cover"
            />
            <Film v-else-if="req.media_type === 'movie'" class="h-5 w-5 text-muted" />
            <Sparkles v-else-if="req.media_type === 'anime'" class="h-5 w-5 text-muted" />
            <Tv v-else class="h-5 w-5 text-muted" />
          </component>

          <!-- Details -->
          <div class="min-w-0 flex-1 space-y-1.5">
            <div class="flex flex-wrap items-center gap-1.5">
              <RouterLink
                v-if="requestHref(req)"
                :to="requestHref(req)!"
                class="text-sm font-semibold text-fg hover:text-accent transition-colors"
              >
                {{ req.title }}
              </RouterLink>
              <span v-else class="text-sm font-semibold text-fg">{{ req.title }}</span>
              <span v-if="req.year" class="font-mono text-xs text-muted">{{ req.year }}</span>
              <span
                class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-mono text-[10px] font-semibold uppercase tracking-wide"
                :class="statusPillClass(req.status)"
              >
                <CheckCircle2 v-if="req.status === 'available'" class="h-3 w-3" />
                <Clock v-else-if="req.status === 'pending'" class="h-3 w-3" />
                <XCircle v-else-if="req.status === 'declined' || req.status === 'failed'" class="h-3 w-3" />
                {{ statusLabel(req.status) }}
              </span>
              <span
                v-if="progressForRequest(req)"
                data-time-to-couch-pill
                class="inline-flex items-center gap-1 rounded-full border border-info/40 bg-info-soft px-2 py-0.5 font-mono text-[10px] font-semibold text-info tabular-nums"
              >
                <Loader2 class="h-3 w-3 animate-spin" />
                <span>
                  {{ formatStage(progressForRequest(req)!.stage) }}
                  <template v-if="progressForRequest(req)!.stage === 'downloading'">
                    {{ Math.round(progressForRequest(req)!.progress_pct) }}%
                    <template v-if="formatEta(progressForRequest(req)!.eta_secs)">
                      · {{ formatEta(progressForRequest(req)!.eta_secs) }}
                    </template>
                  </template>
                </span>
              </span>
            </div>

            <div class="flex flex-wrap items-center gap-2 text-xs text-muted">
              <span class="rounded border border-border bg-obi px-1.5 py-0.5 font-mono text-[11px] text-fg">
                {{ req.quality_profile_name }}
              </span>
              <span class="uppercase font-mono text-[10px]">{{ req.media_type }}</span>
              <span>· Requested by <strong class="font-medium text-fg">{{ req.username }}</strong></span>
              <span>· {{ formatDate(req.created_at) }}</span>
            </div>

            <!-- Season chips -->
            <div v-if="req.seasons.length > 0" class="flex flex-wrap items-center gap-1">
              <span
                v-for="s in req.seasons"
                :key="String(s.id)"
                class="rounded px-1.5 py-0.5 font-mono text-[10px] font-medium"
                :class="statusPillClass(s.status)"
              >
                {{ s.season_number === 0 ? 'Specials' : `S${String(s.season_number).padStart(2, '0')}` }}
              </span>
              <span
                v-if="req.monitor_future_seasons"
                class="rounded border border-border bg-obi px-1.5 py-0.5 font-mono text-[10px] text-muted"
              >
                + Future
              </span>
            </div>

            <p v-if="req.note" class="text-xs text-muted italic">
              “{{ req.note }}”
            </p>
            <p v-if="req.decline_reason" class="text-xs text-err">
              Declined: {{ req.decline_reason }}
            </p>
            <p v-if="req.failure_reason" class="text-xs text-err">
              Fulfillment error: {{ req.failure_reason }}
            </p>
          </div>
        </div>

        <!-- Actions (always visible, mobile friendly) -->
        <div class="flex flex-wrap items-center gap-2 shrink-0 sm:justify-end">
          <template v-if="canManage && req.status === 'pending'">
            <button
              type="button"
              class="inline-flex items-center gap-1 rounded-md border border-ok/40 bg-ok-soft px-3 py-1.5 text-xs font-medium text-ok hover:bg-ok/20 disabled:opacity-50 cursor-pointer"
              :disabled="isBusy(req.id)"
              @click="handleApprove(req)"
            >
              <Loader2 v-if="isBusy(req.id)" class="h-3.5 w-3.5 animate-spin" />
              <Check v-else class="h-3.5 w-3.5" />
              <span>Approve</span>
            </button>
            <button
              type="button"
              class="inline-flex items-center gap-1 rounded-md border border-border bg-obi px-2.5 py-1.5 text-xs font-medium text-fg hover:border-accent disabled:opacity-50 cursor-pointer"
              :disabled="isBusy(req.id)"
              @click="openEditApproveModal(req, 'approve')"
            >
              <SlidersHorizontal class="h-3.5 w-3.5" />
              <span>Options</span>
            </button>
            <button
              type="button"
              class="inline-flex items-center gap-1 rounded-md border border-border bg-card px-2.5 py-1.5 text-xs font-medium text-muted hover:text-fg hover:border-accent disabled:opacity-50 cursor-pointer"
              :disabled="isBusy(req.id)"
              @click="openEditApproveModal(req, 'edit')"
            >
              <Pencil class="h-3.5 w-3.5" />
              <span>Edit</span>
            </button>
            <button
              type="button"
              class="inline-flex items-center gap-1 rounded-md border border-err/40 bg-err-soft px-3 py-1.5 text-xs font-medium text-err hover:opacity-90 disabled:opacity-50 cursor-pointer"
              :disabled="isBusy(req.id)"
              @click="openDecline(req)"
            >
              <X class="h-3.5 w-3.5" />
              <span>Decline</span>
            </button>
          </template>

          <template v-if="canManage && req.status === 'failed'">
            <button
              type="button"
              class="inline-flex items-center gap-1 rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-accent-fg hover:opacity-90 disabled:opacity-50 cursor-pointer"
              :disabled="isBusy(req.id)"
              @click="handleRetry(req)"
            >
              <Loader2 v-if="isBusy(req.id)" class="h-3.5 w-3.5 animate-spin" />
              <RotateCcw v-else class="h-3.5 w-3.5" />
              <span>Retry</span>
            </button>
          </template>

          <button
            v-if="
              !canManage &&
              req.status === 'pending' &&
              auth.canWrite &&
              String(req.user_id) === String(auth.principal?.user_id)
            "
            type="button"
            class="inline-flex items-center gap-1 rounded-md border border-border bg-card px-3 py-1.5 text-xs font-medium text-fg hover:border-accent cursor-pointer"
            @click="openEditApproveModal(req, 'edit')"
          >
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>

          <button
            v-if="!canManage && req.status === 'pending' && auth.canWrite"
            type="button"
            class="inline-flex items-center gap-1 rounded-md border border-border bg-obi px-3 py-1.5 text-xs font-medium text-muted hover:text-err hover:border-err/40 cursor-pointer"
            @click="deleteTarget = req"
          >
            <X class="h-3.5 w-3.5" />
            <span>Cancel</span>
          </button>

          <button
            v-if="canManage"
            type="button"
            aria-label="Delete request"
            class="inline-flex items-center gap-1 rounded-md border border-border bg-card px-2.5 py-1.5 text-xs text-muted hover:text-err hover:border-err/40 cursor-pointer"
            @click="deleteTarget = req"
          >
            <Trash2 class="h-3.5 w-3.5" />
            <span class="sm:hidden">Delete</span>
          </button>
        </div>
      </article>

      <!-- Pagination -->
      <div
        v-if="page > 1 || hasMore"
        class="flex items-center justify-between pt-2 text-xs text-muted"
      >
        <span>Showing page {{ page }} ({{ total }} total)</span>
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="rounded border border-border bg-card px-3 py-1.5 text-xs font-medium text-fg disabled:opacity-40 cursor-pointer"
            :disabled="page <= 1 || loading"
            @click="page -= 1; loadData(false)"
          >
            Previous
          </button>
          <button
            type="button"
            class="rounded border border-border bg-card px-3 py-1.5 text-xs font-medium text-fg disabled:opacity-40 cursor-pointer"
            :disabled="!hasMore || loading"
            @click="page += 1; loadData(false)"
          >
            Next
          </button>
        </div>
      </div>
    </div>

    </template>

    <!-- Decline Reason Modal -->
    <ArchitecturalModal
      :open="declineTarget !== null"
      title="Decline Request"
      :subtitle="declineTarget?.title ?? null"
      size="sm"
      :busy="declining"
      @close="declineTarget = null"
    >
      <div class="space-y-2">
        <label for="decline-reason-input" class="text-xs font-medium text-fg">
          Reason <span class="font-normal text-muted">(optional, shown to requester)</span>
        </label>
        <textarea
          id="decline-reason-input"
          v-model="declineReason"
          rows="3"
          maxlength="500"
          placeholder="e.g., Not yet released on digital, or already available in another library…"
          class="w-full rounded-md border border-border bg-obi px-3 py-2 text-base sm:text-sm text-fg placeholder:text-muted focus:border-accent focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
        />
      </div>
      <template #footer>
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="rounded-md border border-border bg-card px-3 py-1.5 text-sm text-fg hover:bg-obi cursor-pointer"
            :disabled="declining"
            @click="declineTarget = null"
          >
            Cancel
          </button>
          <button
            type="button"
            class="inline-flex items-center gap-1.5 rounded-md border border-err/45 bg-err-soft px-3.5 py-1.5 text-sm font-medium text-err hover:bg-err/20 disabled:opacity-50 cursor-pointer"
            :disabled="declining"
            @click="confirmDecline"
          >
            <Loader2 v-if="declining" class="h-4 w-4 animate-spin" />
            <span>Decline Request</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>

    <!-- Edit / Edit & Approve Modal -->
    <EditOrApproveRequestModal
      :open="editApproveOpen"
      :mode="editApproveMode"
      :request="editApproveTarget"
      @close="editApproveOpen = false"
      @saved="handleModalSaved"
    />

    <!-- Bulk Decline Modal -->
    <ArchitecturalModal
      :open="bulkDeclineOpen"
      title="Decline Selected Requests"
      :subtitle="`${selectedIds.size} request(s)`"
      size="sm"
      :busy="bulkBusy"
      @close="bulkDeclineOpen = false"
    >
      <div class="space-y-2">
        <label for="bulk-decline-reason-input" class="text-xs font-medium text-fg">
          Reason <span class="font-normal text-muted">(optional, applied to all selected)</span>
        </label>
        <textarea
          id="bulk-decline-reason-input"
          v-model="bulkDeclineReason"
          rows="3"
          maxlength="500"
          class="w-full rounded-md border border-border bg-obi px-3 py-2 text-base sm:text-sm text-fg placeholder:text-muted focus:border-accent focus:outline-none"
        />
      </div>
      <template #footer>
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="rounded-md border border-border bg-card px-3 py-1.5 text-sm text-fg hover:bg-obi cursor-pointer"
            :disabled="bulkBusy"
            @click="bulkDeclineOpen = false"
          >
            Cancel
          </button>
          <button
            type="button"
            class="inline-flex items-center gap-1.5 rounded-md border border-err/45 bg-err-soft px-3.5 py-1.5 text-sm font-medium text-err hover:bg-err/20 disabled:opacity-50 cursor-pointer"
            :disabled="bulkBusy"
            @click="runBulkAction('decline', bulkDeclineReason.trim() || null)"
          >
            <Loader2 v-if="bulkBusy" class="h-4 w-4 animate-spin" />
            <span>Decline Selected</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>

    <!-- Bulk Delete Confirm Modal -->
    <ConfirmModal
      :open="bulkDeleteOpen"
      title="Delete Selected Requests"
      :message="`Delete ${selectedIds.size} selected request(s)? Existing library files will not be touched.`"
      confirm-label="Delete"
      danger
      :busy="bulkBusy"
      @close="bulkDeleteOpen = false"
      @confirm="runBulkAction('delete')"
    />

    <!-- Cancel / Delete Confirm Modal -->
    <ConfirmModal
      :open="deleteTarget !== null"
      :title="canManage ? 'Delete Request' : 'Cancel Request'"
      :message="
        canManage
          ? `Delete request for '${deleteTarget?.title ?? ''}'? Existing library files will not be touched.`
          : `Cancel your pending request for '${deleteTarget?.title ?? ''}'? Your request quota slot will be restored immediately.`
      "
      :confirm-label="canManage ? 'Delete' : 'Cancel Request'"
      danger
      :busy="deleting"
      @close="deleteTarget = null"
      @confirm="confirmDeleteOrCancel"
    />
  </div>
</template>

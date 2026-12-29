<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import {
  ChevronLeft,
  ChevronRight,
  FolderSync,
  Loader2,
  RefreshCw,
  Search,
  ShieldAlert,
  XCircle,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import type { LibraryResponse } from '@/api/libraries';
import {
  applyOrganize,
  applyOrganizeBulk,
  previewOrganizeBulk,
  type BulkOrganizePreviewPageResponse,
  type BulkOrganizeTargetPreviewResponse,
} from '@/api/mediaManagement';
import { cancelJob, getJob } from '@/api/system';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { useJobsStore } from '@/stores/jobs';

interface BulkOrganizeFailureItem {
  version_target_id: string | number;
  title: string;
  error: string;
}

interface BulkOrganizeJobReport {
  total_targets: number;
  processed_targets: number;
  renamed_targets: number;
  renamed_files: number;
  skipped_files: number;
  failed_targets: number;
  cancelled: boolean;
  failures: BulkOrganizeFailureItem[];
}

const props = defineProps<{
  libraries: LibraryResponse[];
  isReadOnlyEffective: boolean;
}>();

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
}>();

const ORGANIZE_PAGE_SIZE = 50;
const jobsStore = useJobsStore();

const selectedLibraryId = ref('all');
const organizeSearch = ref('');
const appliedSearch = ref('');
const searchPending = ref(false);
const organizePage = ref(1);
const showOnlyChanged = ref(true);
const bulkPreview = ref<BulkOrganizePreviewPageResponse | null>(null);
const loadingBulkPreview = ref(false);
const applyingTargetId = ref<string | null>(null);
const queueingBulk = ref(false);
const cancellingBulk = ref(false);
const excludedTargetIds = ref<Set<string>>(new Set());
const expandedDiffIds = ref<Set<string>>(new Set());
const activeBulkJobId = ref<string | null>(null);
const lastBulkReport = ref<BulkOrganizeJobReport | null>(null);
const showFailureDetails = ref(false);

type OrganizeConfirmAction =
  | { kind: 'bulk' }
  | { kind: 'single'; targetId: string; title: string; changedFiles: number }
  | { kind: 'cancel'; jobId: string };

const pendingConfirm = ref<OrganizeConfirmAction | null>(null);
const confirmError = ref<string | null>(null);

const selectedLibraryName = computed(() => {
  if (selectedLibraryId.value === 'all') return 'all libraries';
  return (
    props.libraries.find((l) => String(l.id) === selectedLibraryId.value)?.name ??
    'selected library'
  );
});

const confirmBusy = computed(
  () => queueingBulk.value || Boolean(applyingTargetId.value) || cancellingBulk.value,
);

const confirmTitle = computed(() => {
  if (!pendingConfirm.value) return '';
  if (pendingConfirm.value.kind === 'bulk') return 'Rename & Organize Library Files?';
  if (pendingConfirm.value.kind === 'single') return `Rename Files for "${pendingConfirm.value.title}"?`;
  return 'Cancel Bulk Organize Job?';
});

const confirmMessage = computed(() => {
  const act = pendingConfirm.value;
  if (!act) return null;
  if (act.kind === 'bulk') {
    const exclNote =
      excludedTargetIds.value.size > 0
        ? ` (${excludedTargetIds.value.size.toLocaleString()} excluded)`
        : '';
    return `Rename and move files on disk for ${effectiveRenameCount.value.toLocaleString()} title(s) in ${selectedLibraryName.value}${exclNote} using your active naming templates?`;
  }
  if (act.kind === 'single') {
    return `Rename and move ${act.changedFiles.toLocaleString()} file(s) on disk for "${act.title}" using your active naming templates?`;
  }
  return `Cancel bulk organize job #${act.jobId}? The title currently being processed will finish, and remaining titles will be skipped.`;
});

const confirmLabel = computed(() => {
  if (!pendingConfirm.value) return 'Confirm';
  if (pendingConfirm.value.kind === 'bulk') return `Rename All (${effectiveRenameCount.value.toLocaleString()})`;
  if (pendingConfirm.value.kind === 'single') return 'Rename Files';
  return 'Cancel Job';
});

function closeConfirm(): void {
  pendingConfirm.value = null;
  confirmError.value = null;
}

function requestBulkOrganize(): void {
  if (effectiveRenameCount.value === 0 || props.isReadOnlyEffective) return;
  confirmError.value = null;
  pendingConfirm.value = { kind: 'bulk' };
}

function requestSingleOrganize(targetId: string, title: string, changedFiles: number): void {
  if (props.isReadOnlyEffective) return;
  confirmError.value = null;
  pendingConfirm.value = { kind: 'single', targetId, title, changedFiles };
}

function requestCancelBulkOrganize(): void {
  const job = activeBulkJob.value;
  if (!job || cancellingBulk.value) return;
  confirmError.value = null;
  pendingConfirm.value = { kind: 'cancel', jobId: job.jobId };
}

async function executeConfirmedAction(): Promise<void> {
  const act = pendingConfirm.value;
  if (!act) return;
  if (act.kind === 'bulk') {
    await handleApplyBulkOrganize();
  } else if (act.kind === 'single') {
    await handleApplyOrganize(act.targetId, act.title);
  } else {
    await handleCancelBulkOrganize();
  }
}

let bulkPreviewAbort: AbortController | null = null;
let organizeSearchTimer: ReturnType<typeof setTimeout> | null = null;
let isDisposed = false;
let bulkReportSeq = 0;

function targetKey(item: BulkOrganizeTargetPreviewResponse): string {
  return String(item.version_target_id);
}

const activeBulkJob = computed(() => {
  if (activeBulkJobId.value) {
    const tracked = jobsStore.get(activeBulkJobId.value);
    if (tracked && tracked.state === 'running') return tracked;
  }
  return (
    Object.values(jobsStore.jobs).find(
      (j) => j.kind === 'organize_apply_bulk' && j.state === 'running',
    ) ?? null
  );
});

const bulkJobPercent = computed(() => {
  const j = activeBulkJob.value;
  if (!j || j.total <= 0) return 0;
  return Math.max(0, Math.min(100, Math.round((j.current / j.total) * 100)));
});

const organizeTotalPages = computed(() => {
  if (!bulkPreview.value) return 1;
  return Math.max(1, Math.ceil(bulkPreview.value.total / bulkPreview.value.page_size));
});

const effectiveRenameCount = computed(() => {
  const needing = bulkPreview.value?.targets_needing_rename ?? 0;
  return Math.max(0, needing - excludedTargetIds.value.size);
});

function isTargetIncluded(targetId: string): boolean {
  return !excludedTargetIds.value.has(targetId);
}

function toggleOrganizeInclude(targetId: string): void {
  const next = new Set(excludedTargetIds.value);
  if (next.has(targetId)) next.delete(targetId);
  else next.add(targetId);
  excludedTargetIds.value = next;
}

function toggleDiffExpanded(targetId: string): void {
  const next = new Set(expandedDiffIds.value);
  if (next.has(targetId)) next.delete(targetId);
  else next.add(targetId);
  expandedDiffIds.value = next;
}

function clearExclusions(): void {
  excludedTargetIds.value = new Set();
}

async function loadBulkOrganizePreview(resetPage = false): Promise<void> {
  if (resetPage) organizePage.value = 1;
  if (bulkPreviewAbort) {
    bulkPreviewAbort.abort();
    bulkPreviewAbort = null;
  }
  const controller = new AbortController();
  bulkPreviewAbort = controller;

  const search = organizeSearch.value.trim();
  appliedSearch.value = search;
  loadingBulkPreview.value = true;
  emit('error', '');
  try {
    const res = await previewOrganizeBulk(
      {
        library_id: selectedLibraryId.value === 'all' ? null : selectedLibraryId.value,
        search: search || null,
        only_changed: showOnlyChanged.value,
        page: organizePage.value,
        page_size: ORGANIZE_PAGE_SIZE,
      },
      controller.signal,
    );
    if (controller.signal.aborted || isDisposed) return;
    bulkPreview.value = res;
  } catch (err) {
    if (controller.signal.aborted || isDisposed) return;
    if (err instanceof DOMException && err.name === 'AbortError') return;
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to scan library for renames.');
  } finally {
    if (bulkPreviewAbort === controller) {
      bulkPreviewAbort = null;
      loadingBulkPreview.value = false;
    }
  }
}

async function handleApplyOrganize(targetId: string, title: string): Promise<void> {
  if (applyingTargetId.value !== null || props.isReadOnlyEffective) return;
  applyingTargetId.value = targetId;
  confirmError.value = null;
  emit('error', '');
  emit('feedback', '');
  try {
    const job = await applyOrganize(targetId);
    jobsStore.track(job.job_id, 'organize_apply');
    if (excludedTargetIds.value.has(targetId)) {
      const next = new Set(excludedTargetIds.value);
      next.delete(targetId);
      excludedTargetIds.value = next;
    }
    closeConfirm();
    emit('feedback', `Rename job queued for "${title}" (job #${job.job_id}).`);
  } catch (err) {
    const msg = err instanceof ApiClientError ? err.message : 'Failed to queue rename job.';
    confirmError.value = msg;
    emit('error', msg);
  } finally {
    applyingTargetId.value = null;
  }
}

async function handleApplyBulkOrganize(): Promise<void> {
  if (
    queueingBulk.value ||
    searchPending.value ||
    effectiveRenameCount.value === 0 ||
    props.isReadOnlyEffective
  ) {
    return;
  }
  queueingBulk.value = true;
  confirmError.value = null;
  emit('error', '');
  emit('feedback', '');
  lastBulkReport.value = null;
  showFailureDetails.value = false;
  try {
    const job = await applyOrganizeBulk({
      library_id: selectedLibraryId.value === 'all' ? null : selectedLibraryId.value,
      search: appliedSearch.value || null,
      exclude_target_ids: Array.from(excludedTargetIds.value),
    });
    activeBulkJobId.value = job.job_id;
    jobsStore.track(
      job.job_id,
      'organize_apply_bulk',
      selectedLibraryId.value === 'all' ? null : selectedLibraryId.value,
    );
    closeConfirm();
    emit(
      'feedback',
      `Bulk organize job #${job.job_id} queued for ${effectiveRenameCount.value.toLocaleString()} title(s).`,
    );
  } catch (err) {
    const msg = err instanceof ApiClientError ? err.message : 'Failed to queue bulk organize job.';
    confirmError.value = msg;
    emit('error', msg);
  } finally {
    queueingBulk.value = false;
  }
}

async function handleCancelBulkOrganize(): Promise<void> {
  const job = activeBulkJob.value;
  if (!job || cancellingBulk.value) return;
  cancellingBulk.value = true;
  confirmError.value = null;
  emit('error', '');
  try {
    await cancelJob(job.jobId);
    closeConfirm();
    emit('feedback', `Cancellation requested for bulk organize job #${job.jobId}. Finishing current title…`);
  } catch (err) {
    const msg = err instanceof ApiClientError ? err.message : 'Failed to cancel bulk organize job.';
    confirmError.value = msg;
    emit('error', msg);
  } finally {
    cancellingBulk.value = false;
  }
}

function goToOrganizePage(nextPage: number): void {
  const clamped = Math.max(1, Math.min(organizeTotalPages.value, nextPage));
  if (clamped === organizePage.value) return;
  organizePage.value = clamped;
  void loadBulkOrganizePreview(false);
}

function applyBulkReportFeedback(
  report: BulkOrganizeJobReport,
  forceCancelled: boolean,
): void {
  lastBulkReport.value = report;
  if (forceCancelled || report.cancelled) {
    emit(
      'feedback',
      `Bulk organize cancelled after ${report.processed_targets.toLocaleString()} of ${report.total_targets.toLocaleString()} title(s): renamed ${report.renamed_files.toLocaleString()} file(s).`,
    );
  } else {
    emit(
      'feedback',
      `Bulk organize complete: renamed ${report.renamed_files.toLocaleString()} file(s) across ${report.renamed_targets.toLocaleString()} title(s).`,
    );
  }
  if (report.failed_targets > 0) {
    emit('error', `${report.failed_targets.toLocaleString()} title(s) failed during bulk organize.`);
  }
}

useSseEvent('job.completed', (ev) => {
  if (ev.kind === 'organize_apply_bulk') {
    if (activeBulkJobId.value === ev.job_id) activeBulkJobId.value = null;
    const seq = ++bulkReportSeq;
    void getJob(ev.job_id)
      .then((job) => {
        if (isDisposed || seq !== bulkReportSeq) return;
        const report = job.result as BulkOrganizeJobReport | null | undefined;
        if (report && typeof report.renamed_files === 'number') {
          applyBulkReportFeedback(report, false);
        }
      })
      .catch(() => undefined);
    excludedTargetIds.value = new Set();
    void loadBulkOrganizePreview(true);
  } else if (ev.kind === 'organize_apply') {
    void loadBulkOrganizePreview(false);
  }
});

useSseEvent('job.failed', (ev) => {
  if (ev.kind !== 'organize_apply_bulk') return;
  if (activeBulkJobId.value === ev.job_id) activeBulkJobId.value = null;
  const seq = ++bulkReportSeq;
  // `JobEngine` emits `job.failed` ("Job cancelled") for cancelled jobs; inspect the job record
  // so cancelled runs surface neutral partial progress instead of a false failure banner.
  void getJob(ev.job_id)
    .then((job) => {
      if (isDisposed || seq !== bulkReportSeq) return;
      const report = job.result as BulkOrganizeJobReport | null | undefined;
      const isCancelled = job.state === 'cancelled' || Boolean(report?.cancelled);
      if (isCancelled) {
        if (report && typeof report.renamed_files === 'number') {
          applyBulkReportFeedback(report, true);
        } else {
          emit('feedback', `Bulk organize job #${ev.job_id} was cancelled.`);
        }
      } else {
        emit('error', `Bulk organize failed: ${ev.error}`);
      }
    })
    .catch(() => {
      if (isDisposed || seq !== bulkReportSeq) return;
      emit('error', `Bulk organize failed: ${ev.error}`);
    });
  void loadBulkOrganizePreview(false);
});

watch([selectedLibraryId, showOnlyChanged], ([, ], [prevLib]) => {
  if (organizeSearchTimer) {
    clearTimeout(organizeSearchTimer);
    organizeSearchTimer = null;
  }
  searchPending.value = false;
  if (selectedLibraryId.value !== prevLib) {
    excludedTargetIds.value = new Set();
    expandedDiffIds.value = new Set();
  }
  void loadBulkOrganizePreview(true);
});

watch(organizeSearch, () => {
  if (organizeSearchTimer) clearTimeout(organizeSearchTimer);
  searchPending.value = true;
  organizeSearchTimer = setTimeout(() => {
    organizeSearchTimer = null;
    searchPending.value = false;
    excludedTargetIds.value = new Set();
    void loadBulkOrganizePreview(true);
  }, 250);
});

onMounted(() => {
  void loadBulkOrganizePreview(true);
});

onBeforeUnmount(() => {
  isDisposed = true;
  if (organizeSearchTimer) clearTimeout(organizeSearchTimer);
  if (bulkPreviewAbort) {
    bulkPreviewAbort.abort();
    bulkPreviewAbort = null;
  }
});
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <div class="flex items-center gap-2">
        <FolderSync class="h-3.5 w-3.5 text-accent" />
        <span class="micro-label">BULK ORGANIZE &amp; RENAME</span>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <select
          v-model="selectedLibraryId"
          :disabled="Boolean(activeBulkJob)"
          class="field w-auto max-w-full text-base sm:text-sm disabled:opacity-50"
          aria-label="Select library"
        >
          <option value="all">All Libraries</option>
          <option v-for="lib in libraries" :key="String(lib.id)" :value="String(lib.id)">
            {{ lib.name }} ({{ lib.media_type }})
          </option>
        </select>
        <div class="relative">
          <Search class="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
          <input
            v-model="organizeSearch"
            type="text"
            placeholder="Filter titles…"
            aria-label="Filter organize titles"
            :disabled="Boolean(activeBulkJob)"
            class="field w-44 sm:w-52 pl-8 text-base sm:text-sm disabled:opacity-50"
          />
        </div>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="loadingBulkPreview || Boolean(activeBulkJob)"
          @click="loadBulkOrganizePreview(false)"
        >
          <Loader2 v-if="loadingBulkPreview" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>{{ loadingBulkPreview ? 'Scanning…' : 'Rescan' }}</span>
        </button>
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="
            queueingBulk ||
            loadingBulkPreview ||
            searchPending ||
            Boolean(activeBulkJob) ||
            effectiveRenameCount === 0 ||
            isReadOnlyEffective
          "
          @click="requestBulkOrganize"
        >
          <Loader2 v-if="queueingBulk" class="h-3.5 w-3.5 animate-spin" />
          <FolderSync v-else class="h-3.5 w-3.5" />
          <span>Rename All ({{ effectiveRenameCount.toLocaleString() }})</span>
        </button>
      </div>
    </header>

    <div
      v-if="isReadOnlyEffective"
      class="border-b border-warn/40 bg-warn-soft px-4 py-2 text-xs text-warn flex items-center gap-2"
    >
      <ShieldAlert class="h-4 w-4 shrink-0" />
      <span>Read-Only Safe Mode is active. You can preview renames, but applying changes is blocked.</span>
    </div>

    <div
      v-if="activeBulkJob"
      class="border-b border-accent/40 bg-accent-soft px-4 py-3 space-y-2 text-xs"
      role="status"
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0 font-mono text-fg">
          <Loader2 class="h-3.5 w-3.5 animate-spin text-accent shrink-0" />
          <span class="truncate">
            {{ activeBulkJob.message || `Organizing ${activeBulkJob.current} / ${activeBulkJob.total}…` }}
          </span>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <span class="font-mono text-[11px] text-muted tabular-nums">{{ bulkJobPercent }}%</span>
          <button
            type="button"
            class="btn btn-sm text-err"
            :disabled="cancellingBulk"
            @click="requestCancelBulkOrganize"
          >
            <XCircle class="h-3.5 w-3.5" />
            <span>{{ cancellingBulk ? 'Cancelling…' : 'Cancel' }}</span>
          </button>
        </div>
      </div>
      <div class="h-1.5 w-full bg-border rounded-ui overflow-hidden">
        <div
          class="h-full bg-accent transition-all duration-200"
          :style="{ width: `${bulkJobPercent}%` }"
        />
      </div>
    </div>

    <div
      v-if="lastBulkReport && lastBulkReport.failed_targets > 0"
      class="border-b border-err/40 bg-err-soft px-4 py-2.5 space-y-2 text-xs"
      role="alert"
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span class="font-medium text-err">
          {{ lastBulkReport.failed_targets.toLocaleString() }} title(s) could not be renamed during the last bulk organize run.
        </span>
        <button
          type="button"
          class="text-xs underline text-err cursor-pointer"
          @click="showFailureDetails = !showFailureDetails"
        >
          {{ showFailureDetails ? 'Hide details' : 'View failed titles' }}
        </button>
      </div>
      <div
        v-if="showFailureDetails"
        class="max-h-56 overflow-y-auto divide-y divide-err/20 border border-err/30 bg-bg rounded-ui font-mono text-[11px]"
      >
        <div
          v-for="f in lastBulkReport.failures"
          :key="String(f.version_target_id)"
          class="px-3 py-1.5 flex flex-col sm:flex-row sm:items-center sm:justify-between gap-1"
        >
          <span class="font-semibold text-fg">{{ f.title }}</span>
          <span class="text-err break-all">{{ f.error }}</span>
        </div>
      </div>
    </div>

    <div
      v-if="bulkPreview"
      class="border-b border-border bg-bg px-4 py-2.5 flex flex-wrap items-center justify-between gap-3 text-xs"
    >
      <div class="flex flex-wrap items-center gap-3 font-mono tabular-nums text-muted">
        <span>Scanned <strong class="text-fg">{{ bulkPreview.total_targets_scanned.toLocaleString() }}</strong></span>
        <span>Need rename <strong class="text-accent">{{ bulkPreview.targets_needing_rename.toLocaleString() }}</strong></span>
        <span>Files <strong class="text-fg">{{ bulkPreview.files_to_rename.toLocaleString() }}</strong></span>
        <span>Clean <strong class="text-ok">{{ bulkPreview.clean_targets.toLocaleString() }}</strong></span>
        <span v-if="excludedTargetIds.size > 0" class="text-warn">
          Excluded <strong>{{ excludedTargetIds.size.toLocaleString() }}</strong>
          <button type="button" class="ml-1.5 underline cursor-pointer" @click="clearExclusions">
            Reset
          </button>
        </span>
      </div>
      <label class="inline-flex items-center gap-1.5 text-fg cursor-pointer">
        <input v-model="showOnlyChanged" type="checkbox" class="accent-[var(--accent)]" />
        <span>Only show titles needing rename</span>
      </label>
    </div>

    <div v-if="loadingBulkPreview && !bulkPreview" class="py-10 text-center text-xs font-mono text-muted">
      Scanning library naming compliance…
    </div>
    <div
      v-else-if="bulkPreview && bulkPreview.total_targets_scanned === 0"
      class="py-10 text-center text-xs font-mono text-muted"
    >
      No items with files found in this scope.
    </div>
    <div
      v-else-if="bulkPreview && bulkPreview.items.length === 0"
      class="py-10 text-center text-xs font-mono text-ok"
    >
      All {{ bulkPreview.total_targets_scanned.toLocaleString() }} scanned title(s) already match your naming templates.
    </div>
    <div v-else-if="bulkPreview" class="divide-y divide-border">
      <div v-for="item in bulkPreview.items" :key="targetKey(item)" class="p-3.5 space-y-2">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2.5 min-w-0">
            <input
              v-if="item.changed_files > 0"
              type="checkbox"
              :checked="isTargetIncluded(targetKey(item))"
              :disabled="Boolean(activeBulkJob)"
              class="accent-[var(--accent)] shrink-0"
              :aria-label="`Include ${item.title} in bulk rename`"
              @change="toggleOrganizeInclude(targetKey(item))"
            />
            <div class="min-w-0">
              <span class="text-sm font-semibold text-fg">{{ item.title }}</span>
              <span v-if="item.year" class="font-mono text-xs text-muted ml-1.5">({{ item.year }})</span>
              <span
                v-if="item.label && item.label !== 'Default'"
                class="ml-1.5 font-mono text-[10px] text-muted"
              >
                · {{ item.label }}
              </span>
              <span
                v-if="item.changed_files > 0"
                class="ml-2 px-1.5 py-0.5 font-mono text-[10px] bg-accent/15 text-accent rounded-chip tabular-nums"
              >
                {{ item.changed_files }} / {{ item.total_files }} file(s)
              </span>
              <span
                v-else
                class="ml-2 px-1.5 py-0.5 font-mono text-[10px] bg-ok-soft text-ok rounded-chip"
              >
                Clean ({{ item.total_files }})
              </span>
            </div>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <button
              v-if="item.changed_files > 0"
              type="button"
              class="btn btn-sm btn-primary"
              :disabled="
                applyingTargetId === targetKey(item) ||
                Boolean(activeBulkJob) ||
                isReadOnlyEffective
              "
              @click="requestSingleOrganize(targetKey(item), item.title, item.changed_files)"
            >
              <Loader2 v-if="applyingTargetId === targetKey(item)" class="h-3.5 w-3.5 animate-spin" />
              <FolderSync v-else class="h-3.5 w-3.5" />
              <span>Apply</span>
            </button>
          </div>
        </div>

        <div
          v-if="item.items.length > 0"
          class="border border-border bg-bg rounded-ui p-2.5 space-y-1.5 font-mono text-[11px]"
        >
          <div
            v-for="p in expandedDiffIds.has(targetKey(item)) ? item.items : item.items.slice(0, 5)"
            :key="String(p.media_file_id)"
            class="space-y-0.5"
          >
            <div class="text-muted break-all">- {{ p.current_relative_path }}</div>
            <div class="text-ok break-all">+ {{ p.proposed_relative_path }}</div>
          </div>
          <button
            v-if="item.items.length > 5"
            type="button"
            class="text-[11px] font-mono text-accent underline cursor-pointer pt-1"
            @click="toggleDiffExpanded(targetKey(item))"
          >
            {{
              expandedDiffIds.has(targetKey(item))
                ? 'Show fewer files'
                : `+${item.items.length - 5} more file(s)`
            }}
          </button>
        </div>
      </div>
    </div>

    <footer
      v-if="bulkPreview && bulkPreview.total > bulkPreview.page_size"
      class="border-t border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs font-mono text-muted tabular-nums"
    >
      <span>
        Page {{ bulkPreview.page }} of {{ organizeTotalPages }} ({{ bulkPreview.total.toLocaleString() }} matching title(s))
      </span>
      <div class="flex items-center gap-1.5">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="organizePage <= 1 || loadingBulkPreview"
          @click="goToOrganizePage(organizePage - 1)"
        >
          <ChevronLeft class="h-3.5 w-3.5" />
          <span>Prev</span>
        </button>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="!bulkPreview.has_more || loadingBulkPreview"
          @click="goToOrganizePage(organizePage + 1)"
        >
          <span>Next</span>
          <ChevronRight class="h-3.5 w-3.5" />
        </button>
      </div>
    </footer>
    <ConfirmModal
      :open="Boolean(pendingConfirm)"
      :title="confirmTitle"
      :message="confirmMessage"
      :confirm-label="confirmLabel"
      :danger="pendingConfirm?.kind === 'cancel'"
      :busy="confirmBusy"
      :error="confirmError"
      @close="closeConfirm"
      @confirm="executeConfirmedAction"
    />
  </section>
</template>

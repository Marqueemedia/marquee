<script setup lang="ts">
/**
 * Issues triage and household tracker tab rendered inside `RequestsView.vue`.
 * Supports staff 1-click zero-gap release replacement (gated on `requests.manage` +
 * `library.delete` + `queue.manage`), resolve/dismiss with note, public/staff-only comments,
 * watcher toggles, and live `issue.updated` SSE refreshes.
 */
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertCircle,
  Bell,
  BellRing,
  Captions,
  CheckCircle2,
  Film,
  Flag,
  Loader2,
  MessageSquare,
  RefreshCw,
  RotateCcw,
  Send,
  Sparkles,
  Tv,
  Wrench,
  XCircle,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import UiSelect from '@/components/primitives/UiSelect.vue';
import { resolveMediaImageUrl } from '@/lib/artwork';
import {
  addIssueComment,
  listIssues,
  replaceIssueRelease,
  resolveIssue,
  setIssueWatch,
  type MediaIssueCategory,
  type MediaIssueResponse,
  type MediaIssueStatus,
} from '@/api/issues';
import { COMMON_SUBTITLE_LANGUAGES, fixSubtitleIssue } from '@/api/subtitles';
import { listTargets } from '@/api/targets';
import { useSseEvent } from '@/composables/useSseEvent';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useToastStore } from '@/stores/toasts';

const emit = defineEmits<{
  summaryChanged: [];
}>();

const auth = useAuthStore();
const jobsStore = useJobsStore();
const toasts = useToastStore();

const canManage = computed(() => auth.canManageRequests);
const canViewLibrary = computed(() => auth.hasPermission('library.view'));
const canFixSubtitles = computed(
  () => auth.canWrite && (auth.canManageRequests || auth.hasPermission('library.manage')),
);
const canReplaceRelease = computed(
  () =>
    auth.canManageRequests &&
    auth.hasPermission('library.delete') &&
    auth.hasPermission('queue.manage'),
);

const statusFilter = ref<string>('active');
const categoryFilter = ref<string>('');
const loading = ref(true);
const loadError = ref('');
const actionError = ref('');
const issues = ref<MediaIssueResponse[]>([]);
const busyIds = ref<Set<number>>(new Set());

// Comment composer state (per issue)
const expandedComments = ref<Set<number>>(new Set());
const commentDrafts = ref<Record<number, string>>({});
const commentStaffOnly = ref<Record<number, boolean>>({});
const postingCommentIds = ref<Set<number>>(new Set());

// 1-Click Replace Release modal state
const replaceTarget = ref<MediaIssueResponse | null>(null);
const replaceVersionTargetId = ref('');
const replaceTargetOptions = ref<Array<{ value: string; label: string }>>([]);
const loadingReplaceTargets = ref(false);
const recycleImmediately = ref(false);
const replacing = ref(false);

// Resolve / Dismiss modal state
const resolveTarget = ref<{ issue: MediaIssueResponse; status: 'resolved' | 'dismissed' } | null>(null);
const resolutionNote = ref('');
const resolving = ref(false);

// Fix Subtitles modal state
const fixSubtitleTarget = ref<MediaIssueResponse | null>(null);
const fixSubtitleAction = ref<'replace' | 'sync'>('replace');
const fixSubtitleBlocklist = ref(true);
const fixSubtitleLanguage = ref('');
const fixingSubtitles = ref(false);

const STATUS_OPTIONS = [
  { value: 'active', label: 'Active (Open & Remediating)' },
  { value: '', label: 'All statuses' },
  { value: 'open', label: 'Open' },
  { value: 'remediating', label: 'Remediating' },
  { value: 'resolved', label: 'Resolved' },
  { value: 'dismissed', label: 'Dismissed' },
];

const CATEGORY_OPTIONS = [
  { value: '', label: 'All categories' },
  { value: 'video', label: 'Video' },
  { value: 'audio', label: 'Audio' },
  { value: 'subtitle', label: 'Subtitles' },
  { value: 'wrong_content', label: 'Wrong Content' },
  { value: 'other', label: 'Other' },
];

let loadSeq = 0;
let sseTimer: ReturnType<typeof setTimeout> | null = null;

function setBusy(id: number, busy: boolean): void {
  const next = new Set(busyIds.value);
  if (busy) next.add(id);
  else next.delete(id);
  busyIds.value = next;
}

const filteredIssues = computed(() => issues.value);

async function loadIssues(): Promise<void> {
  const seq = ++loadSeq;
  loading.value = true;
  loadError.value = '';
  try {
    const isActiveOnly = statusFilter.value === 'active';
    const queryStatus: MediaIssueStatus | undefined =
      statusFilter.value && !isActiveOnly
        ? (statusFilter.value as MediaIssueStatus)
        : undefined;
    const queryCategory: MediaIssueCategory | undefined = categoryFilter.value
      ? (categoryFilter.value as MediaIssueCategory)
      : undefined;
    const rows = await listIssues({
      status: queryStatus,
      active_only: isActiveOnly ? true : undefined,
      category: queryCategory,
      limit: 100,
    });
    if (seq !== loadSeq) return;
    issues.value = rows;
  } catch (err) {
    if (seq !== loadSeq) return;
    loadError.value = errorMessage(err, 'Failed to load issues.');
  } finally {
    if (seq === loadSeq) loading.value = false;
  }
}

watch([statusFilter, categoryFilter], () => {
  void loadIssues();
});

onMounted(() => {
  void loadIssues();
});

useSseEvent('issue.updated', () => {
  if (sseTimer !== null) clearTimeout(sseTimer);
  sseTimer = setTimeout(() => {
    sseTimer = null;
    void loadIssues();
    emit('summaryChanged');
  }, 250);
});

onUnmounted(() => {
  if (sseTimer !== null) {
    clearTimeout(sseTimer);
    sseTimer = null;
  }
});

function categoryLabel(cat: MediaIssueCategory): string {
  switch (cat) {
    case 'video':
      return 'Video';
    case 'audio':
      return 'Audio';
    case 'subtitle':
      return 'Subtitle';
    case 'wrong_content':
      return 'Wrong Content';
    case 'other':
    default:
      return 'Other';
  }
}

function statusPillClass(status: MediaIssueStatus): string {
  switch (status) {
    case 'open':
      return 'bg-warn-soft text-warn';
    case 'remediating':
      return 'bg-info-soft text-info';
    case 'resolved':
      return 'bg-ok-soft text-ok';
    case 'dismissed':
    default:
      return 'bg-obi text-muted';
  }
}

function statusLabel(status: MediaIssueStatus): string {
  switch (status) {
    case 'open':
      return 'Open';
    case 'remediating':
      return 'Remediating';
    case 'resolved':
      return 'Resolved';
    case 'dismissed':
      return 'Dismissed';
  }
}

function scopeText(issue: MediaIssueResponse): string {
  const parts: string[] = [];
  if (issue.target_label) parts.push(issue.target_label);
  if (issue.season_number != null && issue.episode_number != null) {
    parts.push(
      `S${String(issue.season_number).padStart(2, '0')}E${String(issue.episode_number).padStart(2, '0')}`,
    );
  } else if (issue.season_number != null) {
    parts.push(issue.season_number === 0 ? 'Specials' : `Season ${issue.season_number}`);
  }
  return parts.join(' · ');
}

function formatDate(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
}

function toggleComments(id: number): void {
  const next = new Set(expandedComments.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  expandedComments.value = next;
}

async function toggleWatch(issue: MediaIssueResponse): Promise<void> {
  if (busyIds.value.has(issue.id)) return;
  setBusy(issue.id, true);
  actionError.value = '';
  try {
    const updated = await setIssueWatch(issue.id, { watching: !issue.is_watching });
    const idx = issues.value.findIndex((i) => i.id === issue.id);
    if (idx !== -1) issues.value[idx] = updated;
  } catch (err) {
    actionError.value = errorMessage(err, 'Failed to update watcher subscription.');
  } finally {
    setBusy(issue.id, false);
  }
}

async function submitComment(issue: MediaIssueResponse): Promise<void> {
  const body = (commentDrafts.value[issue.id] ?? '').trim();
  if (!body || postingCommentIds.value.has(issue.id)) return;
  const nextPosting = new Set(postingCommentIds.value);
  nextPosting.add(issue.id);
  postingCommentIds.value = nextPosting;
  actionError.value = '';
  try {
    const created = await addIssueComment(issue.id, {
      body,
      is_staff_only: canManage.value ? Boolean(commentStaffOnly.value[issue.id]) : false,
    });
    issue.comments = [...issue.comments, created];
    commentDrafts.value = { ...commentDrafts.value, [issue.id]: '' };
  } catch (err) {
    actionError.value = errorMessage(err, 'Failed to post comment.');
  } finally {
    const done = new Set(postingCommentIds.value);
    done.delete(issue.id);
    postingCommentIds.value = done;
  }
}

async function openReplaceModal(issue: MediaIssueResponse): Promise<void> {
  replaceTarget.value = issue;
  recycleImmediately.value = false;
  replaceVersionTargetId.value = issue.version_target_id ? String(issue.version_target_id) : '';
  replaceTargetOptions.value = [];
  if (!issue.version_target_id) {
    loadingReplaceTargets.value = true;
    try {
      const page = await listTargets({
        media_item_id: Number(issue.media_item_id),
        page_size: 50,
      });
      replaceTargetOptions.value = page.items.map((t) => ({
        value: String(t.id),
        label: t.best_resolution ? `${t.label} (${t.best_resolution})` : t.label,
      }));
      if (replaceTargetOptions.value.length === 1) {
        replaceVersionTargetId.value = replaceTargetOptions.value[0]!.value;
      }
    } catch {
      replaceTargetOptions.value = [];
    } finally {
      loadingReplaceTargets.value = false;
    }
  }
}

async function confirmReplace(): Promise<void> {
  if (!replaceTarget.value || replacing.value) return;
  const target = replaceTarget.value;
  const resolvedVt = target.version_target_id
    ? String(target.version_target_id)
    : replaceVersionTargetId.value || null;
  if (!resolvedVt) {
    actionError.value = 'Select a version target before starting replacement.';
    return;
  }
  replacing.value = true;
  actionError.value = '';
  try {
    const res = await replaceIssueRelease(target.id, {
      version_target_id: resolvedVt,
      recycle_immediately: recycleImmediately.value,
    });
    replaceTarget.value = null;
    toasts.success(
      'Replacement search started',
      res.blocklisted_title
        ? `Blocklisted "${res.blocklisted_title}"`
        : target.media_title,
    );
    emit('summaryChanged');
    await loadIssues();
  } catch (err) {
    const msg = errorMessage(err, 'Failed to start release replacement.');
    actionError.value = msg;
    toasts.error('Replace failed', msg);
  } finally {
    replacing.value = false;
  }
}

function openFixSubtitlesModal(issue: MediaIssueResponse): void {
  fixSubtitleTarget.value = issue;
  fixSubtitleAction.value = 'replace';
  fixSubtitleBlocklist.value = true;
  fixSubtitleLanguage.value = '';
}

async function confirmFixSubtitles(): Promise<void> {
  if (!fixSubtitleTarget.value || fixingSubtitles.value) return;
  const target = fixSubtitleTarget.value;
  const action = fixSubtitleAction.value;
  fixingSubtitles.value = true;
  actionError.value = '';
  try {
    const res = await fixSubtitleIssue(target.id, {
      action,
      blocklist_current: action === 'replace' ? fixSubtitleBlocklist.value : false,
      language: action === 'replace' && fixSubtitleLanguage.value ? fixSubtitleLanguage.value : null,
    });
    if (res.job_id) {
      jobsStore.track(
        String(res.job_id),
        action === 'sync' ? 'subtitle_sync_timing' : 'subtitle_post_import',
      );
    }
    fixSubtitleTarget.value = null;
    toasts.success(
      action === 'sync' ? 'Subtitle timing sync queued' : 'Subtitle replacement queued',
      target.media_title,
    );
    emit('summaryChanged');
    await loadIssues();
  } catch (err) {
    const msg = errorMessage(err, 'Failed to queue subtitle fix.');
    actionError.value = msg;
    toasts.error('Fix subtitles failed', msg);
  } finally {
    fixingSubtitles.value = false;
  }
}

function openResolveModal(issue: MediaIssueResponse, status: 'resolved' | 'dismissed'): void {
  resolveTarget.value = { issue, status };
  resolutionNote.value = '';
}

async function confirmResolve(): Promise<void> {
  if (!resolveTarget.value || resolving.value) return;
  const { issue, status } = resolveTarget.value;
  resolving.value = true;
  actionError.value = '';
  try {
    await resolveIssue(issue.id, {
      status,
      resolution_note: resolutionNote.value.trim() || null,
    });
    resolveTarget.value = null;
    toasts.success(
      status === 'resolved' ? 'Issue resolved' : 'Issue dismissed',
      issue.media_title,
    );
    emit('summaryChanged');
    await loadIssues();
  } catch (err) {
    const msg = errorMessage(err, 'Failed to update issue.');
    actionError.value = msg;
    toasts.error('Update failed', msg);
  } finally {
    resolving.value = false;
  }
}
</script>

<template>
  <div class="space-y-3">
    <div class="flex flex-wrap items-center justify-end gap-2">
      <UiSelect
        v-model="statusFilter"
        :options="STATUS_OPTIONS"
        aria-label="Filter issues by status"
        size="sm"
      />
      <UiSelect
        v-model="categoryFilter"
        :options="CATEGORY_OPTIONS"
        aria-label="Filter issues by category"
        size="sm"
      />
      <button
        type="button"
        aria-label="Refresh issues"
        class="inline-flex items-center gap-1.5 rounded-md border border-border bg-card px-2.5 py-1.5 text-xs font-medium text-fg hover:bg-obi cursor-pointer"
        :disabled="loading"
        @click="loadIssues()"
      >
        <RefreshCw class="h-3.5 w-3.5" :class="loading ? 'animate-spin' : ''" />
        <span class="hidden sm:inline">Refresh</span>
      </button>
    </div>

    <div
      v-if="actionError || loadError"
      role="alert"
      class="flex items-start gap-2 rounded-lg border border-err/40 bg-err-soft px-3.5 py-2.5 text-xs text-err"
    >
      <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
      <span>{{ actionError || loadError }}</span>
    </div>

    <div v-if="loading && issues.length === 0" class="py-10 text-center text-xs font-mono text-muted">
      Loading issues…
    </div>

    <div
      v-else-if="filteredIssues.length === 0"
      class="flex flex-col items-center justify-center rounded-xl border border-border bg-card py-14 px-4 text-center"
    >
      <Flag class="h-9 w-9 text-muted/60 mb-3" />
      <h3 class="text-sm font-semibold text-fg">
        {{ statusFilter === 'active' ? 'No active issues' : 'No issues found' }}
      </h3>
      <p class="mt-1 max-w-sm text-xs text-muted">
        Playback issues reported from any movie or series detail page will appear here.
      </p>
    </div>

    <div v-else class="space-y-2.5">
      <article
        v-for="issue in filteredIssues"
        :key="issue.id"
        class="rounded-xl border border-border bg-card p-3.5 space-y-3"
      >
        <div class="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
          <div class="flex items-start gap-3 min-w-0 flex-1">
            <component
              :is="canViewLibrary ? RouterLink : 'div'"
              :to="canViewLibrary ? `/media/${issue.media_item_id}` : undefined"
              class="h-20 w-14 shrink-0 overflow-hidden rounded border border-border bg-obi flex items-center justify-center"
            >
              <img
                v-if="issue.poster_url"
                :src="resolveMediaImageUrl(issue.poster_url) ?? undefined"
                :alt="issue.media_title"
                class="h-full w-full object-cover"
              />
              <Film v-else-if="issue.media_type === 'movie'" class="h-5 w-5 text-muted" />
              <Sparkles v-else-if="issue.media_type === 'anime'" class="h-5 w-5 text-muted" />
              <Tv v-else class="h-5 w-5 text-muted" />
            </component>

            <div class="min-w-0 flex-1 space-y-1.5">
              <div class="flex flex-wrap items-center gap-1.5">
                <RouterLink
                  v-if="canViewLibrary"
                  :to="`/media/${issue.media_item_id}`"
                  class="text-sm font-semibold text-fg hover:text-accent transition-colors"
                >
                  {{ issue.media_title }}
                </RouterLink>
                <span v-else class="text-sm font-semibold text-fg">{{ issue.media_title }}</span>
                <span v-if="issue.media_year" class="font-mono text-xs text-muted">
                  {{ issue.media_year }}
                </span>
                <span
                  class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-mono text-[10px] font-semibold uppercase tracking-wide"
                  :class="statusPillClass(issue.status)"
                >
                  <Wrench v-if="issue.status === 'remediating'" class="h-3 w-3" />
                  <CheckCircle2 v-else-if="issue.status === 'resolved'" class="h-3 w-3" />
                  <XCircle v-else-if="issue.status === 'dismissed'" class="h-3 w-3" />
                  <Flag v-else class="h-3 w-3" />
                  {{ statusLabel(issue.status) }}
                </span>
                <span class="rounded border border-border bg-obi px-1.5 py-0.5 font-mono text-[10px] uppercase text-fg">
                  {{ categoryLabel(issue.category) }}
                </span>
              </div>

              <div class="flex flex-wrap items-center gap-2 text-xs text-muted">
                <span v-if="scopeText(issue)" class="font-mono text-[11px] text-fg">
                  {{ scopeText(issue) }}
                </span>
                <span v-if="issue.reported_by_username">
                  · Reported by <strong class="font-medium text-fg">{{ issue.reported_by_username }}</strong>
                </span>
                <span v-else-if="issue.is_reporter">· Reported by you</span>
                <span>· {{ formatDate(issue.created_at) }}</span>
                <span v-if="issue.watcher_count > 1" class="font-mono text-[11px]">
                  · {{ issue.watcher_count }} watching
                </span>
              </div>

              <p v-if="issue.description" class="text-xs text-fg/90 break-words">
                {{ issue.description }}
              </p>
              <p v-if="issue.resolution_note" class="text-xs text-ok break-words">
                Note: {{ issue.resolution_note }}
              </p>
            </div>
          </div>

          <div class="flex flex-wrap items-center gap-2 shrink-0 sm:justify-end">
            <button
              v-if="canFixSubtitles && issue.category === 'subtitle' && (issue.status === 'open' || issue.status === 'remediating')"
              type="button"
              data-fix-subtitles-btn
              class="inline-flex items-center gap-1 rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-accent-fg hover:opacity-90 cursor-pointer"
              @click="openFixSubtitlesModal(issue)"
            >
              <Captions class="h-3.5 w-3.5" />
              <span>Fix Subtitles</span>
            </button>

            <button
              v-if="canReplaceRelease && (issue.status === 'open' || issue.status === 'remediating')"
              type="button"
              class="inline-flex items-center gap-1 rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-accent-fg hover:opacity-90 cursor-pointer"
              @click="openReplaceModal(issue)"
            >
              <RotateCcw class="h-3.5 w-3.5" />
              <span>Replace Release</span>
            </button>

            <template v-if="canManage && (issue.status === 'open' || issue.status === 'remediating')">
              <button
                type="button"
                class="inline-flex items-center gap-1 rounded-md border border-ok/40 bg-ok-soft px-2.5 py-1.5 text-xs font-medium text-ok hover:bg-ok/20 cursor-pointer"
                @click="openResolveModal(issue, 'resolved')"
              >
                <CheckCircle2 class="h-3.5 w-3.5" />
                <span>Resolve</span>
              </button>
              <button
                type="button"
                class="inline-flex items-center gap-1 rounded-md border border-border bg-obi px-2.5 py-1.5 text-xs font-medium text-muted hover:text-fg cursor-pointer"
                @click="openResolveModal(issue, 'dismissed')"
              >
                <XCircle class="h-3.5 w-3.5" />
                <span>Dismiss</span>
              </button>
            </template>

            <button
              v-if="!canManage && (issue.status === 'open' || issue.status === 'remediating')"
              type="button"
              class="inline-flex items-center gap-1 rounded-md border px-2.5 py-1.5 text-xs font-medium cursor-pointer disabled:opacity-50"
              :class="
                issue.is_watching
                  ? 'border-accent/50 bg-accent-soft text-accent'
                  : 'border-border bg-card text-fg hover:bg-obi'
              "
              :disabled="busyIds.has(issue.id)"
              @click="toggleWatch(issue)"
            >
              <BellRing v-if="issue.is_watching" class="h-3.5 w-3.5" />
              <Bell v-else class="h-3.5 w-3.5" />
              <span>{{ issue.is_watching ? 'Watching' : 'Notify me' }}</span>
            </button>

            <button
              type="button"
              class="inline-flex items-center gap-1 rounded-md border border-border bg-card px-2.5 py-1.5 text-xs text-muted hover:text-fg cursor-pointer"
              @click="toggleComments(issue.id)"
            >
              <MessageSquare class="h-3.5 w-3.5" />
              <span>{{ issue.comments.length }}</span>
            </button>
          </div>
        </div>

        <!-- Comments & Timeline -->
        <div
          v-if="expandedComments.has(issue.id)"
          class="border-t border-border pt-3 space-y-2.5"
        >
          <div v-if="issue.comments.length === 0" class="text-xs text-muted">
            No comments yet.
          </div>
          <div v-else class="space-y-2">
            <div
              v-for="c in issue.comments"
              :key="c.id"
              class="rounded-md border px-3 py-2 text-xs space-y-0.5"
              :class="
                c.is_staff_only
                  ? 'border-warn/30 bg-warn-soft/50'
                  : c.is_system
                    ? 'border-border bg-obi/50 text-muted'
                    : 'border-border bg-obi/30'
              "
            >
              <div class="flex flex-wrap items-center gap-1.5 text-[11px] text-muted">
                <span class="font-medium text-fg">
                  {{ c.is_system ? 'System' : c.author_username || 'User' }}
                </span>
                <span
                  v-if="c.is_staff_only"
                  class="rounded bg-warn-soft px-1.5 py-0.5 font-mono text-[10px] uppercase text-warn"
                >
                  Staff only
                </span>
                <span>· {{ formatDate(c.created_at) }}</span>
              </div>
              <p class="text-fg/90 break-words">{{ c.body }}</p>
            </div>
          </div>

          <form class="flex flex-col sm:flex-row gap-2" @submit.prevent="submitComment(issue)">
            <input
              v-model="commentDrafts[issue.id]"
              type="text"
              maxlength="1000"
              placeholder="Add an update or comment…"
              class="flex-1 min-w-0 rounded-md border border-border bg-obi px-3 py-1.5 text-base sm:text-sm text-fg placeholder:text-muted focus:border-accent focus:outline-none"
            />
            <label
              v-if="canManage"
              class="inline-flex items-center gap-1.5 text-xs text-muted shrink-0 cursor-pointer select-none"
            >
              <input
                v-model="commentStaffOnly[issue.id]"
                type="checkbox"
                class="rounded border-border"
              />
              <span>Staff only</span>
            </label>
            <button
              type="submit"
              class="inline-flex items-center justify-center gap-1.5 rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-accent-fg hover:opacity-90 disabled:opacity-50 cursor-pointer shrink-0"
              :disabled="!(commentDrafts[issue.id] ?? '').trim() || postingCommentIds.has(issue.id)"
            >
              <Loader2 v-if="postingCommentIds.has(issue.id)" class="h-3.5 w-3.5 animate-spin" />
              <Send v-else class="h-3.5 w-3.5" />
              <span>Post</span>
            </button>
          </form>
        </div>
      </article>
    </div>

    <!-- 1-Click Replace Release Modal -->
    <ArchitecturalModal
      :open="replaceTarget !== null"
      title="Replace Release"
      :subtitle="replaceTarget?.media_title ?? null"
      size="sm"
      :busy="replacing"
      @close="replaceTarget = null"
    >
      <div class="space-y-3 text-xs text-fg/90">
        <p>
          This will blocklist the current release (when found in history), mark this issue as
          <strong>remediating</strong>, and enqueue a scoped replacement search. The issue
          automatically resolves and notifies watchers when the replacement imports.
        </p>
        <div v-if="replaceTarget && !replaceTarget.version_target_id" class="space-y-1.5">
          <label class="block text-xs font-medium text-fg">Version target to replace</label>
          <p v-if="loadingReplaceTargets" class="text-[11px] text-muted">Loading versions…</p>
          <UiSelect
            v-else
            v-model="replaceVersionTargetId"
            :options="replaceTargetOptions"
            aria-label="Select version target to replace"
          />
        </div>
        <label class="flex items-start gap-2 rounded-md border border-border bg-obi/60 p-2.5 cursor-pointer">
          <input
            v-model="recycleImmediately"
            type="checkbox"
            class="mt-0.5 rounded border-border"
          />
          <span class="space-y-0.5">
            <span class="block font-medium text-fg">Recycle broken file immediately</span>
            <span class="block text-[11px] text-muted">
              Leave unchecked for zero-gap replacement (keeps the current file playable until a
              replacement imports). Check for wrong content or unplayable files.
            </span>
          </span>
        </label>
      </div>
      <template #footer>
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="rounded-md border border-border bg-card px-3 py-1.5 text-sm text-fg hover:bg-obi cursor-pointer"
            :disabled="replacing"
            @click="replaceTarget = null"
          >
            Cancel
          </button>
          <button
            type="button"
            class="inline-flex items-center gap-1.5 rounded-md bg-accent px-3.5 py-1.5 text-sm font-medium text-accent-fg hover:opacity-90 disabled:opacity-50 cursor-pointer"
            :disabled="replacing || (!replaceTarget?.version_target_id && !replaceVersionTargetId)"
            @click="confirmReplace"
          >
            <Loader2 v-if="replacing" class="h-4 w-4 animate-spin" />
            <RotateCcw v-else class="h-4 w-4" />
            <span>Start Replacement</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>

    <!-- Fix Subtitles Modal -->
    <ArchitecturalModal
      :open="fixSubtitleTarget !== null"
      title="Fix Subtitles"
      :subtitle="fixSubtitleTarget?.media_title ?? null"
      size="sm"
      :busy="fixingSubtitles"
      @close="fixSubtitleTarget = null"
    >
      <div class="space-y-3 text-xs text-fg/90">
        <div class="grid grid-cols-2 gap-2">
          <button
            type="button"
            data-fix-subtitles-mode-replace
            class="rounded-md border px-3 py-2 text-xs font-medium cursor-pointer transition-colors"
            :class="
              fixSubtitleAction === 'replace'
                ? 'border-accent bg-accent-soft text-accent'
                : 'border-border bg-obi text-muted hover:text-fg'
            "
            @click="fixSubtitleAction = 'replace'"
          >
            Replace Subtitles
          </button>
          <button
            type="button"
            data-fix-subtitles-mode-sync
            class="rounded-md border px-3 py-2 text-xs font-medium cursor-pointer transition-colors"
            :class="
              fixSubtitleAction === 'sync'
                ? 'border-accent bg-accent-soft text-accent'
                : 'border-border bg-obi text-muted hover:text-fg'
            "
            @click="fixSubtitleAction = 'sync'"
          >
            Re-Sync Timing
          </button>
        </div>

        <template v-if="fixSubtitleAction === 'replace'">
          <label class="flex items-start gap-2 rounded-md border border-border bg-obi/60 p-2.5 cursor-pointer">
            <input
              v-model="fixSubtitleBlocklist"
              type="checkbox"
              class="mt-0.5 rounded border-border"
            />
            <span class="space-y-0.5">
              <span class="block font-medium text-fg">
                Blocklist current subtitles before replacing
              </span>
              <span class="block text-[11px] text-muted">
                Prevents re-downloading the broken subtitle track when searching providers.
              </span>
            </span>
          </label>

          <div class="space-y-1">
            <label for="fix-subtitle-lang" class="block text-xs font-medium text-fg">
              Language <span class="font-normal text-muted">(optional)</span>
            </label>
            <select
              id="fix-subtitle-lang"
              v-model="fixSubtitleLanguage"
              class="w-full rounded-md border border-border bg-obi px-2.5 py-1.5 text-base sm:text-sm text-fg"
            >
              <option value="">All missing languages</option>
              <option v-for="lang in COMMON_SUBTITLE_LANGUAGES" :key="lang.code" :value="lang.code">
                {{ lang.label }}
              </option>
            </select>
          </div>
        </template>

        <p v-else class="text-[11px] text-muted">
          Aligns the current external subtitle track against embedded dialogue or audio timing.
        </p>
      </div>
      <template #footer>
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="rounded-md border border-border bg-card px-3 py-1.5 text-sm text-fg hover:bg-obi cursor-pointer"
            :disabled="fixingSubtitles"
            @click="fixSubtitleTarget = null"
          >
            Cancel
          </button>
          <button
            type="button"
            data-fix-subtitles-confirm
            class="inline-flex items-center gap-1.5 rounded-md bg-accent px-3.5 py-1.5 text-sm font-medium text-accent-fg hover:opacity-90 disabled:opacity-50 cursor-pointer"
            :disabled="fixingSubtitles"
            @click="confirmFixSubtitles"
          >
            <Loader2 v-if="fixingSubtitles" class="h-4 w-4 animate-spin" />
            <Captions v-else class="h-4 w-4" />
            <span>{{ fixSubtitleAction === 'sync' ? 'Queue Sync' : 'Queue Replacement' }}</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>

    <!-- Resolve / Dismiss Modal -->
    <ArchitecturalModal
      :open="resolveTarget !== null"
      :title="resolveTarget?.status === 'resolved' ? 'Resolve Issue' : 'Dismiss Issue'"
      :subtitle="resolveTarget?.issue.media_title ?? null"
      size="sm"
      :busy="resolving"
      @close="resolveTarget = null"
    >
      <div class="space-y-2">
        <label for="resolve-note-input" class="text-xs font-medium text-fg">
          Resolution note <span class="font-normal text-muted">(optional, shown to watchers)</span>
        </label>
        <textarea
          id="resolve-note-input"
          v-model="resolutionNote"
          rows="3"
          maxlength="1000"
          placeholder="e.g., Replaced with a synced 1080p WEB-DL release."
          class="w-full rounded-md border border-border bg-obi px-3 py-2 text-base sm:text-sm text-fg placeholder:text-muted focus:border-accent focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
        />
      </div>
      <template #footer>
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="rounded-md border border-border bg-card px-3 py-1.5 text-sm text-fg hover:bg-obi cursor-pointer"
            :disabled="resolving"
            @click="resolveTarget = null"
          >
            Cancel
          </button>
          <button
            type="button"
            class="inline-flex items-center gap-1.5 rounded-md px-3.5 py-1.5 text-sm font-medium disabled:opacity-50 cursor-pointer"
            :class="
              resolveTarget?.status === 'resolved'
                ? 'border border-ok/45 bg-ok-soft text-ok hover:bg-ok/20'
                : 'border border-border bg-obi text-fg hover:bg-card'
            "
            :disabled="resolving"
            @click="confirmResolve"
          >
            <Loader2 v-if="resolving" class="h-4 w-4 animate-spin" />
            <span>{{ resolveTarget?.status === 'resolved' ? 'Resolve' : 'Dismiss' }}</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>
  </div>
</template>

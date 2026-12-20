<script setup lang="ts">
import { computed, ref, toRef, watch } from 'vue';
import { useRouter } from 'vue-router';
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  Loader2,
  Sparkles,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import EditMediaDrawer from '@/components/media/EditMediaDrawer.vue';
import InteractiveReleasePickerModal from '@/components/media/InteractiveReleasePickerModal.vue';
import MediaCreditsStrip from '@/components/media/MediaCreditsStrip.vue';
import MediaHero from '@/components/media/MediaHero.vue';
import MediaMetadataRail from '@/components/media/MediaMetadataRail.vue';
import MoveTargetModal from '@/components/media/MoveTargetModal.vue';
import OrganizeRenameDrawer from '@/components/media/OrganizeRenameDrawer.vue';
import OwnedFilesLedger from '@/components/media/OwnedFilesLedger.vue';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import SeasonEpisodeAccordion from '@/components/media/SeasonEpisodeAccordion.vue';
import VersionTargetStrip from '@/components/media/VersionTargetStrip.vue';
import DeleteMediaModal from '@/components/media/detail/DeleteMediaModal.vue';
import FixMatchModal from '@/components/media/detail/FixMatchModal.vue';
import MediaActivityHistory from '@/components/media/detail/MediaActivityHistory.vue';
import MediaManualImportModal from '@/components/media/detail/MediaManualImportModal.vue';
import type { MediaItemDetailResponse } from '@/api/media';
import type { RoutingSuggestionResponse } from '@/api/routing';
import type { VersionTargetDetailResponse } from '@/api/targets';
import { addWatchlistItem, listWatchlist, removeWatchlistItem } from '@/api/watchlist';
import { useMediaActions } from '@/composables/useMediaActions';
import { useMediaDetail } from '@/composables/useMediaDetail';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useToastStore } from '@/stores/toasts';

const props = defineProps<{
  id: string;
}>();

const router = useRouter();
const auth = useAuthStore();
const toasts = useToastStore();
const idRef = toRef(props, 'id');

const requestModalOpen = ref(false);
const requestPreselectedSeason = ref<number | null>(null);
const inWatchlist = ref(false);
const watchlistBusy = ref(false);

// Drawers & Modals
const releasePickerOpen = ref(false);
const releasePickerScope = ref<{
  targetId: string | null;
  season: number | null;
  episode: number | null;
  label: string | null;
}>({ targetId: null, season: null, episode: null, label: null });

const organizeOpen = ref(false);
const organizeTargetIds = ref<string[]>([]);
const editDrawerOpen = ref(false);
const fixMatchOpen = ref(false);
const manualImportOpen = ref(false);
const manualImportTargetId = ref<string | null>(null);
const moveModalOpen = ref(false);
const moveTargetId = ref<string | null>(null);
const moveInitialSuggestion = ref<RoutingSuggestionResponse | null>(null);
const deleteMediaOpen = ref(false);
const deletingMedia = ref(false);
const removeTargetId = ref<string | null>(null);
const seasonAccordionRef = ref<InstanceType<typeof SeasonEpisodeAccordion> | null>(null);

let resetActionsFn: (() => void) | null = null;

const {
  shell,
  loading,
  error,
  media,
  targets,
  activeTargetId,
  activeTarget,
  profiles,
  tags,
  itemHistory,
  itemHistoryTotal,
  itemHistoryHasMore,
  itemHistoryPage,
  loadingMoreHistory,
  itemQueueEntries,
  itemDelayedGrabs,
  activeItemJobs,
  canManage,
  canDelete,
  canGrab,
  canViewQueue,
  effectiveReadOnly,
  effectiveRecycleBinPath,
  allItemEpisodes,
  sourceLibrary,
  lifecycleSummary,
  libraryNameForId,
  selectActiveTarget,
  clearTargetQueryParam,
  trackItemJob,
  dismissTrackedJob,
  loadAll,
  loadItemHistory,
  loadItemQueue,
  loadAuxiliary,
} = useMediaDetail(idRef, {
  isDeletingMedia: deletingMedia,
  onRouteReset: () => {
    releasePickerOpen.value = false;
    organizeOpen.value = false;
    editDrawerOpen.value = false;
    fixMatchOpen.value = false;
    moveModalOpen.value = false;
    deleteMediaOpen.value = false;
    removeTargetId.value = null;
    manualImportOpen.value = false;
    resetActionsFn?.();
  },
});

const {
  busyAction,
  banner,
  pendingSuggestion,
  pinningSuggestion,
  pendingQueueRemoval,
  removingQueueEntry,
  removeQueueError,
  resetActionState,
  handleRoutingSuggestion,
  dismissSuggestion,
  dismissAndPinSuggestion,
  handleMoveQueued,
  handleAutoSearch,
  handleRescan,
  handleRefreshMetadata,
  handleGrabDelayedNow,
  handleCancelDelayedGrab,
  handleRemoveQueueEntry,
  confirmRemoveQueueEntry,
} = useMediaActions({
  id: idRef,
  media,
  targets,
  activeTargetId,
  canManage,
  canGrab,
  trackItemJob,
  loadAll,
  loadAuxiliary,
  loadItemQueue,
  loadItemHistory,
});
resetActionsFn = resetActionState;

const moveTargetObj = computed(
  () => targets.value.find((t) => String(t.summary.id) === moveTargetId.value) ?? null,
);

const releasePickerScopeEpisodeIds = computed<string[]>(() => {
  if (!media.value || media.value.media_type === 'movie') return [];
  const { season, episode } = releasePickerScope.value;
  if (season === null) return [];
  const matchingSeason = media.value.seasons.find((s) => s.season_number === season);
  if (!matchingSeason) return [];
  if (episode !== null) {
    const ep = matchingSeason.episodes.find((e) => e.episode_number === episode);
    return ep ? [String(ep.id)] : [];
  }
  return matchingSeason.episodes.map((e) => String(e.id));
});

const organizeTargets = computed(() =>
  organizeTargetIds.value
    .map((id) => targets.value.find((item) => String(item.summary.id) === id))
    .filter((t): t is VersionTargetDetailResponse => Boolean(t))
    .map((t) => ({ id: String(t.summary.id), label: t.summary.label })),
);

const organizeSubtitle = computed(() => {
  const title = media.value?.title ?? '';
  if (organizeTargets.value.length > 1) {
    return title
      ? `${title} · All ${organizeTargets.value.length} versions`
      : `All ${organizeTargets.value.length} versions`;
  }
  const single = organizeTargets.value[0];
  if (!single) return title || null;
  return title ? `${title} · ${single.label}` : single.label;
});

function openMoveModal(targetId: string, suggestion: RoutingSuggestionResponse | null = null): void {
  moveTargetId.value = targetId;
  moveInitialSuggestion.value = suggestion;
  moveModalOpen.value = true;
}

function openInteractiveSearch(scope?: {
  targetId: string;
  season?: number;
  episode?: number;
  label?: string;
}): void {
  const targetId = scope?.targetId ?? activeTargetId.value;
  if (!targetId) return;
  const targetObj = targets.value.find((t) => String(t.summary.id) === targetId);
  releasePickerScope.value = {
    targetId,
    season: scope?.season ?? null,
    episode: scope?.episode ?? null,
    label: scope?.label ?? targetObj?.summary.label ?? null,
  };
  releasePickerOpen.value = true;
}

function openOrganize(targetId?: string): void {
  const ids = targetId ? [targetId] : targets.value.map((t) => String(t.summary.id));
  if (ids.length === 0) return;
  organizeTargetIds.value = ids;
  organizeOpen.value = true;
}

function openManualImport(targetId: string): void {
  if (effectiveReadOnly.value || !canManage.value) return;
  manualImportTargetId.value = targetId;
  manualImportOpen.value = true;
}

function requestDeleteMedia(): void {
  if (!media.value || !canDelete.value) return;
  deleteMediaOpen.value = true;
}

function requestRemoveTarget(targetId?: string): void {
  if (!canDelete.value) return;
  const id = targetId ?? activeTargetId.value;
  if (!id || targets.value.length <= 1) return;
  removeTargetId.value = id;
}

function handleMatched(updated: MediaItemDetailResponse, tmdbId: number): void {
  if (String(updated.id) !== String(props.id)) {
    banner.value = {
      tone: 'ok',
      text: `Merged into "${updated.title}" (TMDB #${tmdbId}) as a new version.`,
    };
    void router.replace(`/media/${updated.id}`);
    return;
  }
  media.value = updated;
  banner.value = { tone: 'ok', text: `Re-matched to "${updated.title}" (TMDB #${tmdbId}).` };
  void loadAll();
}

function handleManualImported(payload: { targetId: string; destinationPath: string }): void {
  banner.value = { tone: 'ok', text: `Imported file to ${payload.destinationPath}.` };
  void Promise.all([loadAll(payload.targetId), loadItemHistory(1, false)]);
}

function handleTargetRemoved(deletedTargetId: string): void {
  if (activeTargetId.value === deletedTargetId) {
    activeTargetId.value = null;
    clearTargetQueryParam();
  }
  void loadAll();
}

function handleMediaDeleted(): void {
  const libId = sourceLibrary.value ? String(sourceLibrary.value.id) : null;
  void router.push(libId ? `/library/${libId}` : '/');
}

function handleOrganizeApplied(jobIds?: string[]): void {
  if (jobIds) {
    for (const id of jobIds) trackItemJob(id, 'organize');
  }
  void loadAll();
}

function handleReleaseGrabbed(): void {
  void loadAll();
  void loadItemHistory(1, false);
  void loadItemQueue();
}

const mediaTmdbId = computed<number | null>(() => {
  if (!media.value) return null;
  const provider = media.value.media_type === 'movie' ? 'tmdb_movie' : 'tmdb_tv';
  const raw = media.value.external_ids.find((e) => e.provider === provider)?.external_id;
  const parsed = raw ? Number(raw) : NaN;
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
});

const canRequestHere = computed(
  () => auth.canCreateRequests && mediaTmdbId.value !== null,
);

const availableVersionLabels = computed(() => {
  const labels: string[] = [];
  for (const t of targets.value) {
    if (t.summary.file_count > 0 || t.summary.available_episode_count > 0) {
      labels.push(t.summary.best_resolution || t.summary.label);
    }
  }
  return [...new Set(labels)];
});

let watchlistSeq = 0;
const matchedWatchlistMediaType = ref<'movie' | 'series' | 'anime' | null>(null);

function normalizeWatchlistMediaType(mediaType: 'movie' | 'series' | 'anime'): 'movie' | 'series' {
  return mediaType === 'movie' ? 'movie' : 'series';
}

watch(
  () => [media.value?.id, mediaTmdbId.value] as const,
  async ([, tmdbId]) => {
    const seq = ++watchlistSeq;
    inWatchlist.value = false;
    matchedWatchlistMediaType.value = null;
    const currentMedia = media.value;
    if (!currentMedia || !tmdbId) return;
    const targetType = normalizeWatchlistMediaType(currentMedia.media_type);
    try {
      const wl = await listWatchlist({ page: 1, page_size: 200 });
      if (seq !== watchlistSeq) return;
      const matched = wl.items.find(
        (item) => normalizeWatchlistMediaType(item.media_type) === targetType && item.tmdb_id === tmdbId,
      );
      inWatchlist.value = Boolean(matched);
      matchedWatchlistMediaType.value = matched?.media_type ?? null;
    } catch {
      if (seq !== watchlistSeq) return;
      inWatchlist.value = false;
      matchedWatchlistMediaType.value = null;
    }
  },
  { immediate: true },
);

async function handleToggleWatchlist(): Promise<void> {
  if (!media.value || !mediaTmdbId.value || watchlistBusy.value) return;
  const prevVal = inWatchlist.value;
  const prevMatchedType = matchedWatchlistMediaType.value;
  const nextVal = !prevVal;
  const title = media.value.title;
  const canonicalType = normalizeWatchlistMediaType(media.value.media_type);
  inWatchlist.value = nextVal;
  watchlistBusy.value = true;
  try {
    if (nextVal) {
      await addWatchlistItem({
        media_type: canonicalType,
        tmdb_id: mediaTmdbId.value,
        title,
        year: media.value.year ?? null,
        poster_url: media.value.poster_url ?? null,
      });
      matchedWatchlistMediaType.value = canonicalType;
      toasts.success('Added to Watchlist', title);
    } else {
      await removeWatchlistItem(prevMatchedType ?? canonicalType, mediaTmdbId.value);
      matchedWatchlistMediaType.value = null;
      toasts.info('Removed from Watchlist', title);
    }
  } catch (err) {
    inWatchlist.value = prevVal;
    matchedWatchlistMediaType.value = prevMatchedType;
    toasts.error('Watchlist update failed', errorMessage(err, 'Could not update watchlist.'));
  } finally {
    watchlistBusy.value = false;
  }
}

function openRequestModal(seasonNumber: number | null = null): void {
  if (!canRequestHere.value) return;
  requestPreselectedSeason.value = seasonNumber;
  requestModalOpen.value = true;
}
</script>

<template>
  <div class="space-y-5 min-w-0">
    <!-- Loading -->
    <div
      v-if="loading"
      data-media-skeleton
      role="status"
      aria-label="Loading media details"
      class="space-y-4"
    >
      <span class="sr-only">Loading media details…</span>
      <section class="rounded-xl border border-border bg-card p-4 sm:p-6 space-y-4">
        <div class="flex items-center justify-between gap-2">
          <div class="skeleton h-8 w-24 rounded-md" />
          <div class="flex items-center gap-2">
            <div class="skeleton h-8 w-20 rounded-md" />
            <div class="skeleton h-8 w-8 rounded-md" />
          </div>
        </div>
        <div class="flex flex-col sm:flex-row gap-4 sm:gap-6 items-start">
          <div class="skeleton w-[112px] sm:w-[140px] aspect-[2/3] rounded-lg shrink-0" />
          <div class="flex-1 min-w-0 w-full space-y-3 pt-1">
            <div class="skeleton h-4 w-28 rounded" />
            <div class="skeleton h-7 w-2/3 max-w-md rounded" />
            <div class="skeleton h-3.5 w-1/2 max-w-sm rounded" />
            <div class="space-y-2 pt-2">
              <div class="skeleton h-3 w-full max-w-2xl rounded" />
              <div class="skeleton h-3 w-5/6 max-w-xl rounded" />
              <div class="skeleton h-3 w-2/3 max-w-lg rounded" />
            </div>
          </div>
        </div>
      </section>
      <div class="rounded-ui border border-border bg-card p-4 space-y-3">
        <div class="flex gap-2">
          <div class="skeleton h-8 w-24 rounded-ui" />
          <div class="skeleton h-8 w-24 rounded-ui" />
          <div class="skeleton h-8 w-24 rounded-ui" />
        </div>
        <div class="skeleton h-16 w-full rounded-ui" />
      </div>
    </div>

    <!-- Error -->
    <div
      v-else-if="error"
      class="border border-err/40 bg-err-soft text-err rounded-ui p-4 flex items-center justify-between gap-3"
      role="alert"
    >
      <div class="flex items-center gap-2 text-sm">
        <AlertCircle class="h-4 w-4 shrink-0" />
        <span>{{ error }}</span>
      </div>
      <button type="button" class="btn btn-sm" @click="loadAll()">Retry</button>
    </div>

    <!-- Loaded Content -->
    <template v-else-if="media">
      <!-- Feedback Banner -->
      <div
        v-if="banner"
        class="flex items-center justify-between gap-2 px-3.5 py-2.5 border rounded-ui text-xs font-mono"
        :class="
          banner.tone === 'ok'
            ? 'border-ok/40 bg-ok-soft text-ok'
            : banner.tone === 'warn'
              ? 'border-warn/40 bg-warn-soft text-warn'
              : 'border-err/40 bg-err-soft text-err'
        "
        role="status"
      >
        <div class="flex items-center gap-2 min-w-0">
          <CheckCircle2 v-if="banner.tone === 'ok'" class="h-4 w-4 shrink-0" />
          <AlertTriangle v-else-if="banner.tone === 'warn'" class="h-4 w-4 shrink-0" />
          <AlertCircle v-else class="h-4 w-4 shrink-0" />
          <span class="break-words">{{ banner.text }}</span>
        </div>
        <button
          type="button"
          class="text-xs underline shrink-0 cursor-pointer"
          @click="banner = null"
        >
          Dismiss
        </button>
      </div>

      <!-- Inline Background Job Progress Strip -->
      <div v-if="activeItemJobs.length > 0" class="space-y-1.5" role="status">
        <div
          v-for="job in activeItemJobs"
          :key="job.jobId"
          class="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2 border rounded-ui text-xs font-mono"
          :class="
            job.state === 'failed'
              ? 'border-err/40 bg-err-soft text-err'
              : 'border-accent/40 bg-accent-soft text-accent'
          "
        >
          <div class="flex items-center gap-2 min-w-0">
            <Loader2 v-if="job.state === 'running'" class="h-3.5 w-3.5 animate-spin shrink-0" />
            <AlertCircle v-else class="h-3.5 w-3.5 shrink-0" />
            <span class="truncate">
              {{ job.kind }} #{{ job.jobId }}
              <template v-if="job.message"> · {{ job.message }}</template>
              <template v-else-if="job.state === 'failed' && job.error"> · {{ job.error }}</template>
            </span>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <span v-if="job.total > 0" class="tabular-nums">
              {{ job.current }} / {{ job.total }}
            </span>
            <button
              v-if="job.state === 'failed'"
              type="button"
              class="underline cursor-pointer"
              @click="dismissTrackedJob(job.jobId)"
            >
              Dismiss
            </button>
          </div>
        </div>
      </div>

      <!-- Non-blocking Routing Suggestion Banner -->
      <div
        v-if="pendingSuggestion"
        class="flex flex-wrap items-center justify-between gap-2.5 px-3.5 py-2.5 border border-accent/40 bg-accent-soft text-fg rounded-ui text-xs"
        role="status"
      >
        <div class="flex items-center gap-2 min-w-0">
          <Sparkles class="h-4 w-4 text-accent shrink-0" />
          <span class="break-words">
            Matches routing rule <strong>"{{ pendingSuggestion.suggestion.matched_rule_name }}"</strong>
            → <strong>{{ pendingSuggestion.suggestion.dest_library_name }}</strong>.
          </span>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            v-if="canManage"
            type="button"
            class="btn btn-sm btn-primary"
            :title="effectiveReadOnly ? 'DB-only move in Read-Only Safe Mode' : undefined"
            @click="openMoveModal(pendingSuggestion.targetId, pendingSuggestion.suggestion)"
          >
            Move now
          </button>
          <button
            v-if="canManage"
            type="button"
            class="btn btn-sm"
            :disabled="pinningSuggestion"
            @click="dismissAndPinSuggestion"
          >
            Dismiss &amp; Pin
          </button>
          <button
            type="button"
            class="btn btn-sm"
            @click="dismissSuggestion"
          >
            Dismiss
          </button>
        </div>
      </div>

      <MediaHero
        :media="media"
        :library-id="sourceLibrary ? String(sourceLibrary.id) : null"
        :library-name="sourceLibrary?.name ?? null"
        :lifecycle-tone="lifecycleSummary.tone"
        :lifecycle-label="lifecycleSummary.label"
        :can-manage="canManage"
        :can-delete="canDelete"
        :read-only-mode="effectiveReadOnly"
        :busy-action="busyAction"
        :target-count="targets.length"
        :show-watchlist="mediaTmdbId !== null"
        :in-watchlist="inWatchlist"
        :watchlist-busy="watchlistBusy"
        :can-request="canRequestHere && !canManage"
        @rescan="handleRescan()"
        @refresh-metadata="handleRefreshMetadata()"
        @fix-match="canManage && (fixMatchOpen = true)"
        @organize="openOrganize()"
        @edit="editDrawerOpen = true"
        @delete="requestDeleteMedia()"
        @request="openRequestModal(null)"
        @toggle-watchlist="handleToggleWatchlist()"
      />

      <div class="grid grid-cols-1 xl:grid-cols-12 gap-5 items-start">
        <div class="xl:col-span-8 space-y-5 min-w-0">
          <!-- Operator Version Management & Owned Files Ledger (hidden for Requesters/Viewers) -->
          <VersionTargetStrip
            v-if="canManage"
            :media-item-id="String(media.id)"
            :media-type="media.media_type"
            :media-title="media.title"
            :targets="targets"
            :active-target-id="activeTargetId"
            :libraries="shell.libraries"
            :profiles="profiles"
            :tags="tags"
            :can-manage="canManage"
            :can-delete="canDelete"
            :can-grab="canGrab"
            :read-only-mode="effectiveReadOnly"
            :busy-action="busyAction"
            :queue-entries="itemQueueEntries"
            :delayed-grabs="itemDelayedGrabs"
            @update:active-target-id="selectActiveTarget"
            @changed="(id) => loadAll(id)"
            @auto-search-target="(tid) => handleAutoSearch({ targetId: tid })"
            @interactive-search-target="(tid) => openInteractiveSearch({ targetId: tid })"
            @organize-target="(tid) => openOrganize(tid)"
            @manual-import-target="(tid) => openManualImport(tid)"
            @move-target="(tid) => openMoveModal(tid)"
            @remove-target="(tid) => requestRemoveTarget(tid)"
            @grab-delayed-now="handleGrabDelayedNow"
            @cancel-delayed-grab="handleCancelDelayedGrab"
            @remove-queue-entry="handleRemoveQueueEntry"
            @routing-suggestion="handleRoutingSuggestion"
          >
            <template #files="{ target, cfCutoff }">
              <OwnedFilesLedger
                v-if="media.media_type === 'movie'"
                :files="target.files"
                :cf-cutoff="cfCutoff"
                :can-manage="canManage"
                :can-delete="canDelete"
                :read-only-mode="effectiveReadOnly"
                :recycle-bin-path="effectiveRecycleBinPath"
                @deleted="loadAll(String(target.summary.id))"
              />
              <OwnedFilesLedger
                v-else-if="target.files.some((f) => f.episode_ids.length === 0)"
                :files="target.files.filter((f) => f.episode_ids.length === 0)"
                heading="UNMATCHED FILES"
                :can-manage="canManage"
                :can-delete="canDelete"
                :can-assign="canManage && media.seasons.some((s) => s.episodes.length > 0)"
                :read-only-mode="effectiveReadOnly"
                :recycle-bin-path="effectiveRecycleBinPath"
                @deleted="loadAll(String(target.summary.id))"
                @assign="(file) => seasonAccordionRef?.openMatchFile(file)"
              />
            </template>
          </VersionTargetStrip>

          <!-- Clean Requester / Viewer Availability Summary Card (no disk paths or file ledgers) -->
          <section
            v-else
            data-requester-availability
            class="rounded-ui border border-border bg-card p-4 flex flex-wrap items-center justify-between gap-3"
          >
            <div class="space-y-1">
              <div class="micro-label">SERVER AVAILABILITY</div>
              <div v-if="availableVersionLabels.length > 0" class="flex flex-wrap items-center gap-1.5">
                <span
                  v-for="ver in availableVersionLabels"
                  :key="ver"
                  class="inline-flex items-center gap-1 rounded-full bg-ok-soft px-2.5 py-0.5 font-mono text-xs font-medium text-ok"
                >
                  <CheckCircle2 class="h-3.5 w-3.5" />
                  Available · {{ ver }}
                </span>
              </div>
              <p v-else class="text-xs text-muted">
                Tracked in library — not yet downloaded.
              </p>
            </div>
            <button
              v-if="canRequestHere"
              type="button"
              class="btn btn-primary btn-sm"
              @click="openRequestModal(null)"
            >
              {{ media.media_type === 'movie' ? 'Request Another Version' : 'Request Seasons' }}
            </button>
          </section>

          <SeasonEpisodeAccordion
            v-if="media.media_type !== 'movie'"
            ref="seasonAccordionRef"
            :media-type="media.media_type"
            :seasons="media.seasons"
            :targets="targets"
            :active-target="activeTarget"
            :can-manage="canManage"
            :can-delete="canDelete"
            :can-grab="canGrab"
            :can-request="canRequestHere"
            :read-only-mode="effectiveReadOnly"
            :recycle-bin-path="effectiveRecycleBinPath"
            :busy-action="busyAction"
            :queue-entries="itemQueueEntries"
            :delayed-grabs="itemDelayedGrabs"
            @changed="loadAll()"
            @auto-search-scope="(scope) => handleAutoSearch(scope)"
            @interactive-search-scope="(scope) => openInteractiveSearch(scope)"
            @request-season="(sn) => openRequestModal(sn)"
          />

          <MediaCreditsStrip
            v-if="media.credits && media.credits.length > 0"
            :credits="media.credits"
          />

          <MediaActivityHistory
            v-if="canViewQueue"
            :key="`history-${media.id}`"
            :items="itemHistory"
            :total="itemHistoryTotal"
            :page="itemHistoryPage"
            :page-size="10"
            :has-more="itemHistoryHasMore"
            :loading-more="loadingMoreHistory"
            @change-page="(p) => loadItemHistory(p, false)"
          />
        </div>

        <div class="xl:col-span-4 min-w-0">
          <MediaMetadataRail
            :media="media"
            :targets="targets"
            :active-target="activeTarget"
            :recycle-bin-path="canManage ? effectiveRecycleBinPath : null"
            :read-only-mode="effectiveReadOnly"
            :show-storage="canManage"
          />
        </div>
      </div>

      <InteractiveReleasePickerModal
        v-if="canManage || canGrab"
        :open="releasePickerOpen"
        :target-id="releasePickerScope.targetId"
        :title="media.title"
        :media-type="media.media_type"
        :scope-label="releasePickerScope.label"
        :season="releasePickerScope.season"
        :episode="releasePickerScope.episode"
        :scope-episode-ids="releasePickerScopeEpisodeIds"
        :available-episodes="allItemEpisodes"
        :can-grab="canGrab"
        @close="releasePickerOpen = false"
        @grabbed="handleReleaseGrabbed"
      />

      <OrganizeRenameDrawer
        v-if="canManage"
        :open="organizeOpen"
        :targets="organizeTargets"
        :media-item-id="String(media.id)"
        :subtitle="organizeSubtitle"
        :read-only-mode="effectiveReadOnly"
        @close="organizeOpen = false"
        @applied="handleOrganizeApplied"
      />

      <MoveTargetModal
        v-if="canManage"
        :open="moveModalOpen"
        :media-title="media.title"
        :media-type="media.media_type"
        :target="moveTargetObj"
        :all-targets="targets"
        :libraries="shell.libraries"
        :can-delete="canDelete"
        :read-only-mode="effectiveReadOnly"
        :initial-suggestion="moveInitialSuggestion"
        @close="moveModalOpen = false"
        @queued="handleMoveQueued"
      />

      <EditMediaDrawer
        v-if="canManage"
        :open="editDrawerOpen"
        :media="media"
        @close="editDrawerOpen = false"
        @saved="loadAll()"
      />

      <FixMatchModal
        v-if="canManage"
        :open="fixMatchOpen"
        :media="media"
        :can-manage="canManage"
        @close="fixMatchOpen = false"
        @matched="handleMatched"
      />

      <DeleteMediaModal
        v-if="canDelete"
        v-model:delete-media-open="deleteMediaOpen"
        v-model:remove-target-id="removeTargetId"
        :media="media"
        :targets="targets"
        :active-target="activeTarget"
        :can-delete="canDelete"
        :read-only-mode="effectiveReadOnly"
        :recycle-bin-path="effectiveRecycleBinPath"
        :library-name-for-id="libraryNameForId"
        @update:deleting-media="deletingMedia = $event"
        @target-removed="handleTargetRemoved"
        @media-deleted="handleMediaDeleted"
      />

      <MediaManualImportModal
        v-if="canManage"
        :open="manualImportOpen"
        :target-id="manualImportTargetId"
        :media-title="media.title"
        :media-type="media.media_type"
        :episodes="allItemEpisodes"
        :can-manage="canManage"
        :read-only-mode="effectiveReadOnly"
        @close="manualImportOpen = false"
        @imported="handleManualImported"
      />

      <RequestMediaModal
        v-if="canRequestHere && mediaTmdbId !== null"
        :open="requestModalOpen"
        :media-type="media.media_type"
        :tmdb-id="mediaTmdbId"
        :title="media.title"
        :year="media.year ?? null"
        :poster-url="media.poster_url ?? null"
        :initial-in-watchlist="inWatchlist"
        :preselected-season="requestPreselectedSeason"
        @close="requestModalOpen = false"
        @requested="() => { banner = { tone: 'ok', text: `Request submitted for '${media?.title}'.` }; }"
        @watchlist-changed="(v) => { inWatchlist = v; }"
      />

      <ConfirmModal
        :open="Boolean(pendingQueueRemoval)"
        :title="pendingQueueRemoval?.blocklist ? 'Remove & Blocklist Download' : 'Remove Download from Queue'"
        :message="
          pendingQueueRemoval?.blocklist
            ? 'Remove this active download from the client and add the release to the blocklist so it is not grabbed again?'
            : 'Remove this active download from the download client queue?'
        "
        :confirm-label="pendingQueueRemoval?.blocklist ? 'Remove & Blocklist' : 'Remove'"
        danger
        :busy="removingQueueEntry"
        :error="removeQueueError"
        @close="pendingQueueRemoval = null"
        @confirm="confirmRemoveQueueEntry"
      />
    </template>
  </div>
</template>

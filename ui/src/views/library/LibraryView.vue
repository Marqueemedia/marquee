<script setup lang="ts">
import { computed, onMounted, ref, toRef, watch } from 'vue';
import { useRouter } from 'vue-router';
import { onKeyStroke, useMediaQuery } from '@vueuse/core';
import { Loader2, Plus, RefreshCw, RotateCcw } from 'lucide-vue-next';
import LibraryQuickInspector from '@/components/library/LibraryQuickInspector.vue';
import LibraryScrubber from '@/components/library/LibraryScrubber.vue';
import MassEditModal from '@/components/library/MassEditModal.vue';
import LibraryCompactList from '@/components/library/views/LibraryCompactList.vue';
import LibraryFilterBar from '@/components/library/views/LibraryFilterBar.vue';
import LibraryLedgerTable from '@/components/library/views/LibraryLedgerTable.vue';
import LibraryOverviewGrid from '@/components/library/views/LibraryOverviewGrid.vue';
import LibraryShelfGrid from '@/components/library/views/LibraryShelfGrid.vue';
import LibrarySplitStudio from '@/components/library/views/LibrarySplitStudio.vue';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import type { CommandMetric } from '@/components/primitives/types';
import { scanLibrary, type BrowseTargetCardResponse } from '@/api/libraries';
import { listGenres, type GenreResponse } from '@/api/media';
import { listLibraryPeople, type LocalPersonSummaryResponse } from '@/api/people';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { listTags, type TagResponse } from '@/api/tags';
import { useLibraryBrowse } from '@/composables/useLibraryBrowse';
import { useLibraryFilters } from '@/composables/useLibraryFilters';
import { useLibrarySelection } from '@/composables/useLibrarySelection';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatNumber } from '@/lib/format';
import {
  isCardMissing,
  shelfGridClassForDensity,
  type LibraryViewMode,
} from '@/lib/libraryCard';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';

const props = withDefaults(
  defineProps<{
    libraryId?: string | null;
    virtualLibraryId?: string | null;
  }>(),
  { libraryId: null, virtualLibraryId: null },
);

const router = useRouter();
const auth = useAuthStore();
const jobs = useJobsStore();
const shell = useShellStore();
const isDesktopViewport = useMediaQuery('(min-width: 768px)');
const isLgViewport = useMediaQuery('(min-width: 1024px)');

const libraryIdRef = toRef(props, 'libraryId');
const virtualLibraryIdRef = toRef(props, 'virtualLibraryId');

const profiles = ref<QualityProfileResponse[]>([]);
const genres = ref<GenreResponse[]>([]);
const people = ref<LocalPersonSummaryResponse[]>([]);
const tags = ref<TagResponse[]>([]);

const inspectedCard = ref<BrowseTargetCardResponse | null>(null);
const addModalOpen = ref(false);
const massEditOpen = ref(false);
const scanning = ref(false);
const scanNotice = ref('');
const activeScanJobId = ref<string | null>(null);
const activeBulkSearchJobId = ref<string | null>(null);
const bulkSearchNotice = ref('');

const canManage = computed(() => auth.hasPermission('library.manage'));
const canDelete = computed(() => auth.hasPermission('library.delete'));
const canGrab = computed(() => auth.hasPermission('queue.manage'));
const readOnlyMode = computed(() => auth.readOnlyMode);
const recycleBinPath = computed(() => auth.recycleBinPath);

const currentLibrary = computed(() =>
  props.libraryId
    ? shell.libraries.find((l) => String(l.id) === props.libraryId) ?? null
    : null,
);

const currentVirtualLibrary = computed(() =>
  props.virtualLibraryId
    ? shell.virtualLibraries.find((v) => String(v.id) === props.virtualLibraryId) ?? null
    : null,
);

const isDisabledVirtualLibrary = computed(
  () => currentVirtualLibrary.value !== null && !currentVirtualLibrary.value.enabled,
);

const activeLibraryScan = computed(() => {
  if (activeScanJobId.value) {
    const tracked = jobs.get(activeScanJobId.value);
    if (tracked && tracked.state === 'running') return tracked;
  }
  return props.libraryId ? jobs.activeScanForLibrary(props.libraryId) : null;
});

const activeBulkSearch = computed(() => {
  if (!activeBulkSearchJobId.value) return null;
  const tracked = jobs.get(activeBulkSearchJobId.value);
  return tracked && tracked.state === 'running' ? tracked : null;
});

watch(
  () => (activeBulkSearchJobId.value ? jobs.get(activeBulkSearchJobId.value)?.state : null),
  (nextState) => {
    if (!activeBulkSearchJobId.value) return;
    if (nextState === 'completed') {
      const done = jobs.get(activeBulkSearchJobId.value);
      bulkSearchNotice.value = done?.message || 'Background search finished.';
      errorMsg.value = '';
      void fetchBrowse(false);
    } else if (nextState === 'failed') {
      const failed = jobs.get(activeBulkSearchJobId.value);
      errorMsg.value = failed?.error || 'Background search failed.';
      bulkSearchNotice.value = '';
    }
  },
);

function handleBulkSearchQueued(payload: { jobId: string; count: number }): void {
  activeBulkSearchJobId.value = payload.jobId;
  const tracked = jobs.get(payload.jobId);
  if (tracked?.state === 'failed') {
    errorMsg.value = tracked.error || 'Background search failed.';
    bulkSearchNotice.value = '';
  } else if (tracked?.state === 'completed') {
    bulkSearchNotice.value = tracked.message || 'Background search finished.';
    errorMsg.value = '';
  } else {
    errorMsg.value = '';
    bulkSearchNotice.value = `Background search queued for ${payload.count} title(s).`;
  }
  clearSelection();
}

const profileNames = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const p of profiles.value) map[String(p.id)] = p.name;
  return map;
});

const libraryNames = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const l of shell.libraries) map[String(l.id)] = l.name;
  return map;
});

const {
  viewMode,
  density,
  showScrubber,
  searchText,
  debouncedSearch,
  quickStatus,
  filterVersions,
  filterLabel,
  filterProfileId,
  filterResolution,
  filterHdr,
  filterGenreId,
  filterPersonId,
  filterTagId,
  filterStatus,
  filterMediaType,
  filterYearMin,
  filterYearMax,
  debouncedYearMin,
  debouncedYearMax,
  startsWith,
  sortBy,
  sortDir,
  yearRangeInvalid,
  secondaryFilterCount,
  hasAnyFilter,
  isHydratingFromRoute,
  buildBrowseQuery,
  syncQueryParams,
  hydrateFiltersFromRoute,
  resetFilters,
} = useLibraryFilters({
  libraryId: libraryIdRef,
  virtualLibraryId: virtualLibraryIdRef,
});

let pruneSelectionFn: ((items: BrowseTargetCardResponse[], hasMore: boolean) => void) | null = null;

const {
  items,
  total,
  totalSizeBytes,
  totalMissingCount,
  hasMore,
  facets,
  scrubber,
  loading,
  loadingMore,
  errorMsg,
  loadMoreError,
  loadMoreSentinelRef,
  canAutoLoadMore,
  fetchBrowse,
} = useLibraryBrowse({
  buildBrowseQuery,
  yearRangeInvalid,
  activeScanJobId,
  activeLibraryScan,
  scanNotice,
  onFirstPageLoaded: (res) => {
    if (inspectedCard.value) {
      const refreshed = res.items.find(
        (c) => String(c.version_target_id) === String(inspectedCard.value?.version_target_id),
      );
      if (refreshed) {
        inspectedCard.value = refreshed;
      } else if (viewMode.value === 'split' && isLgViewport.value) {
        inspectedCard.value = res.items[0] ?? null;
      } else {
        inspectedCard.value = null;
      }
    } else if (viewMode.value === 'split' && isLgViewport.value && res.items.length > 0) {
      inspectedCard.value = res.items[0] ?? null;
    }
    if (!massEditOpen.value) {
      pruneSelectionFn?.(res.items, res.has_more);
    }
  },
});

const {
  selectMode,
  selectedIds,
  allLoadedSelected,
  selectedLibraryForMassEdit,
  selectAllLoaded,
  toggleSelectAllLoaded,
  toggleSelectCard,
  clearSelection,
  pruneSelection,
  handleMassRemoved,
} = useLibrarySelection({
  items,
  libraryId: libraryIdRef,
  currentLibrary,
  libraries: computed(() => shell.libraries),
  onRefresh: () => void fetchBrowse(false),
});
pruneSelectionFn = pruneSelection;

const showOverlayInspector = computed(() => {
  if (!inspectedCard.value) return false;
  if (viewMode.value === 'split') return !isLgViewport.value;
  return !isDesktopViewport.value;
});

const showStatusFilter = computed(
  () => (facets.value?.statuses?.length ?? 0) > 1 || Boolean(filterStatus.value),
);

const showMediaTypeFilter = computed(
  () => !props.libraryId && ((facets.value?.media_types?.length ?? 0) > 1 || Boolean(filterMediaType.value)),
);

const effectiveSizeBytes = computed(() =>
  totalSizeBytes.value !== null
    ? totalSizeBytes.value
    : items.value.reduce((acc, c) => acc + (c.total_size_bytes || 0), 0),
);

const effectiveMissingCount = computed(() =>
  totalMissingCount.value !== null
    ? totalMissingCount.value
    : items.value.filter((c) => isCardMissing(c)).length,
);

const commandMetrics = computed<CommandMetric[]>(() => {
  const m: CommandMetric[] = [{ label: `${formatNumber(total.value)} titles` }];
  if (effectiveSizeBytes.value > 0) {
    m.push({ label: formatBytes(effectiveSizeBytes.value) });
  }
  if (effectiveMissingCount.value > 0) {
    m.push({ label: `${formatNumber(effectiveMissingCount.value)} missing`, tone: 'err' });
  }
  return m;
});

const shelfGridClass = computed(() => shelfGridClassForDensity(density.value));

function setViewMode(mode: LibraryViewMode): void {
  viewMode.value = mode;
  if (mode === 'split') {
    if (isLgViewport.value) {
      if (!inspectedCard.value && items.value.length > 0) {
        inspectedCard.value = items.value[0] ?? null;
      }
    } else {
      inspectedCard.value = null;
    }
  } else {
    inspectedCard.value = null;
  }
}

function openCard(card: BrowseTargetCardResponse): void {
  if (isDesktopViewport.value) {
    void router.push(`/media/${card.media_item_id}?target=${card.version_target_id}`);
    return;
  }
  inspectedCard.value = card;
}

watch(isDesktopViewport, (desktop) => {
  if (desktop && viewMode.value !== 'split') {
    inspectedCard.value = null;
  }
});

watch(
  [
    libraryIdRef,
    virtualLibraryIdRef,
    debouncedSearch,
    quickStatus,
    filterVersions,
    filterLabel,
    filterProfileId,
    filterResolution,
    filterHdr,
    filterGenreId,
    filterPersonId,
    filterTagId,
    filterStatus,
    filterMediaType,
    debouncedYearMin,
    debouncedYearMax,
    startsWith,
    sortBy,
    sortDir,
  ],
  (_next, prev) => {
    const scopeChanged =
      prev !== undefined && (prev[0] !== props.libraryId || prev[1] !== props.virtualLibraryId);
    if (scopeChanged) {
      inspectedCard.value = null;
      clearSelection();
      activeScanJobId.value = null;
      scanNotice.value = '';
      hydrateFiltersFromRoute();
    }
    if (!isHydratingFromRoute() && !scopeChanged) {
      syncQueryParams();
    }
    void fetchBrowse(false);
  },
  { immediate: true },
);

async function triggerLibraryScan(): Promise<void> {
  if (!props.libraryId || !canManage.value || scanning.value || activeLibraryScan.value) return;
  scanning.value = true;
  scanNotice.value = '';
  errorMsg.value = '';
  try {
    const accepted = await scanLibrary(props.libraryId);
    activeScanJobId.value = String(accepted.job_id);
    jobs.track(String(accepted.job_id), accepted.kind, props.libraryId);
    scanNotice.value = 'Library scan queued — titles will refresh automatically when finished.';
  } catch (err) {
    errorMsg.value = err instanceof ApiClientError ? err.message : 'Failed to start library scan.';
  } finally {
    scanning.value = false;
  }
}

onKeyStroke(['ArrowDown', 'ArrowUp'], (e) => {
  if (
    viewMode.value !== 'split' ||
    items.value.length === 0 ||
    addModalOpen.value ||
    massEditOpen.value ||
    showOverlayInspector.value
  ) {
    return;
  }
  const tag = (e.target as HTMLElement | null)?.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
  e.preventDefault();
  const curIdx = inspectedCard.value
    ? items.value.findIndex(
        (c) => String(c.version_target_id) === String(inspectedCard.value?.version_target_id),
      )
    : -1;
  const nextIdx =
    e.key === 'ArrowDown'
      ? Math.min(items.value.length - 1, curIdx + 1)
      : Math.max(0, curIdx - 1);
  inspectedCard.value = items.value[nextIdx] ?? null;
  if (e.key === 'ArrowDown' && nextIdx >= items.value.length - 5 && canAutoLoadMore()) {
    void fetchBrowse(true);
  }
});

async function loadLibraryPeople(): Promise<void> {
  try {
    const libId = props.libraryId ? Number(props.libraryId) : undefined;
    people.value = await listLibraryPeople({
      library_id: Number.isFinite(libId) ? libId : undefined,
      limit: 100,
    });
  } catch {
    people.value = [];
  }
}

watch(libraryIdRef, () => {
  void loadLibraryPeople();
});

onMounted(async () => {
  const [pRes, gRes, tRes] = await Promise.allSettled([
    listQualityProfiles(),
    listGenres(),
    listTags(),
    loadLibraryPeople(),
  ]);
  if (pRes.status === 'fulfilled') profiles.value = pRes.value;
  if (gRes.status === 'fulfilled') genres.value = gRes.value;
  if (tRes.status === 'fulfilled') tags.value = tRes.value;
});
</script>

<template>
  <div class="mx-auto max-w-[1600px] px-4 py-4 sm:px-6 space-y-4">
    <LibraryFilterBar
      v-model:quick-status="quickStatus"
      v-model:filter-versions="filterVersions"
      v-model:filter-label="filterLabel"
      v-model:search-text="searchText"
      v-model:sort-by="sortBy"
      v-model:sort-dir="sortDir"
      v-model:density="density"
      v-model:show-scrubber="showScrubber"
      v-model:filter-profile-id="filterProfileId"
      v-model:filter-resolution="filterResolution"
      v-model:filter-hdr="filterHdr"
      v-model:filter-genre-id="filterGenreId"
      v-model:filter-person-id="filterPersonId"
      v-model:filter-tag-id="filterTagId"
      v-model:filter-status="filterStatus"
      v-model:filter-media-type="filterMediaType"
      v-model:filter-year-min="filterYearMin"
      v-model:filter-year-max="filterYearMax"
      v-model:starts-with="startsWith"
      :metrics="commandMetrics"
      :secondary-filter-count="secondaryFilterCount"
      :has-any-filter="hasAnyFilter"
      :view-mode="viewMode"
      :year-range-invalid="yearRangeInvalid"
      :show-status-filter="showStatusFilter"
      :show-media-type-filter="showMediaTypeFilter"
      :facets="facets"
      :profiles="profiles"
      :genres="genres"
      :people="people"
      :tags="tags"
      :can-manage="canManage"
      :library-id="libraryId ?? null"
      :scanning="scanning"
      :active-library-scan="activeLibraryScan"
      :scan-notice="scanNotice"
      :active-bulk-search="activeBulkSearch"
      :bulk-search-notice="bulkSearchNotice"
      :select-mode="selectMode"
      :selected-count="selectedIds.size"
      :loaded-count="items.length"
      @set-view-mode="setViewMode"
      @toggle-select-mode="selectMode ? clearSelection() : (selectMode = true)"
      @trigger-scan="triggerLibraryScan"
      @open-add="addModalOpen = true"
      @reset-filters="resetFilters"
      @select-all-loaded="selectAllLoaded"
      @open-mass-edit="massEditOpen = true"
      @clear-selection="clearSelection"
    />

    <!-- Error -->
    <div v-if="errorMsg" role="alert" class="alert alert-err text-xs text-err">
      {{ errorMsg }}
    </div>

    <!-- Loading Skeletons -->
    <div v-if="loading && items.length === 0" class="grid gap-3" :class="shelfGridClass">
      <div
        v-for="i in 12"
        :key="i"
        class="border border-border bg-card rounded-ui overflow-hidden animate-pulse"
      >
        <div class="aspect-[2/3] bg-obi" />
        <div class="p-2.5 space-y-1.5">
          <div class="h-3 w-3/4 bg-obi rounded-ui" />
          <div class="h-2.5 w-1/2 bg-obi rounded-ui" />
        </div>
      </div>
    </div>

    <!-- Empty States -->
    <div
      v-else-if="!loading && items.length === 0"
      class="border border-border bg-card p-10 text-center space-y-3 rounded-ui"
    >
      <p class="text-sm font-medium text-fg">
        {{
          isDisabledVirtualLibrary
            ? 'This virtual library is currently disabled.'
            : hasAnyFilter
              ? 'No titles match the active filters.'
              : virtualLibraryId
                ? 'No titles match this virtual library’s rules yet.'
                : 'This library is empty.'
        }}
      </p>
      <div class="flex flex-wrap items-center justify-center gap-2">
        <button
          v-if="hasAnyFilter"
          type="button"
          class="inline-flex h-9 items-center gap-1.5 border border-border bg-bg px-3.5 text-xs font-medium text-fg rounded-ui cursor-pointer"
          @click="resetFilters"
        >
          <RotateCcw class="h-3.5 w-3.5" />
          Reset Filters
        </button>
        <template v-else-if="canManage && !isDisabledVirtualLibrary">
          <button
            type="button"
            class="inline-flex h-9 items-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer"
            @click="addModalOpen = true"
          >
            <Plus class="h-3.5 w-3.5" />
            Add Title
          </button>
          <button
            v-if="libraryId"
            type="button"
            :disabled="scanning || Boolean(activeLibraryScan)"
            class="inline-flex h-9 items-center gap-1.5 border border-border bg-bg px-3.5 text-xs font-medium text-fg rounded-ui cursor-pointer disabled:opacity-50"
            @click="triggerLibraryScan"
          >
            <RefreshCw class="h-3.5 w-3.5" :class="scanning || activeLibraryScan ? 'animate-spin' : ''" />
            Scan Library
          </button>
        </template>
      </div>
    </div>

    <!-- Split Studio -->
    <LibrarySplitStudio
      v-else-if="viewMode === 'split'"
      :items="items"
      :inspected-card="inspectedCard"
      :is-lg-viewport="isLgViewport"
      :select-mode="selectMode"
      :selected-ids="selectedIds"
      :profile-names="profileNames"
      :profiles="profiles"
      @inspect="inspectedCard = $event"
      @toggle-select="toggleSelectCard"
      @updated="fetchBrowse(false)"
    />

    <!-- Non-Split View Modes + Shared A–Z Scrubber -->
    <div v-else class="flex items-start gap-3">
      <div class="min-w-0 flex-1">
        <LibraryShelfGrid
          v-if="viewMode === 'shelf'"
          :items="items"
          :grid-class="shelfGridClass"
          :library-id="libraryId ?? null"
          :library-names="libraryNames"
          :select-mode="selectMode"
          :selected-ids="selectedIds"
          :inspected-target-id="inspectedCard ? String(inspectedCard.version_target_id) : null"
          @open-card="openCard"
          @toggle-select="toggleSelectCard"
        />

        <LibraryOverviewGrid
          v-else-if="viewMode === 'overview'"
          :items="items"
          :library-id="libraryId ?? null"
          :library-names="libraryNames"
          :profile-names="profileNames"
          :select-mode="selectMode"
          :selected-ids="selectedIds"
          @open-card="openCard"
          @toggle-select="toggleSelectCard"
        />

        <LibraryCompactList
          v-else-if="viewMode === 'compact'"
          :items="items"
          :select-mode="selectMode"
          :selected-ids="selectedIds"
          @open-card="openCard"
          @toggle-select="toggleSelectCard"
        />

        <LibraryLedgerTable
          v-else
          :items="items"
          :library-id="libraryId ?? null"
          :library-names="libraryNames"
          :select-mode="selectMode"
          :selected-ids="selectedIds"
          :all-loaded-selected="allLoadedSelected"
          @open-card="openCard"
          @toggle-select="toggleSelectCard"
          @toggle-select-all="toggleSelectAllLoaded"
        />
      </div>

      <LibraryScrubber
        v-if="showScrubber && sortBy === 'sort_title'"
        :buckets="scrubber"
        :active-letter="startsWith"
        @pick="startsWith = $event"
      />
    </div>

    <!-- Infinite Scroll Sentinel -->
    <div
      v-if="hasMore && items.length > 0"
      :ref="(el) => { loadMoreSentinelRef = (el as HTMLElement | null); }"
      data-infinite-scroll-sentinel
      class="flex min-h-10 items-center justify-center pt-2"
    >
      <div
        v-if="loadingMore"
        role="status"
        aria-live="polite"
        class="inline-flex items-center gap-2 font-mono text-xs text-muted tabular-nums"
      >
        <Loader2 class="h-3.5 w-3.5 animate-spin text-accent" />
        <span>Loading more titles… ({{ formatNumber(items.length) }} / {{ formatNumber(total) }})</span>
      </div>
      <div
        v-else-if="loadMoreError"
        role="alert"
        class="inline-flex flex-wrap items-center justify-center gap-2 border border-err/40 bg-err-soft px-3 py-1.5 text-xs text-err rounded-ui"
      >
        <span>{{ loadMoreError }}</span>
        <button
          type="button"
          class="border border-err/50 bg-card px-2.5 py-1 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer"
          @click="fetchBrowse(true)"
        >
          Retry
        </button>
      </div>
      <span v-else class="font-mono text-[11px] text-muted tabular-nums">
        Showing {{ formatNumber(items.length) }} of {{ formatNumber(total) }}
      </span>
    </div>

    <LibraryQuickInspector
      :open="showOverlayInspector"
      :card="inspectedCard"
      mode="overlay"
      :profile-names="profileNames"
      :profiles="profiles"
      @close="inspectedCard = null"
      @updated="fetchBrowse(false)"
    />

    <AddMediaModal
      :open="addModalOpen"
      :media-type="currentLibrary?.media_type ?? null"
      :library-id="libraryId ?? null"
      @close="addModalOpen = false"
      @added="fetchBrowse(false)"
    />

    <MassEditModal
      :open="massEditOpen"
      :target-ids="Array.from(selectedIds)"
      :profiles="profiles"
      :tags="tags"
      :root-folders="selectedLibraryForMassEdit?.root_folders ?? []"
      :suggested-labels="(facets?.labels ?? []).map((b) => b.value)"
      :can-delete="canDelete"
      :can-grab="canGrab"
      :read-only-mode="readOnlyMode"
      :recycle-bin-path="recycleBinPath"
      @close="massEditOpen = false"
      @saved="
        clearSelection();
        fetchBrowse(false);
      "
      @search-queued="handleBulkSearchQueued"
      @removed="handleMassRemoved"
    />
  </div>
</template>

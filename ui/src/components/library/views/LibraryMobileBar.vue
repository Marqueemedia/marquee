<script setup lang="ts">
/**
 * Compact mobile-first (`md:hidden`) Library toolbar with thumb-reachable bottom sheets.
 *
 * Replaces the 7-row wrapped desktop CommandBar on phones with a 2-row bar (Search + Filter sheet +
 * View/Actions sheet + Add button, plus a single-line horizontally scrollable status strip) so
 * poster artwork starts immediately above the fold.
 */
import { computed, ref } from 'vue';
import {
  ArrowDown,
  ArrowUp,
  CheckSquare,
  Grid3x3,
  LayoutList,
  List,
  Loader2,
  MoreHorizontal,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  SlidersHorizontal,
  Table2,
  X,
} from 'lucide-vue-next';
import type { CommandMetric } from '@/components/primitives/types';
import type { BrowseFacetsResponse } from '@/api/libraries';
import type { GenreResponse, MediaType } from '@/api/media';
import type { LocalPersonSummaryResponse } from '@/api/people';
import type { QualityProfileResponse } from '@/api/quality';
import type { TagResponse } from '@/api/tags';
import type { LibraryVersionsFilter } from '@/composables/useLibraryFilters';
import type {
  LibraryQuickStatus,
  LibrarySortBy,
  LibraryViewMode,
} from '@/lib/libraryCard';
import { qualityProfileOptionLabel } from '@/lib/quality';
import type { TrackedJob } from '@/stores/jobs';
import { useFocusTrap } from '@/composables/useFocusTrap';
import { useOverlayStack } from '@/composables/useOverlayStack';

const props = defineProps<{
  metrics: CommandMetric[];
  secondaryFilterCount: number;
  hasAnyFilter: boolean;
  quickStatus: LibraryQuickStatus;
  filterVersions?: LibraryVersionsFilter;
  filterLabel?: string;
  searchText: string;
  sortBy: LibrarySortBy;
  sortDir: 'asc' | 'desc';
  viewMode: LibraryViewMode;
  density: 1 | 2 | 3;
  showScrubber: boolean;
  filterProfileId: string;
  filterResolution: string;
  filterHdr: string;
  filterContentRating?: string;
  filterGenreId: string;
  filterPersonId?: string;
  filterTagId: string;
  filterStatus: string;
  filterMediaType: '' | MediaType;
  filterYearMin: string;
  filterYearMax: string;
  yearRangeInvalid: boolean;
  startsWith: string | null;
  showStatusFilter: boolean;
  showMediaTypeFilter: boolean;
  facets: BrowseFacetsResponse | null;
  profiles: QualityProfileResponse[];
  genres: GenreResponse[];
  people?: LocalPersonSummaryResponse[];
  tags: TagResponse[];
  canManage: boolean;
  libraryId: string | null;
  scanning: boolean;
  activeLibraryScan: TrackedJob | null;
  scanNotice: string;
  activeBulkSearch?: TrackedJob | null;
  bulkSearchNotice?: string;
  selectMode: boolean;
}>();

const emit = defineEmits<{
  'update:quickStatus': [value: LibraryQuickStatus];
  'update:filterVersions': [value: LibraryVersionsFilter];
  'update:filterLabel': [value: string];
  'update:searchText': [value: string];
  'update:sortBy': [value: LibrarySortBy];
  'update:sortDir': [value: 'asc' | 'desc'];
  'update:density': [value: 1 | 2 | 3];
  'update:showScrubber': [value: boolean];
  'update:filterProfileId': [value: string];
  'update:filterResolution': [value: string];
  'update:filterHdr': [value: string];
  'update:filterContentRating': [value: string];
  'update:filterGenreId': [value: string];
  'update:filterPersonId': [value: string];
  'update:filterTagId': [value: string];
  'update:filterStatus': [value: string];
  'update:filterMediaType': [value: '' | MediaType];
  'update:filterYearMin': [value: string];
  'update:filterYearMax': [value: string];
  'update:startsWith': [value: string | null];
  setViewMode: [mode: LibraryViewMode];
  toggleSelectMode: [];
  triggerScan: [];
  openAdd: [];
  resetFilters: [];
}>();

const activeSheet = ref<'filters' | 'actions' | null>(null);

const SORT_LABELS: Record<LibrarySortBy, string> = {
  sort_title: 'Title',
  year: 'Year',
  rating: 'Rating',
  added: 'Added',
  size: 'Size',
};

const sortSummary = computed(
  () => `${SORT_LABELS[props.sortBy] ?? 'Title'} ${props.sortDir === 'asc' ? '↑' : '↓'}`,
);

const metricsCaption = computed(() =>
  props.metrics
    .slice(0, 2)
    .map((m) => m.label)
    .join(' · '),
);

const filterSheetPanelRef = ref<HTMLElement | null>(null);
const actionsSheetPanelRef = ref<HTMLElement | null>(null);
const filtersSheetOpen = computed(() => activeSheet.value === 'filters');
const actionsSheetOpen = computed(() => activeSheet.value === 'actions');
const anySheetOpen = computed(() => activeSheet.value !== null);

useFocusTrap(filterSheetPanelRef, filtersSheetOpen);
useFocusTrap(actionsSheetPanelRef, actionsSheetOpen);
useOverlayStack(anySheetOpen, {
  lockScroll: true,
  onEscape: () => {
    activeSheet.value = null;
  },
});
</script>

<template>
  <div data-mobile-library-bar class="space-y-2 min-w-0">
    <!-- Row 1: Search + Filter Sheet + More Actions Sheet + Add -->
    <div class="flex items-center gap-1.5 min-w-0">
      <div class="relative flex-1 min-w-0">
        <Search class="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
        <input
          :value="searchText"
          type="search"
          aria-label="Filter library titles"
          placeholder="Filter titles…"
          class="h-10 w-full border border-border bg-card pl-8 pr-2.5 text-base text-fg rounded-ui focus:border-border-strong focus:outline-none"
          @input="emit('update:searchText', ($event.target as HTMLInputElement).value)"
        />
      </div>

      <button
        type="button"
        data-mobile-filter-trigger
        class="relative inline-flex h-10 shrink-0 items-center gap-1.5 border px-2.5 text-xs font-medium rounded-ui cursor-pointer transition-colors"
        :class="
          secondaryFilterCount > 0 || activeSheet === 'filters'
            ? 'border-accent bg-accent-soft text-accent'
            : 'border-border bg-card text-fg'
        "
        aria-label="Sort and filter library"
        :aria-expanded="activeSheet === 'filters'"
        @click="activeSheet = activeSheet === 'filters' ? null : 'filters'"
      >
        <SlidersHorizontal class="h-3.5 w-3.5" />
        <span>Filter</span>
        <span
          v-if="secondaryFilterCount > 0"
          class="inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-accent px-1 font-mono text-[10px] font-semibold text-accent-fg tabular-nums"
        >
          {{ secondaryFilterCount }}
        </span>
      </button>

      <button
        type="button"
        data-mobile-actions-trigger
        class="inline-flex h-10 w-10 shrink-0 items-center justify-center border rounded-ui cursor-pointer transition-colors"
        :class="
          selectMode || showScrubber || activeSheet === 'actions'
            ? 'border-accent bg-accent-soft text-accent'
            : 'border-border bg-card text-fg'
        "
        aria-label="View and library actions"
        :aria-expanded="activeSheet === 'actions'"
        @click="activeSheet = activeSheet === 'actions' ? null : 'actions'"
      >
        <MoreHorizontal class="h-4 w-4" />
      </button>

      <button
        v-if="canManage"
        type="button"
        class="inline-flex h-10 w-10 shrink-0 items-center justify-center bg-accent text-accent-fg rounded-ui cursor-pointer"
        aria-label="Add Title"
        title="Add Title"
        @click="emit('openAdd')"
      >
        <Plus class="h-4.5 w-4.5" />
      </button>
    </div>

    <!-- Row 2: Single-line Horizontal Scrollable Status Strip -->
    <div class="flex items-center gap-1.5 overflow-x-auto pb-0.5 [-ms-overflow-style:none] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
      <button
        v-for="tab in [
          { id: 'all', label: 'All' },
          { id: 'available', label: 'Available' },
          { id: 'upgrades', label: 'Upgrades' },
          { id: 'missing', label: 'Missing' },
          { id: 'unmonitored', label: 'Unmonitored' },
        ] as const"
        :key="`m-${tab.id}`"
        type="button"
        class="h-7 shrink-0 whitespace-nowrap rounded-full border px-2.5 text-xs font-medium transition-colors cursor-pointer"
        :class="
          quickStatus === tab.id
            ? 'border-accent bg-accent text-accent-fg'
            : 'border-border bg-card text-muted hover:text-fg'
        "
        @click="emit('update:quickStatus', tab.id)"
      >
        {{ tab.label }}
      </button>
      <button
        type="button"
        :aria-pressed="filterVersions === 'multi'"
        class="h-7 shrink-0 whitespace-nowrap rounded-full border px-2.5 text-xs font-medium transition-colors cursor-pointer"
        :class="
          filterVersions === 'multi'
            ? 'border-accent bg-accent text-accent-fg'
            : 'border-border bg-card text-muted hover:text-fg'
        "
        @click="emit('update:filterVersions', filterVersions === 'multi' ? '' : 'multi')"
      >
        Has Versions
      </button>
    </div>

    <!-- Compact Metrics + Active Sort Caption -->
    <div class="flex items-center justify-between gap-2 px-0.5 font-mono text-[11px] text-muted tabular-nums">
      <span class="truncate">{{ metricsCaption }}</span>
      <button
        type="button"
        class="shrink-0 text-fg hover:text-accent cursor-pointer"
        @click="activeSheet = 'filters'"
      >
        Sort: {{ sortSummary }} ▾
      </button>
    </div>

    <!-- Active Banners (Scan / Bulk Search / Letter Filter) -->
    <div v-if="activeLibraryScan" role="status" class="space-y-1.5 border border-accent/40 bg-accent-soft px-3 py-2 text-xs rounded-ui">
      <div class="flex items-center justify-between gap-2">
        <span class="inline-flex items-center gap-1.5 font-medium text-accent min-w-0 truncate">
          <Loader2 class="h-3.5 w-3.5 animate-spin shrink-0" />
          <span class="truncate">{{ activeLibraryScan.message || 'Scanning library…' }}</span>
        </span>
        <span v-if="activeLibraryScan.total > 0" class="font-mono text-[11px] tabular-nums text-fg shrink-0">
          {{ activeLibraryScan.current }} / {{ activeLibraryScan.total }}
        </span>
      </div>
      <div v-if="activeLibraryScan.total > 0" class="h-1 w-full overflow-hidden bg-bg rounded-[1px]">
        <div
          class="h-full bg-accent transition-all duration-150"
          :style="{ width: `${Math.min(100, Math.round((activeLibraryScan.current / activeLibraryScan.total) * 100))}%` }"
        />
      </div>
    </div>
    <div v-else-if="scanNotice" role="status" class="border border-ok/40 bg-ok-soft px-3 py-2 text-xs text-ok rounded-ui">
      {{ scanNotice }}
    </div>

    <div v-if="activeBulkSearch" role="status" class="space-y-1.5 border border-accent/40 bg-accent-soft px-3 py-2 text-xs rounded-ui">
      <div class="flex items-center justify-between gap-2">
        <span class="inline-flex items-center gap-1.5 font-medium text-accent min-w-0 truncate">
          <Loader2 class="h-3.5 w-3.5 animate-spin shrink-0" />
          <span class="truncate">{{ activeBulkSearch.message || 'Searching indexers…' }}</span>
        </span>
        <span v-if="activeBulkSearch.total > 0" class="font-mono text-[11px] tabular-nums text-fg shrink-0">
          {{ activeBulkSearch.current }} / {{ activeBulkSearch.total }}
        </span>
      </div>
    </div>
    <div v-else-if="bulkSearchNotice" role="status" class="border border-ok/40 bg-ok-soft px-3 py-2 text-xs text-ok rounded-ui">
      {{ bulkSearchNotice }}
    </div>

    <div v-if="startsWith" class="flex items-center gap-2 text-xs">
      <span class="inline-flex items-center gap-1.5 border border-accent/40 bg-accent-soft px-2 py-0.5 font-mono text-[11px] text-accent rounded-chip">
        <span>Starts with: {{ startsWith }}</span>
        <button type="button" class="hover:text-fg cursor-pointer" aria-label="Clear letter filter" @click="emit('update:startsWith', null)">
          <X class="h-3 w-3" />
        </button>
      </span>
    </div>

    <!-- Bottom Sheet: Sort & Filters -->
    <div
      v-if="activeSheet === 'filters'"
      data-mobile-filter-sheet
      class="fixed inset-0 z-40 md:hidden"
      role="dialog"
      aria-modal="true"
      aria-label="Sort and filters"
    >
      <div class="absolute inset-0 bg-black/55 backdrop-blur-[1px]" @click="activeSheet = null" />
      <div
        ref="filterSheetPanelRef"
        class="absolute inset-x-0 bottom-14 max-h-[75dvh] overflow-y-auto border-t border-border bg-bg rounded-t-2xl shadow-xl pb-[env(safe-area-inset-bottom)]"
      >
        <div class="sticky top-0 z-10 flex items-center justify-between border-b border-border bg-bg/95 px-4 py-3 backdrop-blur-xs">
          <span class="font-mono text-xs font-semibold uppercase tracking-wider text-muted">
            Sort &amp; Filters
          </span>
          <div class="flex items-center gap-3">
            <button
              v-if="hasAnyFilter"
              type="button"
              class="inline-flex items-center gap-1 text-xs text-muted hover:text-fg cursor-pointer"
              @click="emit('resetFilters')"
            >
              <RotateCcw class="h-3 w-3" />
              Reset
            </button>
            <button
              type="button"
              class="text-xs font-semibold text-accent cursor-pointer"
              @click="activeSheet = null"
            >
              Done
            </button>
          </div>
        </div>

        <div class="p-4 space-y-4">
          <!-- Sort Row -->
          <div class="space-y-1.5">
            <label class="block micro-label">Sort</label>
            <div class="flex items-center gap-2">
              <select
                :value="sortBy"
                aria-label="Mobile sort by"
                class="h-10 flex-1 border border-border bg-card px-2.5 text-base text-fg rounded-ui"
                @change="emit('update:sortBy', ($event.target as HTMLSelectElement).value as LibrarySortBy)"
              >
                <option value="sort_title">Title</option>
                <option value="year">Year</option>
                <option value="rating">Rating</option>
                <option value="added">Added</option>
                <option value="size">Size</option>
              </select>
              <button
                type="button"
                class="inline-flex h-10 items-center gap-1.5 border border-border bg-card px-3 text-xs font-medium text-fg rounded-ui cursor-pointer"
                @click="emit('update:sortDir', sortDir === 'asc' ? 'desc' : 'asc')"
              >
                <ArrowUp v-if="sortDir === 'asc'" class="h-3.5 w-3.5" />
                <ArrowDown v-else class="h-3.5 w-3.5" />
                <span>{{ sortDir === 'asc' ? 'Asc' : 'Desc' }}</span>
              </button>
            </div>
          </div>

          <!-- Filter Grid -->
          <div class="grid grid-cols-2 gap-3">
            <div class="space-y-1">
              <label class="block micro-label">Quality Profile</label>
              <select
                :value="filterProfileId"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterProfileId', ($event.target as HTMLSelectElement).value)"
              >
                <option value="">All Profiles</option>
                <option v-for="p in profiles" :key="String(p.id)" :value="String(p.id)">
                  {{ qualityProfileOptionLabel(p) }}
                </option>
              </select>
            </div>

            <div class="space-y-1">
              <label class="block micro-label">Resolution</label>
              <select
                :value="filterResolution"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterResolution', ($event.target as HTMLSelectElement).value)"
              >
                <option value="">Any</option>
                <option v-for="b in facets?.resolutions ?? []" :key="b.value" :value="b.value">
                  {{ b.value }} ({{ b.count }})
                </option>
              </select>
            </div>

            <div class="space-y-1">
              <label class="block micro-label">HDR</label>
              <select
                :value="filterHdr"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterHdr', ($event.target as HTMLSelectElement).value)"
              >
                <option value="">Any</option>
                <option v-for="b in facets?.hdr_formats ?? []" :key="b.value" :value="b.value">
                  {{ b.value }} ({{ b.count }})
                </option>
              </select>
            </div>

            <div class="space-y-1">
              <label class="block micro-label">Content Rating</label>
              <select
                :value="filterContentRating ?? ''"
                aria-label="Filter by content rating"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterContentRating', ($event.target as HTMLSelectElement).value)"
              >
                <option value="">Any Rating</option>
                <option
                  v-if="filterContentRating && !(facets?.content_ratings ?? []).some((b) => b.value.toLowerCase() === (filterContentRating ?? '').toLowerCase())"
                  :value="filterContentRating"
                >
                  {{ filterContentRating }}
                </option>
                <option v-for="b in facets?.content_ratings ?? []" :key="b.value" :value="b.value">
                  {{ b.value }} ({{ b.count }})
                </option>
              </select>
            </div>

            <div class="space-y-1">
              <label class="block micro-label">Genre</label>
              <select
                :value="filterGenreId"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterGenreId', ($event.target as HTMLSelectElement).value)"
              >
                <option value="">All Genres</option>
                <option v-for="g in genres" :key="String(g.id)" :value="String(g.id)">
                  {{ g.name }}
                </option>
              </select>
            </div>

            <div class="space-y-1">
              <label class="block micro-label">Tag</label>
              <select
                :value="filterTagId"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterTagId', ($event.target as HTMLSelectElement).value)"
              >
                <option value="">All Tags</option>
                <option v-for="t in tags" :key="String(t.id)" :value="String(t.id)">
                  {{ t.name }}
                </option>
              </select>
            </div>

            <div v-if="(people && people.length > 0) || Boolean(filterPersonId)" class="space-y-1">
              <label class="block micro-label">Cast &amp; Crew</label>
              <select
                :value="filterPersonId ?? ''"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterPersonId', ($event.target as HTMLSelectElement).value)"
              >
                <option value="">All People</option>
                <option v-for="p in people ?? []" :key="String(p.id)" :value="String(p.id)">
                  {{ p.name }} ({{ p.media_count }})
                </option>
              </select>
            </div>

            <div v-if="showStatusFilter" class="space-y-1">
              <label class="block micro-label">Status</label>
              <select
                :value="filterStatus"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterStatus', ($event.target as HTMLSelectElement).value)"
              >
                <option value="">Any Status</option>
                <option v-for="b in facets?.statuses ?? []" :key="b.value" :value="b.value">
                  {{ b.value }} ({{ b.count }})
                </option>
              </select>
            </div>

            <div v-if="showMediaTypeFilter" class="space-y-1">
              <label class="block micro-label">Media Type</label>
              <select
                :value="filterMediaType"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterMediaType', ($event.target as HTMLSelectElement).value as '' | MediaType)"
              >
                <option value="">All Types</option>
                <option v-for="b in facets?.media_types ?? []" :key="b.value" :value="b.value">
                  {{ b.value.toUpperCase() }} ({{ b.count }})
                </option>
              </select>
            </div>

            <div class="space-y-1">
              <label class="block micro-label">Version Label</label>
              <select
                :value="filterLabel ?? ''"
                aria-label="Filter by version label"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterLabel', ($event.target as HTMLSelectElement).value)"
              >
                <option value="">All Versions</option>
                <option
                  v-if="filterLabel && !(facets?.labels ?? []).some((b) => b.value.toLowerCase() === (filterLabel ?? '').toLowerCase())"
                  :value="filterLabel"
                >
                  {{ filterLabel }}
                </option>
                <option v-for="b in facets?.labels ?? []" :key="b.value" :value="b.value">
                  {{ b.value }} ({{ b.count }})
                </option>
              </select>
            </div>

            <div class="space-y-1">
              <label class="block micro-label">Versions</label>
              <select
                :value="filterVersions ?? ''"
                class="h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui"
                @change="emit('update:filterVersions', ($event.target as HTMLSelectElement).value as LibraryVersionsFilter)"
              >
                <option value="">Any</option>
                <option value="multi">Has Versions (2+)</option>
                <option value="single">Single Version</option>
              </select>
            </div>
          </div>

          <!-- Year Range -->
          <div class="space-y-1.5">
            <label class="block micro-label">Release Year</label>
            <div class="flex items-center gap-2">
              <input
                :value="filterYearMin"
                type="number"
                placeholder="Min year"
                class="field flex-1 font-mono tabular-nums text-base"
                @input="emit('update:filterYearMin', ($event.target as HTMLInputElement).value)"
              />
              <span class="text-xs text-muted">–</span>
              <input
                :value="filterYearMax"
                type="number"
                placeholder="Max year"
                class="field flex-1 font-mono tabular-nums text-base"
                @input="emit('update:filterYearMax', ($event.target as HTMLInputElement).value)"
              />
            </div>
            <p v-if="yearRangeInvalid" role="alert" class="text-xs text-err">
              Min year must be ≤ max year.
            </p>
          </div>
        </div>
      </div>
    </div>

    <!-- Bottom Sheet: View & Library Actions -->
    <div
      v-if="activeSheet === 'actions'"
      data-mobile-actions-sheet
      class="fixed inset-0 z-40 md:hidden"
      role="dialog"
      aria-modal="true"
      aria-label="View and library actions"
    >
      <div class="absolute inset-0 bg-black/55 backdrop-blur-[1px]" @click="activeSheet = null" />
      <div
        ref="actionsSheetPanelRef"
        class="absolute inset-x-0 bottom-14 max-h-[75dvh] overflow-y-auto border-t border-border bg-bg rounded-t-2xl shadow-xl pb-[env(safe-area-inset-bottom)]"
      >
        <div class="sticky top-0 z-10 flex items-center justify-between border-b border-border bg-bg/95 px-4 py-3 backdrop-blur-xs">
          <span class="font-mono text-xs font-semibold uppercase tracking-wider text-muted">
            View &amp; Actions
          </span>
          <button
            type="button"
            class="text-xs font-semibold text-accent cursor-pointer"
            @click="activeSheet = null"
          >
            Done
          </button>
        </div>

        <div class="p-4 space-y-4">
          <!-- Layout Switcher -->
          <div class="space-y-1.5">
            <span class="block micro-label">Layout</span>
            <div class="grid grid-cols-4 gap-1.5">
              <button
                type="button"
                class="flex flex-col items-center gap-1 rounded-ui border py-2 text-xs font-medium cursor-pointer"
                :class="viewMode === 'shelf' ? 'border-accent bg-accent-soft text-accent' : 'border-border bg-card text-muted'"
                @click="emit('setViewMode', 'shelf')"
              >
                <Grid3x3 class="h-4 w-4" />
                <span>Grid</span>
              </button>
              <button
                type="button"
                class="flex flex-col items-center gap-1 rounded-ui border py-2 text-xs font-medium cursor-pointer"
                :class="viewMode === 'overview' ? 'border-accent bg-accent-soft text-accent' : 'border-border bg-card text-muted'"
                @click="emit('setViewMode', 'overview')"
              >
                <LayoutList class="h-4 w-4" />
                <span>Cards</span>
              </button>
              <button
                type="button"
                class="flex flex-col items-center gap-1 rounded-ui border py-2 text-xs font-medium cursor-pointer"
                :class="viewMode === 'ledger' ? 'border-accent bg-accent-soft text-accent' : 'border-border bg-card text-muted'"
                @click="emit('setViewMode', 'ledger')"
              >
                <Table2 class="h-4 w-4" />
                <span>Table</span>
              </button>
              <button
                type="button"
                class="flex flex-col items-center gap-1 rounded-ui border py-2 text-xs font-medium cursor-pointer"
                :class="viewMode === 'compact' ? 'border-accent bg-accent-soft text-accent' : 'border-border bg-card text-muted'"
                @click="emit('setViewMode', 'compact')"
              >
                <List class="h-4 w-4" />
                <span>List</span>
              </button>
            </div>
          </div>

          <!-- Poster Size Slider -->
          <div
            v-if="viewMode === 'shelf'"
            class="flex items-center justify-between gap-3 rounded-ui border border-border bg-card px-3 py-2.5"
          >
            <span class="micro-label">Poster Size</span>
            <input
              :value="density"
              type="range"
              min="1"
              max="3"
              step="1"
              class="w-32 cursor-pointer accent-accent"
              aria-label="Mobile poster size"
              @input="emit('update:density', Number(($event.target as HTMLInputElement).value) as 1 | 2 | 3)"
            />
          </div>

          <!-- Actions -->
          <div class="space-y-1.5">
            <button
              v-if="canManage"
              type="button"
              class="flex w-full items-center justify-between rounded-ui border px-3 py-2.5 text-left text-sm font-medium cursor-pointer"
              :class="selectMode ? 'border-accent bg-accent-soft text-accent' : 'border-border bg-card text-fg'"
              @click="
                emit('toggleSelectMode');
                activeSheet = null;
              "
            >
              <span class="inline-flex items-center gap-2.5">
                <CheckSquare class="h-4 w-4" />
                <span>Select &amp; Mass Edit</span>
              </span>
              <span class="font-mono text-xs text-muted">{{ selectMode ? 'On' : 'Off' }}</span>
            </button>

            <button
              v-if="viewMode !== 'split' && sortBy === 'sort_title'"
              type="button"
              class="flex w-full items-center justify-between rounded-ui border px-3 py-2.5 text-left text-sm font-medium cursor-pointer"
              :class="showScrubber ? 'border-accent bg-accent-soft text-accent' : 'border-border bg-card text-fg'"
              @click="
                emit('update:showScrubber', !showScrubber);
                activeSheet = null;
              "
            >
              <span>A–Z Alphabet Scrubber</span>
              <span class="font-mono text-xs text-muted">{{ showScrubber ? 'On' : 'Off' }}</span>
            </button>

            <button
              v-if="canManage && libraryId"
              type="button"
              :disabled="scanning || Boolean(activeLibraryScan)"
              class="flex w-full items-center justify-between rounded-ui border border-border bg-card px-3 py-2.5 text-left text-sm font-medium text-fg cursor-pointer disabled:opacity-50"
              @click="
                emit('triggerScan');
                activeSheet = null;
              "
            >
              <span class="inline-flex items-center gap-2.5">
                <RefreshCw class="h-4 w-4" :class="scanning || activeLibraryScan ? 'animate-spin' : ''" />
                <span>Scan Library</span>
              </span>
            </button>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

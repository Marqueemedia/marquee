<script setup lang="ts">
/**
 * Responsive Library command bar coordinating desktop filters/sort/view controls and `LibraryMobileBar`.
 *
 * Owns only local secondary-filter drawer toggle state; all filter, sort, and action mutations
 * emit upward to `LibraryView` / `useLibraryFilters`.
 */
import { ref } from 'vue';
import {
  ArrowDown,
  ArrowUp,
  CheckSquare,
  Columns2,
  Grid3x3,
  LayoutList,
  List,
  Loader2,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  SlidersHorizontal,
  Table2,
  X,
} from 'lucide-vue-next';
import { type CommandMetric, toneColorVar } from '@/components/primitives/types';
import LibraryMobileBar from './LibraryMobileBar.vue';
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

const secondaryOpen = ref(false);
</script>

<template>
  <!-- Desktop Structured 2-Tier Library Toolbar (md+) -->
  <section class="hidden md:block space-y-2.5 border-b border-border pb-3.5 min-w-0">
    <!-- Tier 1: Status Tabs + Metrics (left) | Library Actions (right) -->
    <div class="flex flex-wrap items-center justify-between gap-3 min-w-0">
      <div class="flex flex-wrap items-center gap-2.5 min-w-0">
        <!-- Segmented Status Tabs -->
        <div
          class="inline-flex items-center border border-border bg-card rounded-ui p-0.5"
          role="group"
          aria-label="Library status filter"
        >
          <button
            v-for="tab in [
              { id: 'all', label: 'All' },
              { id: 'available', label: 'Available' },
              { id: 'upgrades', label: 'Upgrades' },
              { id: 'missing', label: 'Missing' },
              { id: 'unmonitored', label: 'Unmonitored' },
            ] as const"
            :key="tab.id"
            type="button"
            class="h-7 px-2.5 text-xs font-medium rounded-[3px] transition-colors cursor-pointer"
            :class="
              quickStatus === tab.id
                ? 'bg-accent text-accent-fg shadow-2xs'
                : 'text-muted hover:text-fg hover:bg-obi/60'
            "
            @click="emit('update:quickStatus', tab.id)"
          >
            {{ tab.label }}
          </button>
        </div>

        <button
          type="button"
          :aria-pressed="filterVersions === 'multi'"
          class="h-8 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
          :class="
            filterVersions === 'multi'
              ? 'border-accent bg-accent-soft text-accent'
              : 'border-border bg-card text-muted hover:text-fg hover:bg-obi'
          "
          @click="emit('update:filterVersions', filterVersions === 'multi' ? '' : 'multi')"
        >
          Has Versions
        </button>

        <!-- Clean Typographic Metrics -->
        <div
          v-if="metrics.length > 0"
          class="hidden xl:inline-flex items-center gap-2 pl-1 font-mono text-[11px] tabular-nums text-muted"
        >
          <template v-for="(metric, idx) in metrics" :key="`${metric.label}-${idx}`">
            <span v-if="idx > 0" class="text-border-strong" aria-hidden="true">·</span>
            <span class="inline-flex items-center gap-1.5">
              <span
                v-if="metric.tone"
                class="h-1.5 w-1.5 rounded-full shrink-0"
                :style="{ backgroundColor: toneColorVar(metric.tone) }"
              />
              <span>{{ metric.label }}</span>
            </span>
          </template>
        </div>
      </div>

      <!-- Primary Library Actions -->
      <div v-if="canManage" class="flex items-center gap-1.5 shrink-0">
        <button
          type="button"
          class="inline-flex h-8 items-center gap-1.5 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
          :class="
            selectMode
              ? 'border-accent bg-accent-soft text-accent'
              : 'border-border bg-card text-fg hover:border-border-strong'
          "
          @click="emit('toggleSelectMode')"
        >
          <CheckSquare class="h-3.5 w-3.5" />
          Select
        </button>
        <button
          v-if="libraryId"
          type="button"
          :disabled="scanning || Boolean(activeLibraryScan)"
          class="inline-flex h-8 items-center gap-1.5 border border-border bg-card px-2.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui transition-colors cursor-pointer disabled:opacity-50"
          @click="emit('triggerScan')"
        >
          <RefreshCw class="h-3.5 w-3.5" :class="scanning || activeLibraryScan ? 'animate-spin' : ''" />
          Scan
        </button>
        <button
          type="button"
          class="inline-flex h-8 items-center gap-1.5 bg-accent px-3 text-xs font-semibold text-accent-fg rounded-ui hover:opacity-95 transition-opacity cursor-pointer"
          @click="emit('openAdd')"
        >
          <Plus class="h-3.5 w-3.5" />
          Add Title
        </button>
      </div>
    </div>

    <!-- Tier 2: Unified Browse, Filter & Display Strip -->
    <div class="flex flex-wrap items-center justify-between gap-2.5 rounded-ui border border-border bg-card/70 px-2.5 py-1.5 min-w-0">
      <!-- Left: Search + Secondary Filters + Sort -->
      <div class="flex flex-wrap items-center gap-2 min-w-0">
        <div class="relative w-52 lg:w-60">
          <Search class="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
          <input
            :value="searchText"
            type="search"
            placeholder="Filter titles..."
            class="h-8 w-full border border-border bg-bg pl-8 pr-2.5 text-base lg:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none"
            @input="emit('update:searchText', ($event.target as HTMLInputElement).value)"
          />
        </div>

        <button
          type="button"
          class="inline-flex h-8 items-center gap-1.5 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
          :class="
            secondaryOpen || secondaryFilterCount > 0
              ? 'border-accent/50 bg-accent-soft text-accent'
              : 'border-border bg-bg text-muted hover:text-fg hover:bg-obi'
          "
          :aria-expanded="secondaryOpen"
          @click="secondaryOpen = !secondaryOpen"
        >
          <SlidersHorizontal class="h-3.5 w-3.5 shrink-0" />
          <span>Filters</span>
          <span
            v-if="secondaryFilterCount > 0"
            class="bg-accent px-1.5 py-0.2 font-mono text-[10px] font-semibold tabular-nums text-accent-fg rounded-chip"
          >
            {{ secondaryFilterCount }}
          </span>
        </button>

        <div class="flex items-center">
          <select
            :value="sortBy"
            aria-label="Sort by"
            class="h-8 border border-border bg-bg px-2 text-base lg:text-xs text-fg rounded-l-ui"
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
            :aria-label="sortDir === 'asc' ? 'Ascending' : 'Descending'"
            class="flex h-8 w-8 items-center justify-center border border-l-0 border-border bg-bg text-muted hover:text-fg rounded-r-ui cursor-pointer"
            @click="emit('update:sortDir', sortDir === 'asc' ? 'desc' : 'asc')"
          >
            <ArrowUp v-if="sortDir === 'asc'" class="h-3.5 w-3.5" />
            <ArrowDown v-else class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <!-- Right: Display Controls (Poster Size + A–Z + View Mode) -->
      <div class="flex items-center gap-2 shrink-0">
        <div
          v-if="viewMode === 'shelf'"
          class="inline-flex h-8 items-center gap-2 border border-border bg-bg px-2.5 text-xs rounded-ui"
        >
          <span class="font-mono text-[10px] uppercase text-muted">Size</span>
          <input
            :value="density"
            type="range"
            min="1"
            max="3"
            step="1"
            class="w-16 cursor-pointer accent-accent"
            aria-label="Poster size"
            @input="emit('update:density', Number(($event.target as HTMLInputElement).value) as 1 | 2 | 3)"
          />
        </div>

        <button
          v-if="viewMode !== 'split' && sortBy === 'sort_title'"
          type="button"
          :aria-pressed="showScrubber"
          :title="showScrubber ? 'Hide A–Z index scrubber' : 'Show A–Z index scrubber'"
          aria-label="Toggle A–Z index scrubber"
          class="inline-flex h-8 items-center border px-2 font-mono text-[11px] font-medium rounded-ui transition-colors cursor-pointer"
          :class="
            showScrubber
              ? 'border-accent/50 bg-accent-soft text-accent'
              : 'border-border bg-bg text-muted hover:text-fg hover:bg-obi'
          "
          @click="emit('update:showScrubber', !showScrubber)"
        >
          A–Z
        </button>

        <div class="inline-flex border border-border bg-bg rounded-ui p-0.5" role="group" aria-label="View mode">
          <button
            type="button"
            title="Poster Grid"
            aria-label="Poster Grid"
            :aria-pressed="viewMode === 'shelf'"
            class="flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="viewMode === 'shelf' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'shelf')"
          >
            <Grid3x3 class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Overview Cards"
            aria-label="Overview Cards"
            :aria-pressed="viewMode === 'overview'"
            class="flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="viewMode === 'overview' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'overview')"
          >
            <LayoutList class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Ledger Table"
            aria-label="Ledger Table"
            :aria-pressed="viewMode === 'ledger'"
            class="flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="viewMode === 'ledger' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'ledger')"
          >
            <Table2 class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Compact List"
            aria-label="Compact List"
            :aria-pressed="viewMode === 'compact'"
            class="flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="viewMode === 'compact' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'compact')"
          >
            <List class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Split Studio"
            aria-label="Split Studio"
            :aria-pressed="viewMode === 'split'"
            class="hidden lg:flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="viewMode === 'split' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'split')"
          >
            <Columns2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <!-- Collapsible Secondary Filters Drawer -->
    <div v-if="secondaryOpen" class="rounded-xl border border-border bg-card p-3.5 shadow-xs">
      <div class="grid gap-3 sm:grid-cols-2 md:grid-cols-4 lg:grid-cols-6">
        <div class="space-y-1">
          <label class="block micro-label">Quality Profile</label>
          <select
            :value="filterProfileId"
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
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
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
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
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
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
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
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
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            @change="emit('update:filterGenreId', ($event.target as HTMLSelectElement).value)"
          >
            <option value="">All Genres</option>
            <option v-for="g in genres" :key="String(g.id)" :value="String(g.id)">
              {{ g.name }}
            </option>
          </select>
        </div>

        <div v-if="(people && people.length > 0) || Boolean(filterPersonId)" class="space-y-1">
          <label class="block micro-label">Cast &amp; Crew</label>
          <select
            :value="filterPersonId ?? ''"
            aria-label="Filter by person"
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            @change="emit('update:filterPersonId', ($event.target as HTMLSelectElement).value)"
          >
            <option value="">All People</option>
            <option v-for="p in people ?? []" :key="String(p.id)" :value="String(p.id)">
              {{ p.name }} ({{ p.media_count }})
            </option>
          </select>
        </div>

        <div class="space-y-1">
          <label class="block micro-label">Tag</label>
          <select
            :value="filterTagId"
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            @change="emit('update:filterTagId', ($event.target as HTMLSelectElement).value)"
          >
            <option value="">All Tags</option>
            <option v-for="t in tags" :key="String(t.id)" :value="String(t.id)">
              {{ t.name }}
            </option>
          </select>
        </div>

        <div v-if="showStatusFilter" class="space-y-1">
          <label class="block micro-label">Status</label>
          <select
            :value="filterStatus"
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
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
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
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
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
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
            aria-label="Filter by versions"
            class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            @change="emit('update:filterVersions', ($event.target as HTMLSelectElement).value as LibraryVersionsFilter)"
          >
            <option value="">Any</option>
            <option value="multi">Has Versions (2+)</option>
            <option value="single">Single Version</option>
          </select>
        </div>
      </div>

      <div class="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2.5">
        <div class="flex flex-wrap items-center gap-2">
          <input
            :value="filterYearMin"
            type="number"
            aria-label="Minimum release year"
            placeholder="Year min"
            class="field w-28 font-mono tabular-nums text-base sm:text-xs"
            @input="emit('update:filterYearMin', ($event.target as HTMLInputElement).value)"
          />
          <span class="text-xs text-muted" aria-hidden="true">–</span>
          <input
            :value="filterYearMax"
            type="number"
            aria-label="Maximum release year"
            placeholder="Year max"
            class="field w-28 font-mono tabular-nums text-base sm:text-xs"
            @input="emit('update:filterYearMax', ($event.target as HTMLInputElement).value)"
          />
          <span v-if="yearRangeInvalid" role="alert" class="text-xs text-err">
            Min year must be ≤ max year.
          </span>
        </div>
        <button
          v-if="hasAnyFilter"
          type="button"
          class="inline-flex h-8 items-center gap-1.5 text-xs text-muted hover:text-fg cursor-pointer"
          @click="emit('resetFilters')"
        >
          <RotateCcw class="h-3.5 w-3.5" />
          Reset Filters
        </button>
      </div>
    </div>

    <!-- Optional inline banners (SSE scan progress, bulk search, letter filter) -->
    <div v-if="activeLibraryScan || scanNotice || activeBulkSearch || bulkSearchNotice || startsWith" class="space-y-2">
      <div
        v-if="activeLibraryScan"
        role="status"
        class="space-y-1.5 border border-accent/40 bg-accent-soft px-3 py-2 text-xs rounded-ui"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="inline-flex items-center gap-1.5 font-medium text-accent">
            <Loader2 class="h-3.5 w-3.5 animate-spin shrink-0" />
            <span>{{ activeLibraryScan.message || 'Scanning library…' }}</span>
          </span>
          <span
            v-if="activeLibraryScan.total > 0"
            class="font-mono text-[11px] tabular-nums text-fg"
          >
            {{ activeLibraryScan.current }} / {{ activeLibraryScan.total }}
          </span>
        </div>
        <div
          v-if="activeLibraryScan.total > 0"
          class="h-1 w-full overflow-hidden bg-bg rounded-[1px]"
        >
          <div
            class="h-full bg-accent transition-all duration-150"
            :style="{
              width: `${Math.min(100, Math.round((activeLibraryScan.current / activeLibraryScan.total) * 100))}%`,
            }"
          />
        </div>
      </div>
      <div
        v-else-if="scanNotice"
        role="status"
        class="border border-ok/40 bg-ok-soft px-3 py-2 text-xs text-ok rounded-ui"
      >
        {{ scanNotice }}
      </div>
      <div
        v-if="activeBulkSearch"
        role="status"
        class="space-y-1.5 border border-accent/40 bg-accent-soft px-3 py-2 text-xs rounded-ui"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="inline-flex items-center gap-1.5 font-medium text-accent">
            <Loader2 class="h-3.5 w-3.5 animate-spin shrink-0" />
            <span>{{ activeBulkSearch.message || 'Searching indexers in background…' }}</span>
          </span>
          <span
            v-if="activeBulkSearch.total > 0"
            class="font-mono text-[11px] tabular-nums text-fg"
          >
            {{ activeBulkSearch.current }} / {{ activeBulkSearch.total }}
          </span>
        </div>
        <div
          v-if="activeBulkSearch.total > 0"
          class="h-1 w-full overflow-hidden bg-bg rounded-[1px]"
        >
          <div
            class="h-full bg-accent transition-all duration-150"
            :style="{
              width: `${Math.min(100, Math.round((activeBulkSearch.current / activeBulkSearch.total) * 100))}%`,
            }"
          />
        </div>
      </div>
      <div
        v-else-if="bulkSearchNotice"
        role="status"
        class="border border-ok/40 bg-ok-soft px-3 py-2 text-xs text-ok rounded-ui"
      >
        {{ bulkSearchNotice }}
      </div>
      <div v-if="startsWith" class="flex items-center gap-2 text-xs">
        <span class="inline-flex items-center gap-1.5 border border-accent/40 bg-accent-soft px-2 py-0.5 font-mono text-[11px] text-accent rounded-chip">
          <span>Starts with: {{ startsWith }}</span>
          <button
            type="button"
            class="hover:text-fg cursor-pointer"
            aria-label="Clear letter filter"
            @click="emit('update:startsWith', null)"
          >
            <X class="h-3 w-3" />
          </button>
        </span>
      </div>
    </div>
  </section>

  <!-- Mobile 2-Row Bar + Bottom Sheets (< md) -->
  <LibraryMobileBar
    class="md:hidden"
    v-bind="props"
    @update:quick-status="emit('update:quickStatus', $event)"
    @update:filter-versions="emit('update:filterVersions', $event)"
    @update:filter-label="emit('update:filterLabel', $event)"
    @update:search-text="emit('update:searchText', $event)"
    @update:sort-by="emit('update:sortBy', $event)"
    @update:sort-dir="emit('update:sortDir', $event)"
    @update:density="emit('update:density', $event)"
    @update:show-scrubber="emit('update:showScrubber', $event)"
    @update:filter-profile-id="emit('update:filterProfileId', $event)"
    @update:filter-resolution="emit('update:filterResolution', $event)"
    @update:filter-hdr="emit('update:filterHdr', $event)"
    @update:filter-content-rating="emit('update:filterContentRating', $event)"
    @update:filter-genre-id="emit('update:filterGenreId', $event)"
    @update:filter-person-id="emit('update:filterPersonId', $event)"
    @update:filter-tag-id="emit('update:filterTagId', $event)"
    @update:filter-status="emit('update:filterStatus', $event)"
    @update:filter-media-type="emit('update:filterMediaType', $event)"
    @update:filter-year-min="emit('update:filterYearMin', $event)"
    @update:filter-year-max="emit('update:filterYearMax', $event)"
    @update:starts-with="emit('update:startsWith', $event)"
    @set-view-mode="emit('setViewMode', $event)"
    @toggle-select-mode="emit('toggleSelectMode')"
    @trigger-scan="emit('triggerScan')"
    @open-add="emit('openAdd')"
    @reset-filters="emit('resetFilters')"
  />
</template>

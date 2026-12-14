<script setup lang="ts">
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
  Table2,
  X,
} from 'lucide-vue-next';
import CommandBar from '@/components/primitives/CommandBar.vue';
import type { CommandMetric } from '@/components/primitives/types';
import type { BrowseFacetsResponse } from '@/api/libraries';
import type { GenreResponse, MediaType } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import type { TagResponse } from '@/api/tags';
import type {
  LibraryQuickStatus,
  LibrarySortBy,
  LibraryViewMode,
} from '@/lib/libraryCard';
import { qualityProfileOptionLabel } from '@/lib/quality';
import type { TrackedJob } from '@/stores/jobs';

defineProps<{
  metrics: CommandMetric[];
  secondaryFilterCount: number;
  hasAnyFilter: boolean;
  quickStatus: LibraryQuickStatus;
  searchText: string;
  sortBy: LibrarySortBy;
  sortDir: 'asc' | 'desc';
  viewMode: LibraryViewMode;
  density: 1 | 2 | 3;
  showScrubber: boolean;
  filterProfileId: string;
  filterResolution: string;
  filterHdr: string;
  filterGenreId: string;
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
  tags: TagResponse[];
  canManage: boolean;
  libraryId: string | null;
  scanning: boolean;
  activeLibraryScan: TrackedJob | null;
  scanNotice: string;
  selectMode: boolean;
  selectedCount: number;
  loadedCount: number;
}>();

const emit = defineEmits<{
  'update:quickStatus': [value: LibraryQuickStatus];
  'update:searchText': [value: string];
  'update:sortBy': [value: LibrarySortBy];
  'update:sortDir': [value: 'asc' | 'desc'];
  'update:density': [value: 1 | 2 | 3];
  'update:showScrubber': [value: boolean];
  'update:filterProfileId': [value: string];
  'update:filterResolution': [value: string];
  'update:filterHdr': [value: string];
  'update:filterGenreId': [value: string];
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
  selectAllLoaded: [];
  openMassEdit: [];
  clearSelection: [];
}>();
</script>

<template>
  <CommandBar
    :metrics="metrics"
    :secondary-filter-count="secondaryFilterCount"
    show-secondary-toggle
  >
    <template #filters>
      <div class="flex flex-wrap items-center gap-1">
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
          class="h-8 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
          :class="
            quickStatus === tab.id
              ? 'border-accent bg-accent text-accent-fg'
              : 'border-border bg-card text-muted hover:text-fg hover:bg-obi'
          "
          @click="emit('update:quickStatus', tab.id)"
        >
          {{ tab.label }}
        </button>
      </div>
    </template>

    <template #actions>
      <!-- Instant Search -->
      <div class="relative w-full sm:w-48">
        <Search class="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
        <input
          :value="searchText"
          type="search"
          placeholder="Filter titles..."
          class="h-10 sm:h-8 w-full border border-border bg-card pl-8 pr-2.5 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none"
          @input="emit('update:searchText', ($event.target as HTMLInputElement).value)"
        />
      </div>

      <!-- Sort -->
      <div class="flex items-center">
        <select
          :value="sortBy"
          aria-label="Sort by"
          class="h-10 sm:h-8 border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-l-ui"
          @change="emit('update:sortBy', ($event.target as HTMLSelectElement).value as LibrarySortBy)"
        >
          <option value="sort_title">Title</option>
          <option value="year">Year</option>
          <option value="added">Added</option>
          <option value="size">Size</option>
        </select>
        <button
          type="button"
          :aria-label="sortDir === 'asc' ? 'Ascending' : 'Descending'"
          class="flex h-10 w-9 sm:h-8 sm:w-8 items-center justify-center border border-l-0 border-border bg-card text-muted hover:text-fg rounded-r-ui cursor-pointer"
          @click="emit('update:sortDir', sortDir === 'asc' ? 'desc' : 'asc')"
        >
          <ArrowUp v-if="sortDir === 'asc'" class="h-3.5 w-3.5" />
          <ArrowDown v-else class="h-3.5 w-3.5" />
        </button>
      </div>

      <!-- Poster Size Slider -->
      <div
        v-if="viewMode === 'shelf'"
        class="inline-flex h-10 sm:h-8 items-center gap-2 border border-border bg-card px-2.5 text-xs rounded-ui"
      >
        <span class="font-mono text-[10px] uppercase text-muted">Size</span>
        <input
          :value="density"
          type="range"
          min="1"
          max="3"
          step="1"
          class="w-16 sm:w-20 cursor-pointer accent-accent"
          aria-label="Poster size"
          @input="emit('update:density', Number(($event.target as HTMLInputElement).value) as 1 | 2 | 3)"
        />
      </div>

      <!-- View Mode Switcher -->
      <div class="inline-flex border border-border bg-card rounded-ui overflow-hidden" role="group" aria-label="View mode">
        <button
          type="button"
          title="Poster Grid"
          aria-label="Poster Grid"
          :aria-pressed="viewMode === 'shelf'"
          class="flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center cursor-pointer"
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
          class="flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center border-l border-border cursor-pointer"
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
          class="flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center border-l border-border cursor-pointer"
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
          class="flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center border-l border-border cursor-pointer"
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
          class="hidden lg:flex h-8 w-8 items-center justify-center border-l border-border cursor-pointer"
          :class="viewMode === 'split' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
          @click="emit('setViewMode', 'split')"
        >
          <Columns2 class="h-3.5 w-3.5" />
        </button>
      </div>

      <!-- RBAC-gated Actions -->
      <template v-if="canManage">
        <button
          type="button"
          class="inline-flex h-10 sm:h-8 items-center gap-1.5 border px-2.5 text-xs font-medium rounded-ui cursor-pointer"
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
          class="inline-flex h-10 sm:h-8 items-center gap-1.5 border border-border bg-card px-2.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50"
          @click="emit('triggerScan')"
        >
          <RefreshCw class="h-3.5 w-3.5" :class="scanning || activeLibraryScan ? 'animate-spin' : ''" />
          Scan
        </button>
        <button
          type="button"
          class="inline-flex h-10 sm:h-8 items-center gap-1.5 bg-accent px-3 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer"
          @click="emit('openAdd')"
        >
          <Plus class="h-3.5 w-3.5" />
          Add Title
        </button>
      </template>
    </template>

    <!-- Collapsible Secondary Filters -->
    <template #secondary>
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
          <label class="block micro-label">A–Z Scrubber</label>
          <button
            type="button"
            class="h-10 sm:h-8 w-full border px-2.5 font-mono text-xs uppercase rounded-ui cursor-pointer"
            :class="
              showScrubber
                ? 'border-border-strong bg-obi text-fg'
                : 'border-border bg-bg text-muted'
            "
            @click="emit('update:showScrubber', !showScrubber)"
          >
            {{ showScrubber ? 'Scrubber: On' : 'Scrubber: Off' }}
          </button>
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
    </template>

    <template #banner>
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
      <div
        v-if="selectMode"
        class="flex flex-wrap items-center justify-between gap-2 border border-accent/50 bg-accent-soft px-3 py-2 text-xs rounded-ui"
      >
        <span class="font-mono font-semibold text-accent tabular-nums">
          {{ selectedCount }} selected
        </span>
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="h-8 border border-border bg-card px-2.5 text-xs text-fg rounded-ui cursor-pointer"
            @click="emit('selectAllLoaded')"
          >
            Select Loaded ({{ loadedCount }})
          </button>
          <button
            type="button"
            :disabled="selectedCount === 0"
            class="h-8 bg-accent px-3 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50"
            @click="emit('openMassEdit')"
          >
            Mass Edit
          </button>
          <button
            type="button"
            class="h-8 border border-border bg-card px-2.5 text-xs text-muted hover:text-fg rounded-ui cursor-pointer"
            @click="emit('clearSelection')"
          >
            Done
          </button>
        </div>
      </div>
    </template>
  </CommandBar>
</template>

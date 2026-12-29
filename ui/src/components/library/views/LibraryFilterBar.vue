<script setup lang="ts">
/**
 * Responsive Library command bar coordinating desktop filters/sort/view controls and `LibraryMobileBar`.
 *
 * Accepts the shared reactive `LibraryFiltersController` and `LibraryFilterOptions` objects directly
 * from `LibraryView.vue` instead of prop-drilling 40 individual filter props and 25 update emits.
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
  Search,
  SlidersHorizontal,
  Table2,
  X,
} from 'lucide-vue-next';
import { type CommandMetric, toneColorVar } from '@/components/primitives/types';
import LibraryMobileBar from './LibraryMobileBar.vue';
import LibrarySecondaryFilters from './LibrarySecondaryFilters.vue';
import type {
  LibraryFilterOptions,
  LibraryFiltersController,
} from '@/composables/useLibraryFilters';
import type { LibrarySortBy, LibraryViewMode } from '@/lib/libraryCard';
import type { TrackedJob } from '@/stores/jobs';

const props = defineProps<{
  filters: LibraryFiltersController;
  options: LibraryFilterOptions;
  metrics: CommandMetric[];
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
  setViewMode: [mode: LibraryViewMode];
  toggleSelectMode: [];
  triggerScan: [];
  openAdd: [];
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
              filters.quickStatus === tab.id
                ? 'bg-accent text-accent-fg shadow-2xs'
                : 'text-muted hover:text-fg hover:bg-obi/60'
            "
            @click="filters.quickStatus = tab.id"
          >
            {{ tab.label }}
          </button>
        </div>

        <button
          type="button"
          :aria-pressed="filters.filterVersions === 'multi'"
          class="h-8 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
          :class="
            filters.filterVersions === 'multi'
              ? 'border-accent bg-accent-soft text-accent'
              : 'border-border bg-card text-muted hover:text-fg hover:bg-obi'
          "
          @click="filters.filterVersions = filters.filterVersions === 'multi' ? '' : 'multi'"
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
            :value="filters.searchText"
            type="search"
            aria-label="Filter library titles"
            placeholder="Filter titles..."
            class="h-8 w-full border border-border bg-bg pl-8 pr-2.5 text-base lg:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
            @input="filters.searchText = ($event.target as HTMLInputElement).value"
          />
        </div>

        <button
          type="button"
          class="inline-flex h-8 items-center gap-1.5 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
          :class="
            secondaryOpen || filters.secondaryFilterCount > 0
              ? 'border-accent/50 bg-accent-soft text-accent'
              : 'border-border bg-bg text-muted hover:text-fg hover:bg-obi'
          "
          :aria-expanded="secondaryOpen"
          @click="secondaryOpen = !secondaryOpen"
        >
          <SlidersHorizontal class="h-3.5 w-3.5 shrink-0" />
          <span>Filters</span>
          <span
            v-if="filters.secondaryFilterCount > 0"
            class="bg-accent px-1.5 py-0.2 font-mono text-[10px] font-semibold tabular-nums text-accent-fg rounded-chip"
          >
            {{ filters.secondaryFilterCount }}
          </span>
        </button>

        <div class="flex items-center">
          <select
            :value="filters.sortBy"
            aria-label="Sort by"
            class="h-8 border border-border bg-bg px-2 text-base lg:text-xs text-fg rounded-l-ui"
            @change="filters.sortBy = ($event.target as HTMLSelectElement).value as LibrarySortBy"
          >
            <option value="sort_title">Title</option>
            <option value="year">Year</option>
            <option value="rating">Rating</option>
            <option value="added">Added</option>
            <option value="size">Size</option>
          </select>
          <button
            type="button"
            :aria-label="filters.sortDir === 'asc' ? 'Ascending' : 'Descending'"
            class="flex h-8 w-8 items-center justify-center border border-l-0 border-border bg-bg text-muted hover:text-fg rounded-r-ui cursor-pointer"
            @click="filters.sortDir = filters.sortDir === 'asc' ? 'desc' : 'asc'"
          >
            <ArrowUp v-if="filters.sortDir === 'asc'" class="h-3.5 w-3.5" />
            <ArrowDown v-else class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <!-- Right: Display Controls (Poster Size + A–Z + View Mode) -->
      <div class="flex items-center gap-2 shrink-0">
        <div
          v-if="filters.viewMode === 'shelf'"
          class="inline-flex h-8 items-center gap-2 border border-border bg-bg px-2.5 text-xs rounded-ui"
        >
          <span class="font-mono text-[10px] uppercase text-muted">Size</span>
          <input
            :value="filters.density"
            type="range"
            min="1"
            max="3"
            step="1"
            class="w-16 cursor-pointer accent-accent"
            aria-label="Poster size"
            @input="filters.density = Number(($event.target as HTMLInputElement).value) as 1 | 2 | 3"
          />
        </div>

        <button
          v-if="filters.viewMode !== 'split' && filters.sortBy === 'sort_title'"
          type="button"
          :aria-pressed="filters.showScrubber"
          :title="filters.showScrubber ? 'Hide A–Z index scrubber' : 'Show A–Z index scrubber'"
          aria-label="Toggle A–Z index scrubber"
          class="inline-flex h-8 items-center border px-2 font-mono text-[11px] font-medium rounded-ui transition-colors cursor-pointer"
          :class="
            filters.showScrubber
              ? 'border-accent/50 bg-accent-soft text-accent'
              : 'border-border bg-bg text-muted hover:text-fg hover:bg-obi'
          "
          @click="filters.showScrubber = !filters.showScrubber"
        >
          A–Z
        </button>

        <div class="inline-flex border border-border bg-bg rounded-ui p-0.5" role="group" aria-label="View mode">
          <button
            type="button"
            title="Poster Grid"
            aria-label="Poster Grid"
            :aria-pressed="filters.viewMode === 'shelf'"
            class="flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="filters.viewMode === 'shelf' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'shelf')"
          >
            <Grid3x3 class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Overview Cards"
            aria-label="Overview Cards"
            :aria-pressed="filters.viewMode === 'overview'"
            class="flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="filters.viewMode === 'overview' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'overview')"
          >
            <LayoutList class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Ledger Table"
            aria-label="Ledger Table"
            :aria-pressed="filters.viewMode === 'ledger'"
            class="flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="filters.viewMode === 'ledger' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'ledger')"
          >
            <Table2 class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Compact List"
            aria-label="Compact List"
            :aria-pressed="filters.viewMode === 'compact'"
            class="flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="filters.viewMode === 'compact' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'compact')"
          >
            <List class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Split Studio"
            aria-label="Split Studio"
            :aria-pressed="filters.viewMode === 'split'"
            class="hidden lg:flex h-7 w-7 items-center justify-center rounded-[3px] cursor-pointer transition-colors"
            :class="filters.viewMode === 'split' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="emit('setViewMode', 'split')"
          >
            <Columns2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <!-- Collapsible Secondary Filters Drawer -->
    <div v-if="secondaryOpen" class="rounded-xl border border-border bg-card p-3.5 shadow-xs">
      <LibrarySecondaryFilters layout="desktop" :filters="filters" :options="options" />
    </div>

    <!-- Optional inline banners (SSE scan progress, bulk search, letter filter) -->
    <div
      v-if="
        activeLibraryScan ||
        scanNotice ||
        activeBulkSearch ||
        bulkSearchNotice ||
        filters.startsWith
      "
      class="space-y-2"
    >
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
      <div v-if="filters.startsWith" class="flex items-center gap-2 text-xs">
        <span class="inline-flex items-center gap-1.5 border border-accent/40 bg-accent-soft px-2 py-0.5 font-mono text-[11px] text-accent rounded-chip">
          <span>Starts with: {{ filters.startsWith }}</span>
          <button
            type="button"
            class="hover:text-fg cursor-pointer"
            aria-label="Clear letter filter"
            @click="filters.startsWith = null"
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
    @set-view-mode="emit('setViewMode', $event)"
    @toggle-select-mode="emit('toggleSelectMode')"
    @trigger-scan="emit('triggerScan')"
    @open-add="emit('openAdd')"
  />
</template>

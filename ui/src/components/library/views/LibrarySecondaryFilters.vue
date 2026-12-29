<script setup lang="ts">
/**
 * Shared secondary filter grid (quality profile, resolution, HDR, content rating, genre,
 * cast & crew, tag, status, media type, version label, versions, and release year range).
 *
 * Accepts the reactive `LibraryFiltersController` and `LibraryFilterOptions` bundle directly
 * from `LibraryFilterBar.vue` (desktop drawer) and `LibraryMobileBar.vue` (mobile bottom sheet)
 * without prop-drilling individual scalar filter props and emits.
 */
import { computed } from 'vue';
import { RotateCcw } from 'lucide-vue-next';
import type { MediaType } from '@/api/media';
import type {
  LibraryFilterOptions,
  LibraryFiltersController,
  LibraryVersionsFilter,
} from '@/composables/useLibraryFilters';
import { qualityProfileOptionLabel } from '@/lib/quality';

const props = withDefaults(
  defineProps<{
    layout?: 'desktop' | 'mobile';
    filters: LibraryFiltersController;
    options: LibraryFilterOptions;
  }>(),
  {
    layout: 'desktop',
  },
);

const selectClass = computed(() =>
  props.layout === 'mobile'
    ? 'h-10 w-full border border-border bg-card px-2 text-base text-fg rounded-ui'
    : 'h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base lg:text-xs text-fg rounded-ui',
);

const gridClass = computed(() =>
  props.layout === 'mobile'
    ? 'grid grid-cols-2 gap-3'
    : 'grid gap-3 sm:grid-cols-2 md:grid-cols-4 lg:grid-cols-6',
);
</script>

<template>
  <div :class="layout === 'mobile' ? 'space-y-4' : ''">
    <div :class="gridClass">
      <div class="space-y-1">
        <label class="block micro-label">Quality Profile</label>
        <select
          aria-label="Filter by quality profile"
          :value="filters.filterProfileId"
          :class="selectClass"
          @change="filters.filterProfileId = ($event.target as HTMLSelectElement).value"
        >
          <option value="">All Profiles</option>
          <option v-for="p in options.profiles" :key="String(p.id)" :value="String(p.id)">
            {{ qualityProfileOptionLabel(p) }}
          </option>
        </select>
      </div>

      <div class="space-y-1">
        <label class="block micro-label">Resolution</label>
        <select
          aria-label="Filter by resolution"
          :value="filters.filterResolution"
          :class="selectClass"
          @change="filters.filterResolution = ($event.target as HTMLSelectElement).value"
        >
          <option value="">Any</option>
          <option v-for="b in options.facets?.resolutions ?? []" :key="b.value" :value="b.value">
            {{ b.value }} ({{ b.count }})
          </option>
        </select>
      </div>

      <div class="space-y-1">
        <label class="block micro-label">HDR</label>
        <select
          aria-label="Filter by HDR format"
          :value="filters.filterHdr"
          :class="selectClass"
          @change="filters.filterHdr = ($event.target as HTMLSelectElement).value"
        >
          <option value="">Any</option>
          <option v-for="b in options.facets?.hdr_formats ?? []" :key="b.value" :value="b.value">
            {{ b.value }} ({{ b.count }})
          </option>
        </select>
      </div>

      <div class="space-y-1">
        <label class="block micro-label">Content Rating</label>
        <select
          :value="filters.filterContentRating"
          aria-label="Filter by content rating"
          :class="selectClass"
          @change="filters.filterContentRating = ($event.target as HTMLSelectElement).value"
        >
          <option value="">Any Rating</option>
          <option
            v-if="
              filters.filterContentRating &&
              !(options.facets?.content_ratings ?? []).some(
                (b) => b.value.toLowerCase() === filters.filterContentRating.toLowerCase(),
              )
            "
            :value="filters.filterContentRating"
          >
            {{ filters.filterContentRating }}
          </option>
          <option v-for="b in options.facets?.content_ratings ?? []" :key="b.value" :value="b.value">
            {{ b.value }} ({{ b.count }})
          </option>
        </select>
      </div>

      <div class="space-y-1">
        <label class="block micro-label">Genre</label>
        <select
          aria-label="Filter by genre"
          :value="filters.filterGenreId"
          :class="selectClass"
          @change="filters.filterGenreId = ($event.target as HTMLSelectElement).value"
        >
          <option value="">All Genres</option>
          <option v-for="g in options.genres" :key="String(g.id)" :value="String(g.id)">
            {{ g.name }}
          </option>
        </select>
      </div>

      <div v-if="options.people.length > 0 || Boolean(filters.filterPersonId)" class="space-y-1">
        <label class="block micro-label">Cast &amp; Crew</label>
        <select
          :value="filters.filterPersonId"
          aria-label="Filter by person"
          :class="selectClass"
          @change="filters.filterPersonId = ($event.target as HTMLSelectElement).value"
        >
          <option value="">All People</option>
          <option v-for="p in options.people" :key="String(p.id)" :value="String(p.id)">
            {{ p.name }} ({{ p.media_count }})
          </option>
        </select>
      </div>

      <div class="space-y-1">
        <label class="block micro-label">Tag</label>
        <select
          aria-label="Filter by tag"
          :value="filters.filterTagId"
          :class="selectClass"
          @change="filters.filterTagId = ($event.target as HTMLSelectElement).value"
        >
          <option value="">All Tags</option>
          <option v-for="t in options.tags" :key="String(t.id)" :value="String(t.id)">
            {{ t.name }}
          </option>
        </select>
      </div>

      <div v-if="options.showStatusFilter" class="space-y-1">
        <label class="block micro-label">Status</label>
        <select
          aria-label="Filter by status"
          :value="filters.filterStatus"
          :class="selectClass"
          @change="filters.filterStatus = ($event.target as HTMLSelectElement).value"
        >
          <option value="">Any Status</option>
          <option v-for="b in options.facets?.statuses ?? []" :key="b.value" :value="b.value">
            {{ b.value }} ({{ b.count }})
          </option>
        </select>
      </div>

      <div v-if="options.showMediaTypeFilter" class="space-y-1">
        <label class="block micro-label">Media Type</label>
        <select
          aria-label="Filter by media type"
          :value="filters.filterMediaType"
          :class="selectClass"
          @change="
            filters.filterMediaType = ($event.target as HTMLSelectElement).value as '' | MediaType
          "
        >
          <option value="">All Types</option>
          <option v-for="b in options.facets?.media_types ?? []" :key="b.value" :value="b.value">
            {{ b.value.toUpperCase() }} ({{ b.count }})
          </option>
        </select>
      </div>

      <div class="space-y-1">
        <label class="block micro-label">Version Label</label>
        <select
          :value="filters.filterLabel"
          aria-label="Filter by version label"
          :class="selectClass"
          @change="filters.filterLabel = ($event.target as HTMLSelectElement).value"
        >
          <option value="">All Versions</option>
          <option
            v-if="
              filters.filterLabel &&
              !(options.facets?.labels ?? []).some(
                (b) => b.value.toLowerCase() === filters.filterLabel.toLowerCase(),
              )
            "
            :value="filters.filterLabel"
          >
            {{ filters.filterLabel }}
          </option>
          <option v-for="b in options.facets?.labels ?? []" :key="b.value" :value="b.value">
            {{ b.value }} ({{ b.count }})
          </option>
        </select>
      </div>

      <div class="space-y-1">
        <label class="block micro-label">Versions</label>
        <select
          :value="filters.filterVersions"
          aria-label="Filter by versions"
          :class="selectClass"
          @change="
            filters.filterVersions = ($event.target as HTMLSelectElement)
              .value as LibraryVersionsFilter
          "
        >
          <option value="">Any</option>
          <option value="multi">Has Versions (2+)</option>
          <option value="single">Single Version</option>
        </select>
      </div>
    </div>

    <!-- Year Range -->
    <div v-if="layout === 'mobile'" class="space-y-1.5">
      <label class="block micro-label">Release Year</label>
      <div class="flex items-center gap-2">
        <input
          :value="filters.filterYearMin"
          type="number"
          aria-label="Minimum release year"
          placeholder="Min year"
          class="field flex-1 font-mono tabular-nums text-base"
          @input="filters.filterYearMin = ($event.target as HTMLInputElement).value"
        />
        <span class="text-xs text-muted" aria-hidden="true">–</span>
        <input
          :value="filters.filterYearMax"
          type="number"
          aria-label="Maximum release year"
          placeholder="Max year"
          class="field flex-1 font-mono tabular-nums text-base"
          @input="filters.filterYearMax = ($event.target as HTMLInputElement).value"
        />
      </div>
      <p v-if="filters.yearRangeInvalid" role="alert" class="text-xs text-err">
        Min year must be ≤ max year.
      </p>
    </div>

    <div
      v-else
      class="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2.5"
    >
      <div class="flex flex-wrap items-center gap-2">
        <input
          :value="filters.filterYearMin"
          type="number"
          aria-label="Minimum release year"
          placeholder="Year min"
          class="field w-28 font-mono tabular-nums text-base lg:text-xs"
          @input="filters.filterYearMin = ($event.target as HTMLInputElement).value"
        />
        <span class="text-xs text-muted" aria-hidden="true">–</span>
        <input
          :value="filters.filterYearMax"
          type="number"
          aria-label="Maximum release year"
          placeholder="Year max"
          class="field w-28 font-mono tabular-nums text-base lg:text-xs"
          @input="filters.filterYearMax = ($event.target as HTMLInputElement).value"
        />
        <span v-if="filters.yearRangeInvalid" role="alert" class="text-xs text-err">
          Min year must be ≤ max year.
        </span>
      </div>
      <button
        v-if="filters.hasAnyFilter"
        type="button"
        class="inline-flex h-8 items-center gap-1.5 text-xs text-muted hover:text-fg cursor-pointer"
        @click="filters.resetFilters()"
      >
        <RotateCcw class="h-3.5 w-3.5" />
        Reset Filters
      </button>
    </div>
  </div>
</template>

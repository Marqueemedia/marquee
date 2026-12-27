<script setup lang="ts">
/**
 * Shared secondary filter grid (quality profile, resolution, HDR, content rating, genre,
 * cast & crew, tag, status, media type, version label, versions, and release year range).
 *
 * Used by both `LibraryFilterBar.vue` (desktop drawer) and `LibraryMobileBar.vue` (mobile
 * bottom sheet) so filter controls and fallback options stay in strict parity across viewports.
 */
import { computed } from 'vue';
import { RotateCcw } from 'lucide-vue-next';
import type { BrowseFacetsResponse } from '@/api/libraries';
import type { GenreResponse, MediaType } from '@/api/media';
import type { LocalPersonSummaryResponse } from '@/api/people';
import type { QualityProfileResponse } from '@/api/quality';
import type { TagResponse } from '@/api/tags';
import type { LibraryVersionsFilter } from '@/composables/useLibraryFilters';
import { qualityProfileOptionLabel } from '@/lib/quality';

const props = withDefaults(
  defineProps<{
    layout?: 'desktop' | 'mobile';
    filterProfileId: string;
    filterResolution: string;
    filterHdr: string;
    filterContentRating?: string;
    filterGenreId: string;
    filterPersonId?: string;
    filterTagId: string;
    filterStatus: string;
    filterMediaType: '' | MediaType;
    filterLabel?: string;
    filterVersions?: LibraryVersionsFilter;
    filterYearMin: string;
    filterYearMax: string;
    yearRangeInvalid: boolean;
    hasAnyFilter: boolean;
    showStatusFilter?: boolean;
    showMediaTypeFilter?: boolean;
    profiles: QualityProfileResponse[];
    genres: GenreResponse[];
    people?: LocalPersonSummaryResponse[];
    tags: TagResponse[];
    facets: BrowseFacetsResponse | null;
  }>(),
  {
    layout: 'desktop',
  },
);

const emit = defineEmits<{
  'update:filterProfileId': [value: string];
  'update:filterResolution': [value: string];
  'update:filterHdr': [value: string];
  'update:filterContentRating': [value: string];
  'update:filterGenreId': [value: string];
  'update:filterPersonId': [value: string];
  'update:filterTagId': [value: string];
  'update:filterStatus': [value: string];
  'update:filterMediaType': [value: '' | MediaType];
  'update:filterLabel': [value: string];
  'update:filterVersions': [value: LibraryVersionsFilter];
  'update:filterYearMin': [value: string];
  'update:filterYearMax': [value: string];
  resetFilters: [];
}>();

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
          aria-label="Filter by quality profile" :value="filterProfileId"
          :class="selectClass"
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
          aria-label="Filter by resolution" :value="filterResolution"
          :class="selectClass"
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
          aria-label="Filter by HDR format" :value="filterHdr"
          :class="selectClass"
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
          :class="selectClass"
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
          aria-label="Filter by genre" :value="filterGenreId"
          :class="selectClass"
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
          :class="selectClass"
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
          aria-label="Filter by tag" :value="filterTagId"
          :class="selectClass"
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
          aria-label="Filter by status" :value="filterStatus"
          :class="selectClass"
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
          aria-label="Filter by media type" :value="filterMediaType"
          :class="selectClass"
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
          :class="selectClass"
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
          :class="selectClass"
          @change="emit('update:filterVersions', ($event.target as HTMLSelectElement).value as LibraryVersionsFilter)"
        >
          <option value="">Any</option>
          <option value="multi">Has Versions (2+)</option>
          <option value="single">Single Version</option>
        </select>
      </div>
    </div>

    <!-- Year Range -->
    <div
      v-if="layout === 'mobile'"
      class="space-y-1.5"
    >
      <label class="block micro-label">Release Year</label>
      <div class="flex items-center gap-2">
        <input
          :value="filterYearMin"
          type="number"
          aria-label="Minimum release year"
          placeholder="Min year"
          class="field flex-1 font-mono tabular-nums text-base"
          @input="emit('update:filterYearMin', ($event.target as HTMLInputElement).value)"
        />
        <span class="text-xs text-muted" aria-hidden="true">–</span>
        <input
          :value="filterYearMax"
          type="number"
          aria-label="Maximum release year"
          placeholder="Max year"
          class="field flex-1 font-mono tabular-nums text-base"
          @input="emit('update:filterYearMax', ($event.target as HTMLInputElement).value)"
        />
      </div>
      <p v-if="yearRangeInvalid" role="alert" class="text-xs text-err">
        Min year must be ≤ max year.
      </p>
    </div>

    <div
      v-else
      class="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2.5"
    >
      <div class="flex flex-wrap items-center gap-2">
        <input
          :value="filterYearMin"
          type="number"
          aria-label="Minimum release year"
          placeholder="Year min"
          class="field w-28 font-mono tabular-nums text-base lg:text-xs"
          @input="emit('update:filterYearMin', ($event.target as HTMLInputElement).value)"
        />
        <span class="text-xs text-muted" aria-hidden="true">–</span>
        <input
          :value="filterYearMax"
          type="number"
          aria-label="Maximum release year"
          placeholder="Year max"
          class="field w-28 font-mono tabular-nums text-base lg:text-xs"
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
</template>

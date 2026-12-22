<script setup lang="ts">
/**
 * Search result list for `AddMediaModal.vue`.
 *
 * Renders clickable TheTVDB/TMDB lookup hits with poster thumbnail, year, type badge, and
 * overview snippet, emitting `select` when the user chooses a catalog match.
 */
import { Check, Film, Tv } from 'lucide-vue-next';
import type { MediaLookupResult } from '@/api/media';

defineProps<{
  results: MediaLookupResult[];
}>();

const emit = defineEmits<{
  select: [hit: MediaLookupResult];
}>();
</script>

<template>
  <div class="max-h-80 divide-y divide-border overflow-y-auto border border-border rounded-ui">
    <button
      v-for="hit in results"
      :key="`${hit.media_type}:${hit.tvdb_id ?? ''}:${hit.tmdb_id ?? ''}:${hit.title}`"
      type="button"
      class="flex w-full items-start gap-3 bg-card p-3 text-left hover:bg-obi cursor-pointer"
      @click="emit('select', hit)"
    >
      <img
        v-if="hit.poster_url"
        :src="hit.poster_url"
        :alt="hit.title"
        loading="lazy"
        decoding="async"
        referrerpolicy="no-referrer"
        class="h-16 w-11 shrink-0 border border-border object-cover rounded-ui"
      />
      <div v-else class="flex h-16 w-11 shrink-0 items-center justify-center border border-border bg-obi text-muted rounded-ui">
        <Film v-if="hit.media_type === 'movie'" class="h-4 w-4" />
        <Tv v-else class="h-4 w-4" />
      </div>
      <div class="min-w-0 flex-1 space-y-1">
        <div class="flex flex-wrap items-center gap-2">
          <span class="truncate text-xs font-semibold text-fg">{{ hit.title }}</span>
          <span v-if="hit.year" class="font-mono text-[11px] text-muted tabular-nums">
            {{ hit.year }}
          </span>
          <span
            v-if="hit.tvdb_id"
            class="border border-border bg-obi px-1.5 py-0.5 font-mono text-[10px] text-muted rounded-chip tabular-nums"
          >
            TVDB #{{ hit.tvdb_id }}
          </span>
          <span
            v-if="hit.tmdb_id"
            class="border border-border bg-obi px-1.5 py-0.5 font-mono text-[10px] text-muted rounded-chip tabular-nums"
          >
            TMDB #{{ hit.tmdb_id }}
          </span>
          <span
            v-if="hit.local_media_item_id"
            class="inline-flex items-center gap-1 border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok rounded-ui"
          >
            <Check class="h-2.5 w-2.5" />
            In Catalog
          </span>
        </div>
        <p v-if="hit.overview" class="line-clamp-2 text-xs text-muted">
          {{ hit.overview }}
        </p>
      </div>
    </button>
  </div>
</template>

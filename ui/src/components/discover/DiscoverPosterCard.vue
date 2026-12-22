<script setup lang="ts">
/**
 * Shared poster card for Discover rails and focused shelf grids (`DiscoverShelfSection.vue`).
 *
 * Wraps `ObiPosterPlate` with the top-left watchlist bookmark button and RBAC-aware action badge
 * (`In Library`, request status, `+ Add`, `+ Request`, or `TMDB`).
 */
import { computed } from 'vue';
import { Bookmark, BookmarkCheck } from 'lucide-vue-next';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import type { DiscoverEntryResponse } from '@/api/dashboard';

const props = defineProps<{
  entry: DiscoverEntryResponse;
  canManage: boolean;
  canCreateRequests: boolean;
}>();

const emit = defineEmits<{
  select: [entry: DiscoverEntryResponse];
  toggleBookmark: [entry: DiscoverEntryResponse];
}>();

const actionLabel = computed(() => {
  if (props.entry.in_library) return 'In Library';
  if (props.entry.request_status) return props.entry.request_status.replace('_', ' ');
  if (props.canManage) return '+ Add';
  if (props.canCreateRequests) return '+ Request';
  return 'TMDB';
});

const statusTone = computed<'ok' | 'warn' | 'accent'>(() => {
  if (props.entry.in_library) return 'ok';
  if (props.entry.request_status) return 'warn';
  return 'accent';
});

const displayYear = computed(() =>
  props.entry.release_date ? Number(props.entry.release_date.slice(0, 4)) : props.entry.year ?? null,
);

function onBookmarkClick(ev: Event): void {
  ev.stopPropagation();
  emit('toggleBookmark', props.entry);
}
</script>

<template>
  <div class="relative">
    <button
      type="button"
      :aria-label="entry.in_watchlist ? `Remove ${entry.title} from watchlist` : `Add ${entry.title} to watchlist`"
      class="absolute top-1.5 left-1.5 z-10 flex h-7 w-7 items-center justify-center rounded-full border backdrop-blur-sm cursor-pointer transition-colors"
      :class="
        entry.in_watchlist
          ? 'border-accent bg-accent text-accent-fg'
          : 'border-white/20 bg-black/60 text-white hover:bg-black/80'
      "
      @click="onBookmarkClick"
    >
      <BookmarkCheck v-if="entry.in_watchlist" class="h-3.5 w-3.5" />
      <Bookmark v-else class="h-3.5 w-3.5" />
    </button>
    <ObiPosterPlate
      :title="entry.title"
      :year="displayYear"
      :poster-url="entry.poster_url"
      :media-type="entry.media_type === 'tv' ? 'series' : 'movie'"
      :show-monitored-dot="false"
      :status="statusTone"
      :versions="[
        {
          label: actionLabel,
          status: statusTone,
        },
      ]"
      @select="emit('select', entry)"
    />
  </div>
</template>

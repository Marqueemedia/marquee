<script setup lang="ts">
/**
 * Discover shelf section supporting both horizontal overview carousel (`mode="rail"`)
 * and focused full-grid pagination (`mode="grid"`).
 *
 * Owns local horizontal rail scroll controls and renders the shared Plex Watchlist sync /
 * reconnect affordance, shelf error/empty states, and `DiscoverPosterCard` items.
 */
import { ref } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertTriangle,
  ArrowLeft,
  ChevronLeft,
  ChevronRight,
  Loader2,
  RefreshCw,
} from 'lucide-vue-next';
import type { DiscoverEntryResponse } from '@/api/dashboard';
import type { PlexAccountLinkStatusResponse } from '@/api/watchlist';
import type { ShelfDef } from '@/composables/useDiscoverShelves';
import DiscoverPosterCard from './DiscoverPosterCard.vue';

const props = withDefaults(
  defineProps<{
    shelf: ShelfDef;
    mode: 'rail' | 'grid';
    entries: DiscoverEntryResponse[];
    error?: string;
    hasMore?: boolean;
    loadingMore?: boolean;
    showLoadMore?: boolean;
    plexStatus?: PlexAccountLinkStatusResponse | null;
    syncingPlex?: boolean;
    canManage: boolean;
    canCreateRequests: boolean;
  }>(),
  {
    error: undefined,
    hasMore: false,
    loadingMore: false,
    showLoadMore: false,
    plexStatus: null,
    syncingPlex: false,
  },
);

const emit = defineEmits<{
  back: [];
  focus: [shelfId: string];
  select: [entry: DiscoverEntryResponse];
  toggleBookmark: [entry: DiscoverEntryResponse];
  loadMore: [];
  syncPlex: [];
}>();

const railRef = ref<HTMLElement | null>(null);

function scrollRail(direction: -1 | 1): void {
  const el = railRef.value;
  if (!el) return;
  const delta = Math.max(240, Math.round(el.clientWidth * 0.8));
  el.scrollBy({ left: direction * delta, behavior: 'smooth' });
}
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <header
      class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 sm:px-4"
      :class="mode === 'grid' ? 'flex-wrap py-2.5' : 'py-2'"
    >
      <div v-if="mode === 'grid'" class="flex items-center gap-2.5 min-w-0">
        <button
          type="button"
          class="inline-flex items-center gap-1 text-xs font-medium text-muted hover:text-fg cursor-pointer"
          @click="emit('back')"
        >
          <ArrowLeft class="h-3.5 w-3.5" />
          <span>All Shelves</span>
        </button>
        <span class="text-border-strong" aria-hidden="true">/</span>
        <span class="micro-label truncate">{{ shelf.label }}</span>
      </div>
      <div v-else class="flex items-center gap-2 min-w-0">
        <span class="micro-label truncate">{{ shelf.label }}</span>
        <span class="font-mono text-[11px] tabular-nums text-muted shrink-0">
          {{ entries.length }}
        </span>
      </div>

      <div class="flex items-center shrink-0" :class="mode === 'grid' ? 'gap-2' : 'gap-1.5'">
        <RouterLink
          v-if="shelf.id === 'watchlist' && plexStatus?.token_stale"
          to="/account/profile"
          class="inline-flex items-center gap-1 font-mono text-[11px] text-warn hover:underline"
          :class="mode === 'rail' ? 'mr-1' : ''"
        >
          <AlertTriangle class="h-3 w-3" />
          <span>Reconnect Plex</span>
        </RouterLink>
        <button
          v-else-if="shelf.id === 'watchlist' && plexStatus?.has_token"
          type="button"
          class="inline-flex items-center gap-1 border border-border bg-card px-2 py-0.5 font-mono text-[11px] text-fg hover:border-border-strong rounded-ui cursor-pointer"
          :class="mode === 'rail' ? 'mr-1' : ''"
          :disabled="syncingPlex"
          @click="emit('syncPlex')"
        >
          <RefreshCw class="h-3 w-3" :class="{ 'animate-spin': syncingPlex }" />
          <span>{{ syncingPlex ? 'Syncing…' : 'Sync Plex' }}</span>
        </button>

        <template v-if="mode === 'grid'">
          <span class="font-mono text-[11px] tabular-nums text-muted">
            {{ entries.length }} titles
          </span>
        </template>
        <template v-else>
          <div class="hidden sm:flex items-center gap-1">
            <button
              type="button"
              class="flex h-6 w-6 items-center justify-center border border-border bg-card text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
              :aria-label="`Scroll ${shelf.label} left`"
              @click="scrollRail(-1)"
            >
              <ChevronLeft class="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              class="flex h-6 w-6 items-center justify-center border border-border bg-card text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
              :aria-label="`Scroll ${shelf.label} right`"
              @click="scrollRail(1)"
            >
              <ChevronRight class="h-3.5 w-3.5" />
            </button>
          </div>
          <button
            type="button"
            class="px-2 py-0.5 font-mono text-[11px] font-medium text-accent hover:underline cursor-pointer"
            @click="emit('focus', props.shelf.id)"
          >
            See all →
          </button>
        </template>
      </div>
    </header>

    <div class="p-3 sm:p-4" :class="mode === 'grid' ? 'space-y-4' : ''">
      <div
        v-if="error"
        role="alert"
        class="border border-err/40 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
      >
        {{ error }}
      </div>
      <div
        v-else-if="entries.length === 0"
        class="text-center text-xs text-muted font-mono"
        :class="mode === 'grid' ? 'py-8' : 'py-6'"
      >
        No matching titles in this shelf.
      </div>
      <div
        v-else-if="mode === 'grid'"
        class="grid grid-cols-3 sm:grid-cols-4 md:grid-cols-5 lg:grid-cols-6 gap-2 sm:gap-3"
      >
        <DiscoverPosterCard
          v-for="entry in entries"
          :key="`grid-${shelf.id}-${entry.media_type}-${entry.tmdb_id}`"
          :entry="entry"
          :can-manage="canManage"
          :can-create-requests="canCreateRequests"
          @select="emit('select', $event)"
          @toggle-bookmark="emit('toggleBookmark', $event)"
        />
      </div>
      <div
        v-else
        ref="railRef"
        class="flex gap-2.5 sm:gap-3 overflow-x-auto snap-x snap-mandatory scroll-smooth pb-1"
      >
        <DiscoverPosterCard
          v-for="entry in entries"
          :key="`${shelf.id}-${entry.media_type}-${entry.tmdb_id}`"
          class="w-[116px] sm:w-[144px] md:w-[156px] lg:w-[164px] shrink-0 snap-start"
          :entry="entry"
          :can-manage="canManage"
          :can-create-requests="canCreateRequests"
          @select="emit('select', $event)"
          @toggle-bookmark="emit('toggleBookmark', $event)"
        />
      </div>

      <div
        v-if="mode === 'grid' && hasMore && showLoadMore"
        class="flex justify-center pt-1"
      >
        <button
          type="button"
          class="btn"
          :disabled="loadingMore"
          @click="emit('loadMore')"
        >
          <Loader2 v-if="loadingMore" class="h-3.5 w-3.5 animate-spin" />
          <span>{{ loadingMore ? 'Loading more…' : 'Load more' }}</span>
        </button>
      </div>
    </div>
  </section>
</template>

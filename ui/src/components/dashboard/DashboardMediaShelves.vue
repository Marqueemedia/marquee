<script setup lang="ts">
/**
 * Recently added and discover horizontal poster shelves for the dashboard.
 */
import { ref } from 'vue';
import { useRouter } from 'vue-router';
import { ChevronLeft, ChevronRight } from 'lucide-vue-next';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import type { DiscoverEntryResponse } from '@/api/dashboard';
import type { BrowseTargetCardResponse } from '@/api/libraries';
import type { WatchlistItemResponse } from '@/api/watchlist';
import { browseCardTone } from '@/api/search';
import { mediaPosterUrl } from '@/lib/artwork';

defineProps<{
  kind: 'recent' | 'discover' | 'watchlist';
  recentItems: BrowseTargetCardResponse[];
  discoverItems: DiscoverEntryResponse[];
  watchlistItems?: WatchlistItemResponse[];
  canManageLibrary: boolean;
  canCreateRequests?: boolean;
}>();

const emit = defineEmits<{
  selectDiscover: [entry: DiscoverEntryResponse];
  selectWatchlist: [item: WatchlistItemResponse];
}>();

const router = useRouter();
const railRef = ref<HTMLElement | null>(null);

function scrollRail(direction: -1 | 1): void {
  const el = railRef.value;
  if (!el) return;
  const delta = Math.max(240, Math.round(el.clientWidth * 0.8));
  el.scrollBy({ left: direction * delta, behavior: 'smooth' });
}
</script>

<template>
  <div v-if="kind === 'recent'">
    <div v-if="recentItems.length === 0" class="py-6 text-center text-xs text-muted font-mono">
      No media items in your libraries yet.
    </div>
    <div v-else class="relative">
      <div class="hidden sm:flex items-center justify-end gap-1 mb-2">
        <button
          type="button"
          class="flex h-6 w-6 items-center justify-center border border-border bg-bg text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
          aria-label="Scroll recently added left"
          @click="scrollRail(-1)"
        >
          <ChevronLeft class="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          class="flex h-6 w-6 items-center justify-center border border-border bg-bg text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
          aria-label="Scroll recently added right"
          @click="scrollRail(1)"
        >
          <ChevronRight class="h-3.5 w-3.5" />
        </button>
      </div>
      <div
        ref="railRef"
        class="flex gap-2.5 sm:gap-3 overflow-x-auto snap-x snap-mandatory scroll-smooth pb-1"
      >
        <div
          v-for="item in recentItems"
          :key="String(item.version_target_id)"
          class="w-[116px] sm:w-[144px] md:w-[156px] lg:w-[164px] shrink-0 snap-start"
        >
          <ObiPosterPlate
            :title="item.title"
            :year="item.year"
            :poster-url="mediaPosterUrl(item, 250)"
            :media-type="item.media_type"
            :status="browseCardTone(item)"
            :monitored="item.monitored"
            :versions="[{ label: item.best_resolution || item.label, status: browseCardTone(item) }]"
            @select="router.push(`/media/${item.media_item_id}?target=${item.version_target_id}`)"
          />
        </div>
      </div>
    </div>
  </div>

  <div v-else-if="kind === 'watchlist'">
    <div v-if="!watchlistItems || watchlistItems.length === 0" class="py-6 text-center text-xs text-muted font-mono">
      Your watchlist is empty. Bookmark titles in Discover or on any media page.
    </div>
    <div v-else class="relative">
      <div class="hidden sm:flex items-center justify-end gap-1 mb-2">
        <button
          type="button"
          class="flex h-6 w-6 items-center justify-center border border-border bg-bg text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
          aria-label="Scroll watchlist left"
          @click="scrollRail(-1)"
        >
          <ChevronLeft class="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          class="flex h-6 w-6 items-center justify-center border border-border bg-bg text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
          aria-label="Scroll watchlist right"
          @click="scrollRail(1)"
        >
          <ChevronRight class="h-3.5 w-3.5" />
        </button>
      </div>
      <div
        ref="railRef"
        class="flex gap-2.5 sm:gap-3 overflow-x-auto snap-x snap-mandatory scroll-smooth pb-1"
      >
        <div
          v-for="item in watchlistItems.slice(0, 20)"
          :key="`wl-${item.media_type}-${item.tmdb_id}`"
          class="w-[116px] sm:w-[144px] md:w-[156px] lg:w-[164px] shrink-0 snap-start"
        >
          <ObiPosterPlate
            :title="item.title"
            :year="item.year ?? null"
            :poster-url="item.poster_url ?? null"
            :media-type="item.media_type"
            :status="item.in_library ? 'ok' : item.request_status ? 'warn' : 'accent'"
            :versions="[
              {
                label: item.in_library
                  ? 'In Library'
                  : item.request_status
                    ? item.request_status
                    : canManageLibrary
                      ? '+ Add'
                      : canCreateRequests
                        ? '+ Request'
                        : 'Saved',
                status: item.in_library ? 'ok' : item.request_status ? 'warn' : 'accent',
              },
            ]"
            @select="emit('selectWatchlist', item)"
          />
        </div>
      </div>
    </div>
  </div>

  <div v-else>
    <div v-if="discoverItems.length === 0" class="py-6 text-center text-xs text-muted font-mono">
      Configure TMDB in Settings → Metadata to browse trending titles.
    </div>
    <div v-else class="relative">
      <div class="hidden sm:flex items-center justify-end gap-1 mb-2">
        <button
          type="button"
          class="flex h-6 w-6 items-center justify-center border border-border bg-bg text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
          aria-label="Scroll discover shelf left"
          @click="scrollRail(-1)"
        >
          <ChevronLeft class="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          class="flex h-6 w-6 items-center justify-center border border-border bg-bg text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
          aria-label="Scroll discover shelf right"
          @click="scrollRail(1)"
        >
          <ChevronRight class="h-3.5 w-3.5" />
        </button>
      </div>
      <div
        ref="railRef"
        class="flex gap-2.5 sm:gap-3 overflow-x-auto snap-x snap-mandatory scroll-smooth pb-1"
      >
        <div
          v-for="entry in discoverItems.slice(0, 20)"
          :key="`${entry.media_type}-${entry.tmdb_id}`"
          class="w-[116px] sm:w-[144px] md:w-[156px] lg:w-[164px] shrink-0 snap-start"
        >
          <ObiPosterPlate
            :title="entry.title"
            :year="entry.year ?? (entry.release_date ? (Number(entry.release_date.slice(0, 4)) || null) : null)"
            :poster-url="entry.poster_url"
            :media-type="entry.media_type === 'tv' ? 'series' : 'movie'"
            :status="entry.in_library ? 'ok' : 'accent'"
            :versions="[
              {
                label: entry.in_library
                  ? 'In Library'
                  : entry.request_status
                    ? entry.request_status
                    : canManageLibrary
                      ? '+ Add'
                      : canCreateRequests
                        ? '+ Request'
                        : 'TMDB',
                status: entry.in_library ? 'ok' : entry.request_status ? 'warn' : 'accent',
              },
            ]"
            @select="emit('selectDiscover', entry)"
          />
        </div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * Deterministic Personal Taste carousel rails rendered on `DiscoverView.vue`.
 *
 * Displays *"Because You Watched…"*, *"More From {Person}"*, and *"Unwatched Server Gems For You"*
 * shelves sourced from `GET /api/v1/discover/taste` (`ReadDb` + cached TMDB recommendations).
 * Renders nothing when the user has no watch history or all items are filtered out.
 */
import { computed, ref } from 'vue';
import { ChevronLeft, ChevronRight, Sparkles } from 'lucide-vue-next';
import type { DiscoverEntryResponse, PersonalTasteShelfResponse } from '@/api/dashboard';
import DiscoverPosterCard from './DiscoverPosterCard.vue';

const props = defineProps<{
  shelves: PersonalTasteShelfResponse[];
  hideOwned: boolean;
  filterQuery: string;
  canManage: boolean;
  canCreateRequests: boolean;
}>();

const emit = defineEmits<{
  select: [entry: DiscoverEntryResponse];
  toggleBookmark: [entry: DiscoverEntryResponse];
}>();

const railRefs = ref<Record<string, HTMLElement | null>>({});

function setRailRef(id: string, el: unknown): void {
  railRefs.value[id] = el instanceof HTMLElement ? el : null;
}

function scrollRail(id: string, direction: -1 | 1): void {
  const el = railRefs.value[id];
  if (!el) return;
  const delta = Math.max(240, Math.round(el.clientWidth * 0.8));
  el.scrollBy({ left: direction * delta, behavior: 'smooth' });
}

const visibleShelves = computed(() => {
  const q = props.filterQuery.trim().toLowerCase();
  return props.shelves
    .map((shelf) => ({
      ...shelf,
      filteredItems: shelf.items.filter((entry) => {
        if (props.hideOwned && entry.in_library) return false;
        if (q && !entry.title.toLowerCase().includes(q)) return false;
        return true;
      }),
    }))
    .filter((shelf) => shelf.filteredItems.length > 0);
});
</script>

<template>
  <template v-if="visibleShelves.length > 0">
    <section
      v-for="shelf in visibleShelves"
      :key="shelf.id"
      data-personal-taste-shelf
      class="border border-border bg-card rounded-ui overflow-hidden"
    >
      <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 sm:px-4 py-2">
        <div class="flex items-center gap-2 min-w-0">
          <Sparkles class="h-3.5 w-3.5 shrink-0 text-accent" />
          <span class="micro-label truncate">{{ shelf.title }}</span>
          <span
            v-if="shelf.subtitle"
            class="hidden sm:inline-flex items-center rounded-full bg-chip px-2 py-0.5 font-mono text-[10px] text-muted truncate max-w-[220px]"
          >
            {{ shelf.subtitle }}
          </span>
          <span class="font-mono text-[11px] tabular-nums text-muted shrink-0">
            {{ shelf.filteredItems.length }}
          </span>
        </div>

        <div class="hidden sm:flex items-center gap-1 shrink-0">
          <button
            type="button"
            :aria-label="`Scroll ${shelf.title} left`"
            class="inline-flex h-6 w-6 items-center justify-center rounded-ui border border-border bg-card text-muted hover:text-fg hover:border-border-strong cursor-pointer"
            @click="scrollRail(shelf.id, -1)"
          >
            <ChevronLeft class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            :aria-label="`Scroll ${shelf.title} right`"
            class="inline-flex h-6 w-6 items-center justify-center rounded-ui border border-border bg-card text-muted hover:text-fg hover:border-border-strong cursor-pointer"
            @click="scrollRail(shelf.id, 1)"
          >
            <ChevronRight class="h-3.5 w-3.5" />
          </button>
        </div>
      </header>

      <div
        :ref="(el) => setRailRef(shelf.id, el)"
        class="flex gap-3 overflow-x-auto p-3 sm:p-4 scroll-smooth"
      >
        <div
          v-for="entry in shelf.filteredItems"
          :key="`${shelf.id}-${entry.media_type}-${entry.tmdb_id}`"
          class="w-[116px] sm:w-[144px] md:w-[156px] shrink-0"
        >
          <DiscoverPosterCard
            :entry="entry"
            :can-manage="canManage"
            :can-create-requests="canCreateRequests"
            @select="emit('select', entry)"
            @toggle-bookmark="emit('toggleBookmark', entry)"
          />
        </div>
      </div>
    </section>
  </template>
</template>

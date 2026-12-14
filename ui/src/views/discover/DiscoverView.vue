<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import { useLocalStorage } from '@vueuse/core';
import {
  AlertTriangle,
  EyeOff,
  Loader2,
  RefreshCw,
  Search,
  SlidersHorizontal,
} from 'lucide-vue-next';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import CommandBar from '@/components/primitives/CommandBar.vue';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import { getDiscoverShelves, type DiscoverEntryResponse } from '@/api/dashboard';
import type { MediaLookupResult } from '@/api/media';
import { getMetadataSettings } from '@/api/settings';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

type ShelfId = 'trending' | 'digital' | 'theaters' | 'physical' | 'upcoming' | 'tv';

interface ShelfDef {
  id: ShelfId;
  label: string;
}

const ALL_SHELVES: ShelfDef[] = [
  { id: 'trending', label: 'Trending' },
  { id: 'digital', label: 'Digital / Streaming' },
  { id: 'theaters', label: 'In Theaters' },
  { id: 'physical', label: '4K Blu-ray / Physical' },
  { id: 'upcoming', label: 'Upcoming' },
  { id: 'tv', label: 'New TV' },
];

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const canManage = computed(() => auth.hasPermission('library.manage') && auth.canWrite);

const enabledShelves = useLocalStorage<ShelfId[]>(
  'marquee.discover.shelves.v1',
  ALL_SHELVES.map((s) => s.id),
);
const hideOwned = ref(false);
const filterQuery = ref(typeof route.query.q === 'string' ? route.query.q : '');
const customizeOpen = ref(false);

const loading = ref(true);
const tmdbConfigured = ref<boolean | null>(null);
const shelfErrors = ref<Partial<Record<ShelfId, string>>>({});
let loadSeq = 0;
const shelfData = ref<Record<ShelfId, DiscoverEntryResponse[]>>({
  trending: [],
  digital: [],
  theaters: [],
  physical: [],
  upcoming: [],
  tv: [],
});

const addModalOpen = ref(false);
const addSeed = ref<{
  mediaType?: 'movie' | 'series' | 'anime';
  query?: string;
  tmdbId?: number;
  selection?: MediaLookupResult;
}>({});

const visibleShelves = computed(() =>
  ALL_SHELVES.filter((s) => enabledShelves.value.includes(s.id)),
);

function filteredEntries(id: ShelfId): DiscoverEntryResponse[] {
  const q = filterQuery.value.trim().toLowerCase();
  return (shelfData.value[id] ?? []).filter((entry) => {
    if (hideOwned.value && entry.in_library) return false;
    if (q && !entry.title.toLowerCase().includes(q)) return false;
    return true;
  });
}

function toggleShelf(id: ShelfId): void {
  const current = enabledShelves.value;
  if (current.includes(id)) {
    enabledShelves.value = current.filter((x) => x !== id);
  } else {
    enabledShelves.value = [...current, id];
    if (shelfData.value[id].length === 0) {
      void loadShelf(id);
    }
  }
}

function restoreDefaultShelves(): void {
  enabledShelves.value = ALL_SHELVES.map((s) => s.id);
  void loadAll();
}

async function loadShelf(id: ShelfId, seq = loadSeq): Promise<void> {
  const nextErrors = { ...shelfErrors.value };
  delete nextErrors[id];
  shelfErrors.value = nextErrors;
  try {
    const items = await getDiscoverShelves({ shelf: id, page: 1 });
    if (seq !== loadSeq) return;
    shelfData.value = {
      ...shelfData.value,
      [id]: items,
    };
  } catch (err) {
    if (seq !== loadSeq) return;
    shelfData.value = { ...shelfData.value, [id]: [] };
    shelfErrors.value = {
      ...shelfErrors.value,
      [id]: errorMessage(err, 'Failed to load shelf.'),
    };
  }
}

async function loadAll(): Promise<void> {
  const seq = ++loadSeq;
  loading.value = true;
  if (auth.hasPermission('system.settings')) {
    try {
      const meta = await getMetadataSettings();
      if (seq !== loadSeq) return;
      tmdbConfigured.value = meta.has_tmdb_api_key;
    } catch {
      if (seq !== loadSeq) return;
      tmdbConfigured.value = null;
    }
  }
  await Promise.all(visibleShelves.value.map((s) => loadShelf(s.id, seq)));
  if (seq === loadSeq) {
    loading.value = false;
  }
}

function applyDeepLink(): void {
  const q = typeof route.query.q === 'string' ? route.query.q.trim() : '';
  if (q) {
    filterQuery.value = q;
  }
  const rawTmdb = typeof route.query.tmdb === 'string' ? Number(route.query.tmdb) : NaN;
  if (Number.isFinite(rawTmdb) && rawTmdb > 0 && canManage.value) {
    const existing = Object.values(shelfData.value)
      .flat()
      .find((entry) => entry.tmdb_id === rawTmdb);
    if (existing) {
      handleCardSelect(existing);
    } else {
      addSeed.value = {
        query: q || `tmdb:${rawTmdb}`,
        tmdbId: rawTmdb,
      };
      addModalOpen.value = true;
    }
  }
}

function handleCardSelect(entry: DiscoverEntryResponse): void {
  if (entry.in_library && entry.media_item_id) {
    void router.push(`/media/${entry.media_item_id}`);
    return;
  }
  if (!canManage.value) return;
  const mediaType: 'movie' | 'series' = entry.media_type === 'tv' ? 'series' : 'movie';
  const year = entry.release_date ? Number(entry.release_date.slice(0, 4)) || null : null;
  addSeed.value = {
    mediaType,
    query: entry.title,
    tmdbId: entry.tmdb_id,
    selection: {
      media_type: mediaType,
      title: entry.title,
      year,
      overview: entry.overview ?? null,
      poster_url: entry.poster_url ?? null,
      tmdb_id: entry.tmdb_id,
      tvdb_id: null,
      imdb_id: null,
      local_media_item_id: entry.media_item_id ?? null,
    },
  };
  addModalOpen.value = true;
}

onMounted(async () => {
  await loadAll();
  applyDeepLink();
});

watch(
  () => [route.query.q, route.query.tmdb],
  () => {
    if (!loading.value) {
      applyDeepLink();
    }
  },
);
</script>

<template>
  <div class="space-y-5 min-w-0">
    <CommandBar :metrics="[{ label: `${visibleShelves.length} shelves` }]">
      <template #filters>
        <div class="relative w-full sm:w-56">
          <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-subtle" />
          <input
            v-model="filterQuery"
            type="search"
            aria-label="Filter discover titles"
            class="field pl-8 text-base sm:text-sm"
            placeholder="Filter titles…"
          />
        </div>

        <button
          type="button"
          class="btn"
          :class="hideOwned ? 'border-accent bg-obi text-fg' : ''"
          @click="hideOwned = !hideOwned"
        >
          <EyeOff class="h-3.5 w-3.5" />
          <span>Hide Owned</span>
        </button>
      </template>

      <template #actions>
        <button
          type="button"
          class="btn"
          :class="customizeOpen ? 'border-accent bg-obi text-fg' : ''"
          @click="customizeOpen = !customizeOpen"
        >
          <SlidersHorizontal class="h-3.5 w-3.5" />
          <span>Shelves</span>
        </button>

        <button type="button" class="btn" :disabled="loading" @click="loadAll">
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Refresh</span>
        </button>
      </template>
    </CommandBar>

    <!-- Shelf Toggle Strip -->
    <section
      v-if="customizeOpen"
      class="border border-border bg-card rounded-ui p-3 flex flex-wrap items-center gap-2"
    >
      <span class="micro-label mr-1">VISIBLE SHELVES</span>
      <button
        v-for="shelf in ALL_SHELVES"
        :key="shelf.id"
        type="button"
        class="px-2.5 py-1 text-xs font-mono border rounded-chip cursor-pointer transition-colors"
        :class="
          enabledShelves.includes(shelf.id)
            ? 'border-accent bg-accent text-accent-fg'
            : 'border-border bg-bg text-muted hover:text-fg'
        "
        @click="toggleShelf(shelf.id)"
      >
        {{ shelf.label }}
      </button>
    </section>

    <!-- TMDB Unconfigured Callout -->
    <div
      v-if="tmdbConfigured === false"
      class="border border-warn/40 bg-warn-soft text-warn rounded-ui p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3"
    >
      <div class="flex items-start gap-2 text-xs">
        <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
        <span>TMDB API key is not configured. Add a TMDB key in Settings to enable Discover shelves.</span>
      </div>
      <RouterLink to="/settings/metadata" class="btn btn-sm shrink-0">
        Open Metadata Settings →
      </RouterLink>
    </div>

    <div v-if="loading" class="py-16 flex flex-col items-center justify-center gap-2 text-muted">
      <Loader2 class="h-6 w-6 animate-spin text-accent" />
      <span class="font-mono text-xs">Loading Discover shelves…</span>
    </div>

    <div
      v-else-if="visibleShelves.length === 0"
      class="border border-dashed border-border bg-card rounded-ui py-12 px-4 text-center space-y-3"
    >
      <p class="text-sm text-muted">
        All Discover shelves are currently hidden.
      </p>
      <button type="button" class="btn btn-primary" @click="restoreDefaultShelves">
        Restore default shelves
      </button>
    </div>

    <div v-else class="space-y-6">
      <section
        v-for="shelf in visibleShelves"
        :key="shelf.id"
        class="border border-border bg-card rounded-ui overflow-hidden"
      >
        <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2">
          <span class="micro-label">{{ shelf.label }}</span>
          <span class="font-mono text-[11px] tabular-nums text-muted">
            {{ filteredEntries(shelf.id).length }} titles
          </span>
        </header>

        <div class="p-4">
          <div
            v-if="shelfErrors[shelf.id]"
            role="alert"
            class="border border-err/40 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
          >
            {{ shelfErrors[shelf.id] }}
          </div>
          <div
            v-else-if="filteredEntries(shelf.id).length === 0"
            class="py-6 text-center text-xs text-muted font-mono"
          >
            No matching titles in this shelf.
          </div>
          <div v-else class="grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-6 gap-3">
            <ObiPosterPlate
              v-for="entry in filteredEntries(shelf.id)"
              :key="`${shelf.id}-${entry.tmdb_id}`"
              :title="entry.title"
              :year="entry.release_date ? Number(entry.release_date.slice(0, 4)) : null"
              :poster-url="entry.poster_url"
              :media-type="entry.media_type === 'tv' ? 'series' : 'movie'"
              :status="entry.in_library ? 'ok' : 'accent'"
              :versions="[
                {
                  label: entry.in_library ? 'In Library' : canManage ? '+ Add' : 'TMDB',
                  status: entry.in_library ? 'ok' : 'accent',
                },
              ]"
              @select="handleCardSelect(entry)"
            />
          </div>
        </div>
      </section>
    </div>

    <AddMediaModal
      :open="addModalOpen"
      :media-type="addSeed.mediaType ?? null"
      :initial-query="addSeed.query ?? null"
      :initial-tmdb-id="addSeed.tmdbId ?? null"
      :initial-selection="addSeed.selection ?? null"
      @close="addModalOpen = false"
      @added="() => { addModalOpen = false; void loadAll(); }"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import { useLocalStorage } from '@vueuse/core';
import {
  AlertTriangle,
  ArrowLeft,
  Bookmark,
  BookmarkCheck,
  ChevronLeft,
  ChevronRight,
  EyeOff,
  Loader2,
  RefreshCw,
  Search,
  SlidersHorizontal,
} from 'lucide-vue-next';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import CommandBar from '@/components/primitives/CommandBar.vue';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import { getDiscoverShelves, type DiscoverEntryResponse } from '@/api/dashboard';
import type { MediaLookupResult } from '@/api/media';
import { getMetadataSettings } from '@/api/settings';
import {
  addWatchlistItem,
  getAccountPlexStatus,
  removeWatchlistItem,
  syncPlexWatchlist,
  type PlexAccountLinkStatusResponse,
} from '@/api/watchlist';
import { useSseEvent } from '@/composables/useSseEvent';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useToastStore } from '@/stores/toasts';

type ShelfId = 'watchlist' | 'trending' | 'digital' | 'theaters' | 'physical' | 'upcoming' | 'tv';

interface ShelfDef {
  id: ShelfId;
  label: string;
}

const ALL_SHELVES: ShelfDef[] = [
  { id: 'watchlist', label: 'Your Watchlist' },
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
const toasts = useToastStore();
const canManage = computed(() => auth.hasPermission('library.manage') && auth.canWrite);
const canCreateRequests = computed(() => auth.canCreateRequests);

const enabledShelves = useLocalStorage<ShelfId[]>(
  'marquee.discover.shelves.v1',
  ALL_SHELVES.map((s) => s.id),
);
const hideOwned = ref(false);
const filterQuery = ref(typeof route.query.q === 'string' ? route.query.q : '');
const customizeOpen = ref(false);
const focusedShelf = ref<ShelfId | null>(null);

const loading = ref(true);
const loadingMore = ref(false);
const tmdbConfigured = ref<boolean | null>(null);
const plexStatus = ref<PlexAccountLinkStatusResponse | null>(null);
const syncingPlex = ref(false);
const shelfErrors = ref<Partial<Record<ShelfId, string>>>({});
let loadSeq = 0;

const shelfData = ref<Record<ShelfId, DiscoverEntryResponse[]>>({
  watchlist: [],
  trending: [],
  digital: [],
  theaters: [],
  physical: [],
  upcoming: [],
  tv: [],
});

const shelfPage = ref<Record<ShelfId, number>>({
  watchlist: 1,
  trending: 1,
  digital: 1,
  theaters: 1,
  physical: 1,
  upcoming: 1,
  tv: 1,
});

const shelfHasMore = ref<Record<ShelfId, boolean>>({
  watchlist: true,
  trending: true,
  digital: true,
  theaters: true,
  physical: true,
  upcoming: true,
  tv: true,
});

const railRefs = ref<Partial<Record<ShelfId, HTMLElement | null>>>({});

const addModalOpen = ref(false);
const addSeed = ref<{
  mediaType?: 'movie' | 'series' | 'anime';
  query?: string;
  tmdbId?: number;
  selection?: MediaLookupResult;
}>({});

const requestModal = ref<{
  open: boolean;
  mediaType: 'movie' | 'series' | 'anime';
  tmdbId: number;
  title: string;
  year: number | null;
  posterUrl: string | null;
  inWatchlist: boolean;
}>({
  open: false,
  mediaType: 'movie',
  tmdbId: 0,
  title: '',
  year: null,
  posterUrl: null,
  inWatchlist: false,
});

const visibleShelves = computed(() =>
  ALL_SHELVES.filter((s) => {
    if (!enabledShelves.value.includes(s.id)) return false;
    // Auto-hide Your Watchlist in overview mode when empty so it stays clutter-free.
    if (s.id === 'watchlist' && focusedShelf.value !== 'watchlist' && shelfData.value.watchlist.length === 0) {
      return false;
    }
    return true;
  }),
);

const activeFocusedShelfDef = computed<ShelfDef | null>(() =>
  focusedShelf.value ? visibleShelves.value.find((s) => s.id === focusedShelf.value) ?? null : null,
);

function setRailRef(id: ShelfId, el: unknown): void {
  railRefs.value[id] = el instanceof HTMLElement ? el : null;
}

function scrollRail(id: ShelfId, direction: -1 | 1): void {
  const el = railRefs.value[id];
  if (!el) return;
  const delta = Math.max(240, Math.round(el.clientWidth * 0.8));
  el.scrollBy({ left: direction * delta, behavior: 'smooth' });
}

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
    if (focusedShelf.value === id) {
      focusedShelf.value = null;
    }
  } else {
    enabledShelves.value = [...current, id];
    if (shelfData.value[id].length === 0) {
      void loadShelf(id, 1);
    }
  }
}

function restoreDefaultShelves(): void {
  enabledShelves.value = ALL_SHELVES.map((s) => s.id);
  focusedShelf.value = null;
  void loadAll();
}

async function loadShelf(id: ShelfId, page = 1, seq = loadSeq): Promise<void> {
  const nextErrors = { ...shelfErrors.value };
  delete nextErrors[id];
  shelfErrors.value = nextErrors;
  try {
    const items = await getDiscoverShelves({ shelf: id, page });
    if (seq !== loadSeq) return;
    if (page === 1) {
      shelfData.value = {
        ...shelfData.value,
        [id]: items,
      };
      shelfPage.value = { ...shelfPage.value, [id]: 1 };
      shelfHasMore.value = { ...shelfHasMore.value, [id]: items.length >= 20 };
    } else {
      const existing = shelfData.value[id] ?? [];
      const seen = new Set(existing.map((e) => `${e.media_type}:${e.tmdb_id}`));
      const unique = items.filter((e) => !seen.has(`${e.media_type}:${e.tmdb_id}`));
      shelfData.value = {
        ...shelfData.value,
        [id]: [...existing, ...unique],
      };
      shelfPage.value = { ...shelfPage.value, [id]: page };
      shelfHasMore.value = {
        ...shelfHasMore.value,
        [id]: items.length >= 20 && unique.length > 0,
      };
    }
  } catch (err) {
    if (seq !== loadSeq) return;
    if (page === 1) {
      shelfData.value = { ...shelfData.value, [id]: [] };
    }
    shelfErrors.value = {
      ...shelfErrors.value,
      [id]: errorMessage(err, 'Failed to load shelf.'),
    };
  }
}

async function loadMoreFocused(): Promise<void> {
  const id = focusedShelf.value;
  if (!id || loadingMore.value || !shelfHasMore.value[id]) return;
  loadingMore.value = true;
  try {
    const nextPage = (shelfPage.value[id] ?? 1) + 1;
    await loadShelf(id, nextPage, loadSeq);
  } finally {
    loadingMore.value = false;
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
  const toLoad = ALL_SHELVES.filter((s) => {
    if (!enabledShelves.value.includes(s.id)) return false;
    if (tmdbConfigured.value === false && s.id !== 'watchlist') return false;
    return true;
  });
  await Promise.all(toLoad.map((s) => loadShelf(s.id, 1, seq)));
  if (seq === loadSeq) {
    // If non-admins hit TMDB-unconfigured errors on all TMDB shelves, collapse into the single notice.
    const tmdbShelfIds = toLoad.map((s) => s.id).filter((id) => id !== 'watchlist');
    if (
      tmdbConfigured.value === null &&
      tmdbShelfIds.length > 0 &&
      tmdbShelfIds.every((id) =>
        (shelfErrors.value[id] ?? '').toLowerCase().includes('tmdb'),
      )
    ) {
      tmdbConfigured.value = false;
      for (const id of tmdbShelfIds) {
        delete shelfErrors.value[id];
      }
    }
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
  const mediaType: 'movie' | 'series' = entry.media_type === 'tv' ? 'series' : 'movie';
  const year = entry.release_date ? Number(entry.release_date.slice(0, 4)) || null : entry.year ?? null;
  if (canManage.value) {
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
    return;
  }
  if (canCreateRequests.value) {
    requestModal.value = {
      open: true,
      mediaType,
      tmdbId: entry.tmdb_id,
      title: entry.title,
      year,
      posterUrl: entry.poster_url ?? null,
      inWatchlist: entry.in_watchlist,
    };
  }
}

function cardActionLabel(entry: DiscoverEntryResponse): string {
  if (entry.in_library) return 'In Library';
  if (entry.request_status) return entry.request_status.replace('_', ' ');
  if (canManage.value) return '+ Add';
  if (canCreateRequests.value) return '+ Request';
  return 'TMDB';
}

function cardStatusTone(entry: DiscoverEntryResponse): 'ok' | 'warn' | 'accent' {
  if (entry.in_library) return 'ok';
  if (entry.request_status) return 'warn';
  return 'accent';
}

function setShelfWatchlistFlag(mediaType: string, tmdbId: number, val: boolean): void {
  for (const id of Object.keys(shelfData.value) as ShelfId[]) {
    for (const item of shelfData.value[id]) {
      if (item.media_type === mediaType && item.tmdb_id === tmdbId) {
        item.in_watchlist = val;
      }
    }
  }
}

async function toggleBookmark(entry: DiscoverEntryResponse, ev: Event): Promise<void> {
  ev.stopPropagation();
  const mediaType: 'movie' | 'series' = entry.media_type === 'tv' ? 'series' : 'movie';
  const year = entry.release_date ? Number(entry.release_date.slice(0, 4)) || null : entry.year ?? null;
  const prevVal = entry.in_watchlist;
  const nextVal = !prevVal;
  // Optimistically flip bookmark across all loaded shelves.
  setShelfWatchlistFlag(entry.media_type, entry.tmdb_id, nextVal);
  try {
    if (nextVal) {
      await addWatchlistItem({
        media_type: mediaType,
        tmdb_id: entry.tmdb_id,
        title: entry.title,
        year,
        poster_url: entry.poster_url ?? null,
      });
      toasts.success('Added to Watchlist', entry.title);
    } else {
      await removeWatchlistItem(mediaType, entry.tmdb_id);
      toasts.info('Removed from Watchlist', entry.title);
    }
    if (enabledShelves.value.includes('watchlist')) {
      void loadShelf('watchlist', 1, loadSeq);
    }
  } catch (err) {
    setShelfWatchlistFlag(entry.media_type, entry.tmdb_id, prevVal);
    toasts.error('Watchlist update failed', errorMessage(err, 'Could not update watchlist.'));
  }
}

async function loadPlexStatus(): Promise<void> {
  try {
    plexStatus.value = await getAccountPlexStatus();
  } catch {
    plexStatus.value = null;
  }
}

async function handleSyncPlexWatchlist(): Promise<void> {
  if (syncingPlex.value) return;
  syncingPlex.value = true;
  try {
    await syncPlexWatchlist();
    toasts.info('Plex Watchlist sync queued');
    await loadShelf('watchlist', 1, loadSeq);
  } catch (err) {
    const msg = errorMessage(err, 'Failed to trigger Plex Watchlist sync.');
    shelfErrors.value = {
      ...shelfErrors.value,
      watchlist: msg,
    };
    toasts.error('Plex Watchlist sync failed', msg);
  } finally {
    syncingPlex.value = false;
  }
}

useSseEvent('watchlist.updated', () => {
  if (enabledShelves.value.includes('watchlist')) {
    void loadShelf('watchlist', 1, loadSeq);
  }
  void loadPlexStatus();
});
useSseEvent('request.created', () => {
  void loadAll();
});
useSseEvent('request.updated', () => {
  void loadAll();
});

onMounted(async () => {
  await Promise.all([loadAll(), loadPlexStatus()]);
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
  <div class="space-y-4 sm:space-y-5 min-w-0">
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

    <!-- Quick Category Pills (Overview vs Single-Shelf Full Grid) -->
    <nav
      v-if="visibleShelves.length > 1"
      aria-label="Discover categories"
      class="flex items-center gap-1.5 overflow-x-auto pb-1 -mx-1 px-1"
    >
      <button
        type="button"
        class="shrink-0 px-3 py-1.5 text-xs font-medium border rounded-chip cursor-pointer transition-colors"
        :class="
          focusedShelf === null
            ? 'border-accent bg-accent text-accent-fg'
            : 'border-border bg-card text-muted hover:border-border-strong hover:text-fg'
        "
        @click="focusedShelf = null"
      >
        All Shelves
      </button>
      <button
        v-for="shelf in visibleShelves"
        :key="`pill-${shelf.id}`"
        type="button"
        class="shrink-0 px-3 py-1.5 text-xs font-medium border rounded-chip cursor-pointer transition-colors"
        :class="
          focusedShelf === shelf.id
            ? 'border-accent bg-accent text-accent-fg'
            : 'border-border bg-card text-muted hover:border-border-strong hover:text-fg'
        "
        @click="focusedShelf = shelf.id"
      >
        {{ shelf.label }}
      </button>
    </nav>

    <!-- TMDB Unconfigured Callout -->
    <div
      v-if="tmdbConfigured === false"
      class="border border-warn/40 bg-warn-soft text-warn rounded-ui p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3"
    >
      <div class="flex items-start gap-2 text-xs">
        <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
        <span>
          {{
            auth.hasPermission('system.settings')
              ? 'TMDB API key is not configured. Add a TMDB key in Settings to enable Discover shelves.'
              : 'Discover shelves are unavailable until an administrator configures a TMDB API key.'
          }}
        </span>
      </div>
      <RouterLink
        v-if="auth.hasPermission('system.settings')"
        to="/settings/metadata"
        class="btn btn-sm shrink-0"
      >
        Open Metadata Settings →
      </RouterLink>
    </div>

    <div
      v-if="loading"
      data-discover-skeleton
      role="status"
      aria-label="Loading Discover shelves"
      class="space-y-4"
    >
      <span class="sr-only">Loading Discover shelves…</span>
      <section
        v-for="s in 2"
        :key="`disc-sk-${s}`"
        class="border border-border bg-card rounded-ui overflow-hidden"
      >
        <div class="border-b border-border bg-obi px-4 py-2.5 flex items-center justify-between">
          <div class="skeleton h-3 w-28 rounded" />
          <div class="skeleton h-3 w-14 rounded" />
        </div>
        <div class="flex gap-3 overflow-hidden p-3 sm:p-4">
          <div
            v-for="n in 7"
            :key="`disc-card-${s}-${n}`"
            class="w-[116px] sm:w-[144px] md:w-[156px] shrink-0 space-y-2"
          >
            <div class="skeleton aspect-[2/3] w-full rounded-ui" />
            <div class="skeleton h-3 w-4/5 rounded" />
            <div class="skeleton h-2.5 w-1/2 rounded" />
          </div>
        </div>
      </section>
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

    <!-- Focused Single-Shelf Full Grid View -->
    <section
      v-else-if="activeFocusedShelfDef"
      class="border border-border bg-card rounded-ui overflow-hidden"
    >
      <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-3.5 sm:px-4 py-2.5">
        <div class="flex items-center gap-2.5 min-w-0">
          <button
            type="button"
            class="inline-flex items-center gap-1 text-xs font-medium text-muted hover:text-fg cursor-pointer"
            @click="focusedShelf = null"
          >
            <ArrowLeft class="h-3.5 w-3.5" />
            <span>All Shelves</span>
          </button>
          <span class="text-border-strong" aria-hidden="true">/</span>
          <span class="micro-label truncate">{{ activeFocusedShelfDef.label }}</span>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <RouterLink
            v-if="activeFocusedShelfDef.id === 'watchlist' && plexStatus?.token_stale"
            to="/account/profile"
            class="inline-flex items-center gap-1 font-mono text-[11px] text-warn hover:underline"
          >
            <AlertTriangle class="h-3 w-3" />
            <span>Reconnect Plex</span>
          </RouterLink>
          <button
            v-else-if="activeFocusedShelfDef.id === 'watchlist' && plexStatus?.has_token"
            type="button"
            class="inline-flex items-center gap-1 border border-border bg-card px-2 py-0.5 font-mono text-[11px] text-fg hover:border-border-strong rounded-ui cursor-pointer"
            :disabled="syncingPlex"
            @click="handleSyncPlexWatchlist"
          >
            <RefreshCw class="h-3 w-3" :class="{ 'animate-spin': syncingPlex }" />
            <span>{{ syncingPlex ? 'Syncing…' : 'Sync Plex' }}</span>
          </button>
          <span class="font-mono text-[11px] tabular-nums text-muted">
            {{ filteredEntries(activeFocusedShelfDef.id).length }} titles
          </span>
        </div>
      </header>

      <div class="p-3 sm:p-4 space-y-4">
        <div
          v-if="shelfErrors[activeFocusedShelfDef.id]"
          role="alert"
          class="border border-err/40 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
        >
          {{ shelfErrors[activeFocusedShelfDef.id] }}
        </div>
        <div
          v-else-if="filteredEntries(activeFocusedShelfDef.id).length === 0"
          class="py-8 text-center text-xs text-muted font-mono"
        >
          No matching titles in this shelf.
        </div>
        <div v-else class="grid grid-cols-3 sm:grid-cols-4 md:grid-cols-5 lg:grid-cols-6 gap-2 sm:gap-3">
          <div
            v-for="entry in filteredEntries(activeFocusedShelfDef.id)"
            :key="`grid-${activeFocusedShelfDef.id}-${entry.media_type}-${entry.tmdb_id}`"
            class="relative"
          >
            <button
              type="button"
              :aria-label="entry.in_watchlist ? `Remove ${entry.title} from watchlist` : `Add ${entry.title} to watchlist`"
              class="absolute top-1.5 right-1.5 z-10 flex h-7 w-7 items-center justify-center rounded-full border backdrop-blur-sm cursor-pointer transition-colors"
              :class="
                entry.in_watchlist
                  ? 'border-accent bg-accent text-accent-fg'
                  : 'border-white/20 bg-black/60 text-white hover:bg-black/80'
              "
              @click="toggleBookmark(entry, $event)"
            >
              <BookmarkCheck v-if="entry.in_watchlist" class="h-3.5 w-3.5" />
              <Bookmark v-else class="h-3.5 w-3.5" />
            </button>
            <ObiPosterPlate
              :title="entry.title"
              :year="entry.release_date ? Number(entry.release_date.slice(0, 4)) : entry.year ?? null"
              :poster-url="entry.poster_url"
              :media-type="entry.media_type === 'tv' ? 'series' : 'movie'"
              :status="cardStatusTone(entry)"
              :versions="[
                {
                  label: cardActionLabel(entry),
                  status: cardStatusTone(entry),
                },
              ]"
              @select="handleCardSelect(entry)"
            />
          </div>
        </div>

        <div
          v-if="shelfHasMore[activeFocusedShelfDef.id] && !filterQuery.trim()"
          class="flex justify-center pt-1"
        >
          <button
            type="button"
            class="btn"
            :disabled="loadingMore"
            @click="loadMoreFocused"
          >
            <Loader2 v-if="loadingMore" class="h-3.5 w-3.5 animate-spin" />
            <span>{{ loadingMore ? 'Loading more…' : 'Load more' }}</span>
          </button>
        </div>
      </div>
    </section>

    <!-- Overview Mode: Horizontal Carousel Rails -->
    <div v-else class="space-y-4 sm:space-y-5">
      <section
        v-for="shelf in visibleShelves"
        :key="shelf.id"
        class="border border-border bg-card rounded-ui overflow-hidden"
      >
        <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 sm:px-4 py-2">
          <div class="flex items-center gap-2 min-w-0">
            <span class="micro-label truncate">{{ shelf.label }}</span>
            <span class="font-mono text-[11px] tabular-nums text-muted shrink-0">
              {{ filteredEntries(shelf.id).length }}
            </span>
          </div>

          <div class="flex items-center gap-1.5 shrink-0">
            <RouterLink
              v-if="shelf.id === 'watchlist' && plexStatus?.token_stale"
              to="/account/profile"
              class="inline-flex items-center gap-1 font-mono text-[11px] text-warn hover:underline mr-1"
            >
              <AlertTriangle class="h-3 w-3" />
              <span>Reconnect Plex</span>
            </RouterLink>
            <button
              v-else-if="shelf.id === 'watchlist' && plexStatus?.has_token"
              type="button"
              class="inline-flex items-center gap-1 border border-border bg-card px-2 py-0.5 font-mono text-[11px] text-fg hover:border-border-strong rounded-ui cursor-pointer mr-1"
              :disabled="syncingPlex"
              @click="handleSyncPlexWatchlist"
            >
              <RefreshCw class="h-3 w-3" :class="{ 'animate-spin': syncingPlex }" />
              <span>{{ syncingPlex ? 'Syncing…' : 'Sync Plex' }}</span>
            </button>
            <div class="hidden sm:flex items-center gap-1">
              <button
                type="button"
                class="flex h-6 w-6 items-center justify-center border border-border bg-card text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
                :aria-label="`Scroll ${shelf.label} left`"
                @click="scrollRail(shelf.id, -1)"
              >
                <ChevronLeft class="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                class="flex h-6 w-6 items-center justify-center border border-border bg-card text-muted hover:border-border-strong hover:text-fg rounded-ui cursor-pointer"
                :aria-label="`Scroll ${shelf.label} right`"
                @click="scrollRail(shelf.id, 1)"
              >
                <ChevronRight class="h-3.5 w-3.5" />
              </button>
            </div>
            <button
              type="button"
              class="px-2 py-0.5 font-mono text-[11px] font-medium text-accent hover:underline cursor-pointer"
              @click="focusedShelf = shelf.id"
            >
              See all →
            </button>
          </div>
        </header>

        <div class="p-3 sm:p-4">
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
          <div
            v-else
            :ref="(el) => setRailRef(shelf.id, el)"
            class="flex gap-2.5 sm:gap-3 overflow-x-auto snap-x snap-mandatory scroll-smooth pb-1"
          >
            <div
              v-for="entry in filteredEntries(shelf.id)"
              :key="`${shelf.id}-${entry.media_type}-${entry.tmdb_id}`"
              class="relative w-[116px] sm:w-[144px] md:w-[156px] lg:w-[164px] shrink-0 snap-start"
            >
              <button
                type="button"
                :aria-label="entry.in_watchlist ? `Remove ${entry.title} from watchlist` : `Add ${entry.title} to watchlist`"
                class="absolute top-1.5 right-1.5 z-10 flex h-7 w-7 items-center justify-center rounded-full border backdrop-blur-sm cursor-pointer transition-colors"
                :class="
                  entry.in_watchlist
                    ? 'border-accent bg-accent text-accent-fg'
                    : 'border-white/20 bg-black/60 text-white hover:bg-black/80'
                "
                @click="toggleBookmark(entry, $event)"
              >
                <BookmarkCheck v-if="entry.in_watchlist" class="h-3.5 w-3.5" />
                <Bookmark v-else class="h-3.5 w-3.5" />
              </button>
              <ObiPosterPlate
                :title="entry.title"
                :year="entry.release_date ? Number(entry.release_date.slice(0, 4)) : entry.year ?? null"
                :poster-url="entry.poster_url"
                :media-type="entry.media_type === 'tv' ? 'series' : 'movie'"
                :status="cardStatusTone(entry)"
                :versions="[
                  {
                    label: cardActionLabel(entry),
                    status: cardStatusTone(entry),
                  },
                ]"
                @select="handleCardSelect(entry)"
              />
            </div>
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

    <RequestMediaModal
      :open="requestModal.open"
      :media-type="requestModal.mediaType"
      :tmdb-id="requestModal.tmdbId"
      :title="requestModal.title"
      :year="requestModal.year"
      :poster-url="requestModal.posterUrl"
      :initial-in-watchlist="requestModal.inWatchlist"
      @close="requestModal.open = false"
      @requested="() => { void loadAll(); }"
      @watchlist-changed="() => { if (enabledShelves.includes('watchlist')) void loadShelf('watchlist', 1, loadSeq); }"
    />
  </div>
</template>

/**
 * Composable for Discover shelves, Plex Watchlist sync, and bookmark state (`DiscoverView.vue`).
 *
 * Owns shelf catalog loading, per-shelf pagination (`loadMoreFocused`), `loadSeq` stale-response
 * guards, local-storage shelf visibility preferences, optimistic watchlist bookmark toggling,
 * Plex sync status, and SSE refresh subscriptions (`watchlist.updated`, `request.created`,
 * `request.updated`). Does *not* own modal state or router navigation (handled by `DiscoverView.vue`).
 */
import { computed, onBeforeUnmount, ref } from 'vue';
import { useLocalStorage } from '@vueuse/core';
import {
  getAccountList,
  listAccountLists,
  setSharedListVisibility,
  updateAccountList,
} from '@/api/accountLists';
import {
  getDiscoverShelves,
  getDiscoverShelvesCatalog,
  type DiscoverEntryResponse,
} from '@/api/dashboard';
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

export type ShelfId = string;

export interface ShelfDef {
  id: ShelfId;
  label: string;
  import_list_id?: string | null;
  owner_scope?: string | null;
}

const DEFAULT_SHELVES: ShelfDef[] = [
  { id: 'watchlist', label: 'Your Watchlist' },
  { id: 'trending', label: 'Trending' },
  { id: 'digital', label: 'Digital / Streaming' },
  { id: 'theaters', label: 'In Theaters' },
  { id: 'physical', label: '4K Blu-ray / Physical' },
  { id: 'upcoming', label: 'Upcoming' },
  { id: 'tv', label: 'New TV' },
];

export function useDiscoverShelves(initialFilterQuery = '') {
  const auth = useAuthStore();
  const toasts = useToastStore();

  const allShelves = ref<ShelfDef[]>([...DEFAULT_SHELVES]);
  const storedBuiltinShelves = useLocalStorage<ShelfId[]>(
    'marquee.discover.shelves.v1',
    DEFAULT_SHELVES.map((s) => s.id),
  );
  const enabledShelves = ref<ShelfId[]>(
    storedBuiltinShelves.value.filter((id) => !id.startsWith('list:')),
  );
  let loadAbort: AbortController | null = null;
  let sseLoadTimer: ReturnType<typeof setTimeout> | null = null;
  let sseWatchlistTimer: ReturnType<typeof setTimeout> | null = null;
  let hasLoadedOnce = false;
  let unmounted = false;

  function persistBuiltinShelves(ids: ShelfId[]): void {
    storedBuiltinShelves.value = ids.filter((id) => !id.startsWith('list:'));
  }
  const hideOwned = ref(false);
  const filterQuery = ref(initialFilterQuery);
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

  const visibleShelves = computed(() =>
    allShelves.value.filter((s) => {
      if (!enabledShelves.value.includes(s.id)) return false;
      // Auto-hide Your Watchlist in overview mode when empty so it stays clutter-free.
      if (
        s.id === 'watchlist' &&
        focusedShelf.value !== 'watchlist' &&
        (shelfData.value.watchlist?.length ?? 0) === 0
      ) {
        return false;
      }
      return true;
    }),
  );

  const activeFocusedShelfDef = computed<ShelfDef | null>(() =>
    focusedShelf.value ? visibleShelves.value.find((s) => s.id === focusedShelf.value) ?? null : null,
  );

  function filteredEntries(id: ShelfId): DiscoverEntryResponse[] {
    const q = filterQuery.value.trim().toLowerCase();
    return (shelfData.value[id] ?? []).filter((entry) => {
      if (hideOwned.value && entry.in_library) return false;
      if (q && !entry.title.toLowerCase().includes(q)) return false;
      return true;
    });
  }

  function isCustomShelf(id: ShelfId): boolean {
    return id.startsWith('list:');
  }

  function toggleShelf(id: ShelfId): void {
    const current = enabledShelves.value;
    const def = allShelves.value.find((s) => s.id === id);
    if (current.includes(id)) {
      const prevAll = allShelves.value;
      const prevEnabled = current;
      const prevFocused = focusedShelf.value;
      enabledShelves.value = current.filter((x) => x !== id);
      persistBuiltinShelves(enabledShelves.value);
      if (focusedShelf.value === id) {
        focusedShelf.value = null;
      }
      if (def?.owner_scope === 'global' && def.import_list_id) {
        const listId = def.import_list_id;
        allShelves.value = allShelves.value.filter((s) => s.id !== id);
        void setSharedListVisibility(listId, true).catch((err) => {
          allShelves.value = prevAll;
          enabledShelves.value = prevEnabled;
          focusedShelf.value = prevFocused;
          toasts.error(errorMessage(err, 'Failed to hide server list.'));
        });
      } else if (def?.owner_scope === 'personal' && def.import_list_id) {
        const listId = def.import_list_id;
        allShelves.value = allShelves.value.filter((s) => s.id !== id);
        void getAccountList(listId)
          .then((existing) =>
            updateAccountList(listId, {
              name: existing.name,
              enabled: existing.enabled,
              action: existing.action === 'create_request' ? 'create_request' : 'browse_only',
              media_filter: existing.media_filter,
              config: existing.config,
              show_on_discover: false,
              discover_sort_order: existing.discover_sort_order,
              min_rating: existing.min_rating ?? null,
              min_year: existing.min_year ?? null,
              max_items_per_sync: Math.min(100, existing.max_items_per_sync),
              sync_interval_minutes: Math.max(60, existing.sync_interval_minutes),
            }),
          )
          .catch((err) => {
            allShelves.value = prevAll;
            enabledShelves.value = prevEnabled;
            focusedShelf.value = prevFocused;
            toasts.error(errorMessage(err, 'Failed to hide personal list.'));
          });
      }
    } else {
      enabledShelves.value = [...current, id];
      persistBuiltinShelves(enabledShelves.value);
      if (def?.owner_scope === 'global' && def.import_list_id) {
        void setSharedListVisibility(def.import_list_id, false).catch(() => {});
      }
      if ((shelfData.value[id]?.length ?? 0) === 0) {
        void loadShelf(id, 1);
      }
    }
  }

  async function restoreDefaultShelves(): Promise<void> {
    enabledShelves.value = DEFAULT_SHELVES.map((s) => s.id);
    persistBuiltinShelves(enabledShelves.value);
    focusedShelf.value = null;
    try {
      const overview = await listAccountLists();
      const hiddenShared = overview.shared_lists.filter((s) => s.hidden);
      await Promise.allSettled(
        hiddenShared.map((s) => setSharedListVisibility(s.id, false)),
      );
    } catch {
      // Best-effort unhide; still reload Discover catalog below.
    }
    await loadAll();
  }

  async function loadShelf(
    id: ShelfId,
    page = 1,
    seq = loadSeq,
    signal?: AbortSignal,
  ): Promise<void> {
    const nextErrors = { ...shelfErrors.value };
    delete nextErrors[id];
    shelfErrors.value = nextErrors;
    try {
      const items = await getDiscoverShelves({ shelf: id, page }, signal);
      if (signal?.aborted || seq !== loadSeq || unmounted) return;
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
      if (signal?.aborted || seq !== loadSeq || unmounted) return;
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
      await loadShelf(id, nextPage, loadSeq, loadAbort?.signal);
    } finally {
      loadingMore.value = false;
    }
  }

  async function runLoadAll(background: boolean): Promise<void> {
    if (loadAbort) loadAbort.abort();
    const controller = new AbortController();
    loadAbort = controller;
    const signal = controller.signal;
    const seq = ++loadSeq;
    if (!background || !hasLoadedOnce) {
      loading.value = true;
    }
    if (auth.hasPermission('system.settings')) {
      try {
        const meta = await getMetadataSettings();
        if (signal.aborted || seq !== loadSeq || unmounted) return;
        tmdbConfigured.value = meta.tmdb_mode ? meta.tmdb_mode !== 'disabled' : meta.has_tmdb_api_key;
      } catch {
        if (signal.aborted || seq !== loadSeq || unmounted) return;
        tmdbConfigured.value = null;
      }
    }
    try {
      const catalog = await getDiscoverShelvesCatalog(signal);
      if (signal.aborted || seq !== loadSeq || unmounted) return;
      if (catalog.length > 0) {
        allShelves.value = catalog.map((c) => ({
          id: c.id,
          label: c.label,
          import_list_id: c.import_list_id ?? null,
          owner_scope: c.owner_scope ?? null,
        }));
        // Built-in shelves remain localStorage-controlled; custom `list:*` shelves follow the
        // backend catalog as the single source of truth so Profile Show/Hide changes sync cleanly.
        const enabledBuiltins = enabledShelves.value.filter((id) => !isCustomShelf(id));
        const customIds = catalog.filter((c) => !c.builtin).map((c) => c.id);
        enabledShelves.value = Array.from(new Set([...enabledBuiltins, ...customIds]));
        persistBuiltinShelves(enabledBuiltins);
      }
    } catch {
      if (signal.aborted || seq !== loadSeq || unmounted) return;
      // Fall back to default shelves if catalog fails.
    }

    const toLoad = allShelves.value.filter((s) => {
      if (!enabledShelves.value.includes(s.id)) return false;
      if (tmdbConfigured.value === false && s.id !== 'watchlist' && !s.id.startsWith('list:')) {
        return false;
      }
      return true;
    });
    await Promise.all(toLoad.map((s) => loadShelf(s.id, 1, seq, signal)));
    if (signal.aborted || seq !== loadSeq || unmounted) return;
    // If non-admins hit TMDB-unconfigured errors on all TMDB shelves, collapse into the single notice.
    const tmdbShelfIds = toLoad
      .map((s) => s.id)
      .filter((id) => id !== 'watchlist' && !id.startsWith('list:'));
    if (
      tmdbConfigured.value === null &&
      tmdbShelfIds.length > 0 &&
      tmdbShelfIds.every((id) => {
        const msg = (shelfErrors.value[id] ?? '').toLowerCase();
        return msg.includes('tmdb') && (msg.includes('not configured') || msg.includes('disabled'));
      })
    ) {
      tmdbConfigured.value = false;
      for (const id of tmdbShelfIds) {
        delete shelfErrors.value[id];
      }
    }
    hasLoadedOnce = true;
    loading.value = false;
  }

  function loadAll(): Promise<void> {
    return runLoadAll(false);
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

  async function toggleBookmark(entry: DiscoverEntryResponse): Promise<void> {
    if (!auth.canWriteWatchlist) return;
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
      const status = await getAccountPlexStatus(loadAbort?.signal);
      if (!unmounted) plexStatus.value = status;
    } catch {
      if (!unmounted) plexStatus.value = null;
    }
  }

  async function handleSyncPlexWatchlist(): Promise<void> {
    if (!auth.canWriteWatchlist || syncingPlex.value) return;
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

  function scheduleAllReload(): void {
    if (sseLoadTimer !== null) clearTimeout(sseLoadTimer);
    sseLoadTimer = setTimeout(() => {
      sseLoadTimer = null;
      if (!unmounted) void runLoadAll(true);
    }, 350);
  }

  function scheduleWatchlistReload(): void {
    if (sseWatchlistTimer !== null) clearTimeout(sseWatchlistTimer);
    sseWatchlistTimer = setTimeout(() => {
      sseWatchlistTimer = null;
      if (unmounted) return;
      if (enabledShelves.value.includes('watchlist')) {
        void loadShelf('watchlist', 1, loadSeq, loadAbort?.signal);
      }
      void loadPlexStatus();
    }, 350);
  }

  onBeforeUnmount(() => {
    unmounted = true;
    if (sseLoadTimer !== null) {
      clearTimeout(sseLoadTimer);
      sseLoadTimer = null;
    }
    if (sseWatchlistTimer !== null) {
      clearTimeout(sseWatchlistTimer);
      sseWatchlistTimer = null;
    }
    if (loadAbort) {
      loadAbort.abort();
      loadAbort = null;
    }
  });

  useSseEvent('watchlist.updated', scheduleWatchlistReload);
  useSseEvent('request.created', scheduleAllReload);
  useSseEvent('request.updated', scheduleAllReload);

  return {
    allShelves,
    enabledShelves,
    visibleShelves,
    activeFocusedShelfDef,
    hideOwned,
    filterQuery,
    focusedShelf,
    loading,
    loadingMore,
    tmdbConfigured,
    plexStatus,
    syncingPlex,
    shelfErrors,
    shelfData,
    shelfHasMore,
    filteredEntries,
    toggleShelf,
    restoreDefaultShelves,
    loadMoreFocused,
    loadAll,
    toggleBookmark,
    loadPlexStatus,
    handleSyncPlexWatchlist,
  };
}

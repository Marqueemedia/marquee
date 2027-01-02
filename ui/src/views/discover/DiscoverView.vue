<script setup lang="ts">
/**
 * Discover view orchestrating TMDB, custom list, and personal Watchlist shelves.
 *
 * Delegates shelf fetching, pagination, bookmarking, Plex sync, and SSE updates to
 * `useDiscoverShelves.ts`, and shelf rendering to `DiscoverShelfSection.vue`.
 * Owns route deep-link handling (`?q=` / `?tmdb=`) and `AddMediaModal` seed state.
 */
import { computed, onMounted, ref, watch } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import { useI18n } from 'vue-i18n';
import {
  AlertTriangle,
  EyeOff,
  Loader2,
  RefreshCw,
  Search,
  SlidersHorizontal,
  Sparkles,
} from 'lucide-vue-next';
import DiscoverShelfSection from '@/components/discover/DiscoverShelfSection.vue';
import PersonalTasteShelves from '@/components/discover/PersonalTasteShelves.vue';
import LeavingSoonShelf from '@/components/retention/LeavingSoonShelf.vue';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import tmdbLogo from '@/assets/attributions/tmdb-blue-short.svg';
import CommandBar from '@/components/primitives/CommandBar.vue';
import {
  getPersonalTasteShelves,
  type DiscoverEntryResponse,
  type PersonalTasteShelfResponse,
} from '@/api/dashboard';
import type { MediaLookupResult } from '@/api/media';
import { useDiscoverShelves } from '@/composables/useDiscoverShelves';
import { useAuthStore } from '@/stores/auth';

const { t } = useI18n();
const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const canManage = computed(() => auth.hasPermission('library.manage') && auth.canWrite);
const canCreateRequests = computed(() => auth.canCreateRequests);

const customizeOpen = ref(false);
const tasteShelves = ref<PersonalTasteShelfResponse[]>([]);
const addModalOpen = ref(false);
const addSeed = ref<{
  mediaType?: 'movie' | 'series' | 'anime';
  query?: string;
  tmdbId?: number;
  selection?: MediaLookupResult;
}>({});

const {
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
} = useDiscoverShelves(typeof route.query.q === 'string' ? route.query.q : '');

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
  void router.push(`/discover/${mediaType}/${entry.tmdb_id}`);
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

async function loadTasteShelves(): Promise<void> {
  try {
    const res = await getPersonalTasteShelves();
    tasteShelves.value = res.shelves ?? [];
  } catch {
    tasteShelves.value = [];
  }
}

onMounted(async () => {
  await Promise.all([loadAll(), loadPlexStatus(), loadTasteShelves()]);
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
        <RouterLink to="/discover/matchmaker" class="btn">
          <Sparkles class="h-3.5 w-3.5" />
          <span>{{ t('discover.matchmaker.openButton') }}</span>
        </RouterLink>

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
        v-for="shelf in allShelves"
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
              ? 'TMDB metadata is disabled. Enable the Marquee Metadata Relay or add a TMDB API key in Settings to load Discover shelves.'
              : 'Discover shelves are unavailable until an administrator enables the Marquee Metadata Relay or configures a TMDB API key.'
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
    <DiscoverShelfSection
      v-else-if="activeFocusedShelfDef"
      :shelf="activeFocusedShelfDef"
      mode="grid"
      :entries="filteredEntries(activeFocusedShelfDef.id)"
      :error="shelfErrors[activeFocusedShelfDef.id]"
      :has-more="shelfHasMore[activeFocusedShelfDef.id]"
      :loading-more="loadingMore"
      :show-load-more="!filterQuery.trim()"
      :plex-status="plexStatus"
      :syncing-plex="syncingPlex"
      :can-manage="canManage"
      :can-create-requests="canCreateRequests"
      @back="focusedShelf = null"
      @select="handleCardSelect"
      @toggle-bookmark="toggleBookmark"
      @load-more="loadMoreFocused"
      @sync-plex="handleSyncPlexWatchlist"
    />

    <!-- Overview Mode: Horizontal Carousel Rails -->
    <div v-else class="space-y-4 sm:space-y-5">
      <LeavingSoonShelf v-if="auth.hasPermission('library.view')" />
      <PersonalTasteShelves
        :shelves="tasteShelves"
        :hide-owned="hideOwned"
        :filter-query="filterQuery"
        :can-manage="canManage"
        :can-create-requests="canCreateRequests"
        @select="handleCardSelect"
        @toggle-bookmark="toggleBookmark"
      />
      <DiscoverShelfSection
        v-for="shelf in visibleShelves"
        :key="shelf.id"
        :shelf="shelf"
        mode="rail"
        :entries="filteredEntries(shelf.id)"
        :error="shelfErrors[shelf.id]"
        :plex-status="plexStatus"
        :syncing-plex="syncingPlex"
        :can-manage="canManage"
        :can-create-requests="canCreateRequests"
        @focus="focusedShelf = $event"
        @select="handleCardSelect"
        @toggle-bookmark="toggleBookmark"
        @sync-plex="handleSyncPlexWatchlist"
      />
    </div>

    <footer
      data-discover-attribution
      class="pt-3 border-t border-border/60 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-[11px] text-muted"
    >
      <div class="flex flex-wrap items-center gap-2.5">
        <a
          href="https://www.themoviedb.org/"
          target="_blank"
          rel="noopener noreferrer"
          class="inline-flex items-center shrink-0 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent rounded-sm"
          aria-label="The Movie Database (TMDB)"
        >
          <img :src="tmdbLogo" alt="TMDB" class="h-3 w-auto" />
        </a>
        <span>
          This product uses the
          <a
            href="https://www.themoviedb.org/"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg"
          >TMDB</a>
          API but is not endorsed or certified by TMDB.
        </span>
      </div>
    </footer>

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

<script setup lang="ts">
/**
 * Movie collections overview and TMDB collection sync view (`/collections`).
 *
 * Uses `useAuthStore`, `useShellStore`, `useJobsStore`, and `useSseEvent` to browse collections,
 * monitor or add missing collection movies, and track collection sync jobs.
 * Route requires `library.view`; sync, monitoring, and add actions require `library.manage`.
 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { ChevronLeft, ChevronRight, Loader2, RefreshCw, Search } from 'lucide-vue-next';
import CollectionCard, {
  type CollectionSettingsPayload,
} from '@/components/collections/CollectionCard.vue';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import { toneColorVar } from '@/components/primitives/types';
import {
  getCollection,
  listCollections,
  syncCollection,
  syncCollections,
  updateCollection,
  upsertMovie,
  type CollectionPartResponse,
  type CollectionSummaryResponse,
  type MediaLookupResult,
} from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { createTarget } from '@/api/targets';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { sanitizeFolderName } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const jobs = useJobsStore();
const shell = useShellStore();
const canManage = computed(() => auth.hasPermission('library.manage') && auth.canWrite);
const canRequest = computed(() => auth.canCreateRequests && !canManage.value);

const loading = ref(true);
const syncingAll = ref(false);
const syncJobId = ref<string | null>(null);
const error = ref('');
const notice = ref('');
const page = ref(1);
const pageSize = 24;
const total = ref(0);
const collections = ref<CollectionSummaryResponse[]>([]);
const settingsOpenId = ref<string | null>(null);
const savingId = ref<string | null>(null);
const syncingId = ref<string | null>(null);
const addingMissingId = ref<string | null>(null);
let loadSeq = 0;

const filterMode = ref<'all' | 'monitored' | 'missing'>('all');
const searchQuery = ref('');
const profiles = ref<QualityProfileResponse[]>([]);

const addModalOpen = ref(false);
const addSeed = ref<{
  selection?: MediaLookupResult | null;
  libraryId?: string;
}>({});

const movieLibraries = computed(() => shell.libraries.filter((l) => l.media_type === 'movie'));

const filteredCollections = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  return collections.value.filter((c) => {
    if (filterMode.value === 'monitored' && !c.monitored) return false;
    if (filterMode.value === 'missing' && c.missing_count === 0) return false;
    if (q) {
      const inTitle = c.title.toLowerCase().includes(q);
      const inParts = (c.parts ?? []).some((p) => p.title.toLowerCase().includes(q));
      if (!inTitle && !inParts) return false;
    }
    return true;
  });
});

const hasActiveFilter = computed(
  () => filterMode.value !== 'all' || searchQuery.value.trim().length > 0,
);

const summaryStats = computed(() => {
  let monitored = 0;
  let missing = 0;
  for (const c of filteredCollections.value) {
    if (c.monitored) monitored += 1;
    missing += c.missing_count;
  }
  return { monitored, missing };
});

const commandBarMetrics = computed(() => {
  const scopeSuffix = totalPages.value > 1 ? ' on page' : '';
  const countMetric = hasActiveFilter.value
    ? `${filteredCollections.value.length} matching${scopeSuffix} (${total.value} total)`
    : `${total.value} collections`;
  return [
    { label: countMetric },
    { label: `${summaryStats.value.monitored} monitored${scopeSuffix}`, tone: 'ok' as const },
    {
      label: `${summaryStats.value.missing} missing movies${scopeSuffix}`,
      tone: summaryStats.value.missing > 0 ? ('warn' as const) : ('ok' as const),
    },
  ];
});

const totalPages = computed(() => Math.max(1, Math.ceil(total.value / pageSize)));

const isCollectionSyncRunning = computed(() => {
  if (syncingAll.value) return true;
  const tracked = jobs.get(syncJobId.value);
  return tracked?.state === 'running';
});

async function loadPage(): Promise<void> {
  const seq = ++loadSeq;
  loading.value = true;
  error.value = '';
  try {
    const res = await listCollections({ page: page.value, page_size: pageSize });
    if (seq !== loadSeq) return;
    collections.value = res.items;
    total.value = res.total;

    const focusId = route.query.id ? String(route.query.id) : null;
    if (focusId && res.items.some((c) => String(c.id) === focusId)) {
      await nextTick();
      if (seq !== loadSeq) return;
      const el = document.getElementById(`collection-${focusId}`);
      el?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    }
  } catch (err) {
    if (seq !== loadSeq) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load collections.';
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

async function handleSyncAll(): Promise<void> {
  if (!canManage.value || isCollectionSyncRunning.value) return;
  syncingAll.value = true;
  error.value = '';
  notice.value = '';
  try {
    const res = await syncCollections();
    const id = String(res.job_id);
    syncJobId.value = id;
    jobs.track(id, 'collection_sync');
    notice.value = `Collection discovery & sync queued (job #${id}). Collections will refresh automatically when finished.`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to start collection sync.';
  } finally {
    syncingAll.value = false;
  }
}

async function handleSyncOne(col: CollectionSummaryResponse): Promise<void> {
  if (!canManage.value || syncingId.value) return;
  const id = String(col.id);
  syncingId.value = id;
  error.value = '';
  notice.value = '';
  try {
    const updated = await syncCollection(id);
    collections.value = collections.value.map((x) => (String(x.id) === id ? updated.summary : x));
    notice.value = `Synced "${updated.summary.title}" (${updated.summary.part_count} movies).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to sync collection from TMDB.';
  } finally {
    syncingId.value = null;
  }
}

async function toggleMonitor(c: CollectionSummaryResponse): Promise<void> {
  if (!canManage.value || savingId.value) return;
  const id = String(c.id);
  savingId.value = id;
  error.value = '';
  try {
    const updated = await updateCollection(id, { monitored: !c.monitored });
    collections.value = collections.value.map((x) => (String(x.id) === id ? updated.summary : x));
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to update collection.';
  } finally {
    savingId.value = null;
  }
}

async function saveSettings(c: CollectionSummaryResponse, payload: CollectionSettingsPayload): Promise<void> {
  if (!canManage.value || savingId.value) return;
  const id = String(c.id);
  savingId.value = id;
  error.value = '';
  try {
    const updated = await updateCollection(id, payload);
    collections.value = collections.value.map((x) => (String(x.id) === id ? updated.summary : x));
    settingsOpenId.value = null;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save collection settings.';
  } finally {
    savingId.value = null;
  }
}

let isUnmounted = false;
onBeforeUnmount(() => {
  isUnmounted = true;
});

async function handleAddAllMissing(col: CollectionSummaryResponse): Promise<void> {
  if (!canManage.value || addingMissingId.value) return;
  const id = String(col.id);
  const lib =
    movieLibraries.value.find((l) => String(l.id) === String(col.library_id)) ??
    movieLibraries.value[0];
  const rootFolder =
    lib?.root_folders.find((rf) => String(rf.id) === String(col.root_folder_id)) ??
    lib?.root_folders[0];
  if (!lib || !rootFolder) {
    error.value = 'Configure a movie library with a root folder before adding missing collection movies.';
    return;
  }

  addingMissingId.value = id;
  error.value = '';
  notice.value = '';
  let added = 0;
  try {
    const missingParts = (col.parts ?? []).filter((p) => !p.media_item_id && !p.excluded);
    for (const part of missingParts) {
      if (isUnmounted) break;
      const created = await upsertMovie({
        title: part.title,
        year: part.year ?? undefined,
        poster_url: part.poster_url ?? undefined,
        collection_id: col.id,
        external_ids: [{ provider: 'tmdb_movie', external_id: String(part.tmdb_movie_id) }],
        aliases: [],
        genres: [],
        synced_now: false,
      });
      await createTarget(String(created.id), {
        library_id: String(lib.id),
        root_folder_id: String(rootFolder.id),
        label: 'Default',
        folder_path: sanitizeFolderName(part.title, part.year),
        quality_profile_id: col.quality_profile_id
          ? String(col.quality_profile_id)
          : lib.default_quality_profile_id
            ? String(lib.default_quality_profile_id)
            : null,
        monitored: true,
        monitor_preset: 'all',
        minimum_availability: col.minimum_availability,
        use_season_folders: false,
        source_kind: 'collection',
        tag_ids: [],
        inherit_library_defaults: !col.quality_profile_id,
        search_on_add: col.search_on_add,
      });
      added += 1;
    }
    if (!isUnmounted) {
      const suffix = col.search_on_add ? ' and queued background search.' : '.';
      notice.value = `Added ${added} missing movie(s) from "${col.title}"${suffix}`;
    }
  } catch (err) {
    if (!isUnmounted) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to add missing collection movies.';
    }
  } finally {
    if (added > 0 && !isUnmounted) {
      try {
        const refreshed = await getCollection(id);
        collections.value = collections.value.map((x) => (String(x.id) === id ? refreshed.summary : x));
      } catch {
        // Non-fatal refresh error
      }
    }
    addingMissingId.value = null;
  }
}

function handlePartClick(part: CollectionPartResponse, col: CollectionSummaryResponse): void {
  if (part.media_item_id) {
    void router.push(`/media/${part.media_item_id}`);
    return;
  }
  if (part.excluded) return;
  if (canManage.value) {
    addSeed.value = {
      selection: {
        media_type: 'movie',
        title: part.title,
        year: part.year ?? null,
        overview: null,
        poster_url: part.poster_url ?? null,
        tmdb_id: part.tmdb_movie_id,
        tvdb_id: null,
        imdb_id: null,
        local_media_item_id: null,
      },
      libraryId: col.library_id ? String(col.library_id) : undefined,
    };
    addModalOpen.value = true;
    return;
  }
  void router.push(`/discover/movie/${part.tmdb_movie_id}`);
}

useSseEvent('job.completed', (ev) => {
  if (ev.kind === 'collection_sync') {
    syncJobId.value = null;
    notice.value = `Collection sync finished (job #${ev.job_id}).`;
    void loadPage();
  }
});

useSseEvent('job.failed', (ev) => {
  if (ev.kind === 'collection_sync') {
    syncJobId.value = null;
    error.value = ev.error || `Collection sync failed (job #${ev.job_id}).`;
  }
});

watch(page, () => void loadPage());

onMounted(() => {
  void loadPage();
  void listQualityProfiles()
    .then((p) => (profiles.value = p))
    .catch(() => {});
});
</script>

<template>
  <div class="space-y-4 min-w-0">
    <!-- Clean Structured Collections Toolbar (Desktop single bar / Mobile 2-row) -->
    <section class="border-b border-border pb-3 space-y-2.5 min-w-0">
      <!-- Desktop Unified Bar (md+) -->
      <div class="hidden md:flex flex-wrap items-center justify-between gap-3 min-w-0">
        <div class="flex flex-wrap items-center gap-2.5 min-w-0">
          <!-- Segmented Filter Tabs -->
          <div
            class="inline-flex items-center border border-border bg-card rounded-ui p-0.5"
            role="group"
            aria-label="Collection filter"
          >
            <button
              v-for="mode in (['all', 'monitored', 'missing'] as const)"
              :key="mode"
              type="button"
              class="h-7 px-2.5 text-xs font-medium capitalize rounded-[3px] transition-colors cursor-pointer"
              :class="
                filterMode === mode
                  ? 'bg-accent text-accent-fg shadow-2xs'
                  : 'text-muted hover:text-fg hover:bg-obi/60'
              "
              @click="filterMode = mode"
            >
              {{ mode }}
            </button>
          </div>

          <div class="relative w-60 lg:w-72">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted" />
            <input
              v-model="searchQuery"
              type="search"
              aria-label="Filter collections or movies"
              class="h-8 w-full border border-border bg-card pl-8 pr-2.5 text-base lg:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
              placeholder="Filter collections or movies…"
            />
          </div>

          <!-- Clean Typographic Metrics -->
          <div class="hidden xl:inline-flex items-center gap-2 pl-1 font-mono text-[11px] tabular-nums text-muted">
            <template v-for="(metric, idx) in commandBarMetrics" :key="`${metric.label}-${idx}`">
              <span v-if="idx > 0" class="text-border-strong" aria-hidden="true">·</span>
              <span class="inline-flex items-center gap-1.5">
                <span
                  v-if="metric.tone"
                  class="h-1.5 w-1.5 rounded-full shrink-0"
                  :style="{ backgroundColor: toneColorVar(metric.tone) }"
                />
                <span>{{ metric.label }}</span>
              </span>
            </template>
          </div>
        </div>

        <div class="flex items-center gap-1.5 shrink-0">
          <button
            v-if="canManage"
            type="button"
            class="inline-flex h-8 items-center gap-1.5 bg-accent px-3 text-xs font-semibold text-accent-fg rounded-ui hover:opacity-95 transition-opacity cursor-pointer disabled:opacity-50"
            :disabled="isCollectionSyncRunning || loading"
            @click="handleSyncAll"
          >
            <Loader2 v-if="isCollectionSyncRunning" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span>Sync Collections</span>
          </button>
          <button
            type="button"
            class="inline-flex h-8 items-center gap-1.5 border border-border bg-card px-2.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui transition-colors cursor-pointer disabled:opacity-50"
            :disabled="loading"
            @click="loadPage"
          >
            <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span>Refresh</span>
          </button>
        </div>
      </div>

      <!-- Mobile 2-Row Compact Toolbar (< md) -->
      <div class="md:hidden space-y-2 min-w-0">
        <!-- Row 1: Search + Sync + Refresh -->
        <div class="flex items-center gap-1.5 min-w-0">
          <div class="relative flex-1 min-w-0">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted" />
            <input
              v-model="searchQuery"
              type="search"
              aria-label="Filter collections or movies"
              class="h-10 w-full border border-border bg-card pl-8 pr-2.5 text-base text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
              placeholder="Filter collections…"
            />
          </div>

          <button
            v-if="canManage"
            type="button"
            class="inline-flex h-10 shrink-0 items-center gap-1.5 bg-accent px-3 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50"
            aria-label="Sync Collections"
            :disabled="isCollectionSyncRunning || loading"
            @click="handleSyncAll"
          >
            <Loader2 v-if="isCollectionSyncRunning" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span>Sync</span>
          </button>

          <button
            type="button"
            class="inline-flex h-10 w-10 shrink-0 items-center justify-center border border-border bg-card text-fg rounded-ui cursor-pointer disabled:opacity-50"
            aria-label="Refresh collections"
            :disabled="loading"
            @click="loadPage"
          >
            <Loader2 v-if="loading" class="h-4 w-4 animate-spin" />
            <RefreshCw v-else class="h-4 w-4" />
          </button>
        </div>

        <!-- Row 2: Segmented Status Tabs + Compact Stats -->
        <div class="flex items-center justify-between gap-2 min-w-0">
          <div
            class="inline-flex items-center border border-border bg-card rounded-ui p-0.5 shrink-0"
            role="group"
            aria-label="Collection filter"
          >
            <button
              v-for="mode in (['all', 'monitored', 'missing'] as const)"
              :key="`m-${mode}`"
              type="button"
              class="h-7 px-2.5 text-xs font-medium capitalize rounded-[3px] transition-colors cursor-pointer"
              :class="
                filterMode === mode
                  ? 'bg-accent text-accent-fg shadow-2xs'
                  : 'text-muted hover:text-fg'
              "
              @click="filterMode = mode"
            >
              {{ mode }}
            </button>
          </div>

          <span class="font-mono text-[11px] tabular-nums text-muted truncate">
            {{ total }} total<template v-if="summaryStats.missing > 0"> · {{ summaryStats.missing }} missing</template>
          </span>
        </div>
      </div>
    </section>

    <p v-if="notice" class="alert alert-ok font-mono text-xs" role="status">{{ notice }}</p>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div
      v-if="loading && collections.length === 0"
      class="border border-border bg-card rounded-ui py-12 flex items-center justify-center gap-2 text-xs font-mono text-muted"
    >
      <Loader2 class="h-4 w-4 animate-spin text-accent" />
      <span>Loading collections…</span>
    </div>

    <div
      v-else-if="filteredCollections.length === 0"
      class="border border-dashed border-border rounded-ui py-12 px-4 text-center space-y-2 text-sm text-muted"
    >
      <template v-if="total === 0">
        <p v-if="canManage">
          No movie collections discovered yet. Scan or add TMDB-matched movies, then click
          <strong class="text-fg">Sync Collections</strong> to discover franchises from your library.
        </p>
        <p v-else>
          No movie collections are available yet.
        </p>
        <button
          v-if="canManage"
          type="button"
          class="btn btn-primary mt-2"
          :disabled="isCollectionSyncRunning || loading"
          @click="handleSyncAll"
        >
          <Loader2 v-if="isCollectionSyncRunning" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Sync Collections</span>
        </button>
      </template>
      <p v-else>No collections match the current filter.</p>
    </div>

    <div v-else class="space-y-4">
      <CollectionCard
        v-for="col in filteredCollections"
        :key="String(col.id)"
        :collection="col"
        :movie-libraries="movieLibraries"
        :profiles="profiles"
        :can-manage="canManage"
        :can-request="canRequest"
        :settings-open="settingsOpenId === String(col.id)"
        :saving="savingId === String(col.id)"
        :syncing="syncingId === String(col.id)"
        :adding-missing="addingMissingId === String(col.id)"
        @toggle-settings="settingsOpenId = settingsOpenId === String(col.id) ? null : String(col.id)"
        @toggle-monitor="toggleMonitor(col)"
        @save-settings="(payload) => saveSettings(col, payload)"
        @sync-one="handleSyncOne(col)"
        @add-all-missing="handleAddAllMissing(col)"
        @select-part="(part) => handlePartClick(part, col)"
      />
    </div>

    <div v-if="totalPages > 1" class="flex items-center justify-between gap-2 pt-2">
      <button type="button" class="btn btn-sm" :disabled="page <= 1" @click="page -= 1">
        <ChevronLeft class="h-3.5 w-3.5" />
        <span>Previous</span>
      </button>
      <span class="font-mono text-xs tabular-nums text-muted">Page {{ page }} / {{ totalPages }}</span>
      <button type="button" class="btn btn-sm" :disabled="page >= totalPages" @click="page += 1">
        <span>Next</span>
        <ChevronRight class="h-3.5 w-3.5" />
      </button>
    </div>

    <AddMediaModal
      :open="addModalOpen"
      media-type="movie"
      :initial-selection="addSeed.selection ?? null"
      :library-id="addSeed.libraryId ?? null"
      @close="addModalOpen = false"
      @added="() => { addModalOpen = false; void loadPage(); }"
    />
  </div>
</template>

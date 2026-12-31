<script setup lang="ts">
/**
 * Wanted missing and cutoff-unmet media view (`/wanted`).
 *
 * Uses `useAuthStore` and `useShellStore` with `InteractiveReleasePickerModal` for automatic
 * and interactive release searches across missing and upgrade-eligible targets.
 * Route requires `library.view`; search and grab actions require `library.manage` / `queue.manage`.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import { ChevronLeft, ChevronRight, Loader2, RefreshCw, Search, Zap } from 'lucide-vue-next';
import InteractiveReleasePickerModal from '@/components/media/InteractiveReleasePickerModal.vue';
import SubtitleManagerModal from '@/components/media/SubtitleManagerModal.vue';
import CommandBar from '@/components/primitives/CommandBar.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import { automaticSearch } from '@/api/acquisition';
import {
  getWantedCutoff,
  getWantedMissing,
  type WantedItemResponse,
} from '@/api/dashboard';
import { getMedia, type EpisodeResponse } from '@/api/media';
import {
  COMMON_SUBTITLE_LANGUAGES,
  getWantedSubtitles,
  searchWantedSubtitles,
  type SubtitleWantedItemResponse,
} from '@/api/subtitles';
import { ApiClientError } from '@/lib/api';
import { episodeCode, formatDate } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';

const auth = useAuthStore();
const jobsStore = useJobsStore();
const shell = useShellStore();
const canInteractiveSearch = computed(() => auth.hasPermission('library.manage'));
const canManageSubtitles = computed(() => auth.hasPermission('library.manage') && auth.canWrite);
const canSearchQueue = computed(
  () =>
    auth.hasPermission('library.manage') &&
    auth.hasPermission('queue.manage') &&
    auth.canWrite,
);

const activeTab = ref<'missing' | 'cutoff' | 'subtitles'>('missing');
const mediaTypeFilter = ref<'all' | 'movie' | 'series' | 'anime'>('all');
const libraryFilter = ref('all');
const includeUnreleased = ref(false);
const languageFilter = ref('');
const page = ref(1);
const pageSize = 25;

const loading = ref(true);
const error = ref('');
const items = ref<WantedItemResponse[]>([]);
const subtitleItems = ref<SubtitleWantedItemResponse[]>([]);
const total = ref(0);
const missingTotal = ref<number | null>(null);
const cutoffTotal = ref<number | null>(null);
const subtitlesTotal = ref<number | null>(null);

const selectedKeys = ref<Set<string>>(new Set());
const selectedSubtitleFileIds = ref<Set<string>>(new Set());
const batchProgress = ref<{ current: number; total: number } | null>(null);
const searchingSubtitles = ref(false);
const rowSearchingKey = ref<string | null>(null);
const rowSearchingSubFileId = ref<string | null>(null);
const interactiveTarget = ref<WantedItemResponse | null>(null);
const subtitleManagerTarget = ref<SubtitleWantedItemResponse | null>(null);
const interactiveEpisodes = ref<EpisodeResponse[]>([]);
let interactiveEpisodesSeq = 0;
const feedback = ref('');

const interactiveScopeLabel = computed(() => {
  const t = interactiveTarget.value;
  if (!t || t.season_number == null || t.episode_number == null) return null;
  return episodeCode(t.season_number, t.episode_number);
});

function openInteractiveSearch(item: WantedItemResponse): void {
  if (!canInteractiveSearch.value) return;
  interactiveTarget.value = item;
  interactiveEpisodes.value = [];
  const seq = ++interactiveEpisodesSeq;
  if (item.media_type !== 'movie') {
    void getMedia(String(item.media_item_id))
      .then((detail) => {
        if (!isUnmounted && seq === interactiveEpisodesSeq) {
          interactiveEpisodes.value = detail.seasons.flatMap((s) => s.episodes);
        }
      })
      .catch(() => {});
  }
}

function closeInteractiveSearch(): void {
  interactiveEpisodesSeq += 1;
  interactiveTarget.value = null;
  interactiveEpisodes.value = [];
}

function handleInteractiveGrabbed(): void {
  const title = interactiveTarget.value?.title;
  feedback.value = title
    ? `Release grabbed for "${title}".`
    : 'Release sent to download client.';
  void loadPage();
}

function itemKey(item: WantedItemResponse): string {
  return `${item.version_target_id}:${item.episode_id ?? 'title'}`;
}

const filteredItems = computed(() =>
  items.value.filter((item) => {
    if (mediaTypeFilter.value !== 'all' && item.media_type !== mediaTypeFilter.value) return false;
    if (libraryFilter.value !== 'all' && String(item.library_id) !== libraryFilter.value) return false;
    return true;
  }),
);

const allOnPageSelected = computed(
  () =>
    filteredItems.value.length > 0 &&
    filteredItems.value.every((item) => selectedKeys.value.has(itemKey(item))),
);

const allSubtitlesSelected = computed(
  () =>
    subtitleItems.value.length > 0 &&
    subtitleItems.value.every((item) => selectedSubtitleFileIds.value.has(String(item.media_file_id))),
);

const totalPages = computed(() => Math.max(1, Math.ceil(total.value / pageSize)));

const tabs = computed(() => [
  { id: 'missing', label: 'Missing', count: missingTotal.value ?? undefined, tone: 'err' as const },
  { id: 'cutoff', label: 'Cutoff Unmet', count: cutoffTotal.value ?? undefined, tone: 'warn' as const },
  { id: 'subtitles', label: 'Missing Subtitles', count: subtitlesTotal.value ?? undefined, tone: 'info' as const },
]);

let loadSeq = 0;

async function loadPage(): Promise<void> {
  const seq = ++loadSeq;
  const tab = activeTab.value;
  loading.value = true;
  error.value = '';
  try {
    if (tab === 'subtitles') {
      const res = await getWantedSubtitles({
        page: page.value,
        page_size: pageSize,
        library_id: libraryFilter.value !== 'all' ? libraryFilter.value : undefined,
        media_type: mediaTypeFilter.value !== 'all' ? mediaTypeFilter.value : undefined,
        language: languageFilter.value || undefined,
      });
      if (seq !== loadSeq) return;
      subtitleItems.value = res.items;
      total.value = res.total;
      subtitlesTotal.value = res.total;
      selectedSubtitleFileIds.value = new Set();
      return;
    }
    const parsedLibId = libraryFilter.value !== 'all' ? Number(libraryFilter.value) : NaN;
    const query = {
      page: page.value,
      page_size: pageSize,
      library_id: Number.isFinite(parsedLibId) ? parsedLibId : undefined,
      media_type: mediaTypeFilter.value !== 'all' ? mediaTypeFilter.value : undefined,
      include_unreleased: includeUnreleased.value || undefined,
    };
    const res =
      tab === 'missing'
        ? await getWantedMissing(query)
        : await getWantedCutoff(query);
    if (seq !== loadSeq) return;
    items.value = res.items;
    total.value = res.total;
    if (tab === 'missing') missingTotal.value = res.total;
    else cutoffTotal.value = res.total;
    selectedKeys.value = new Set();
  } catch (err) {
    if (seq !== loadSeq) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load wanted list.';
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

watch([activeTab, libraryFilter, mediaTypeFilter, includeUnreleased], () => {
  if (page.value !== 1) {
    page.value = 1;
    return;
  }
  void loadPage();
});

watch(languageFilter, () => {
  if (activeTab.value !== 'subtitles') return;
  if (page.value !== 1) {
    page.value = 1;
    return;
  }
  void loadPage();
});

watch(page, () => void loadPage());

let isUnmounted = false;
onBeforeUnmount(() => {
  isUnmounted = true;
});

onMounted(() => {
  void loadPage();
  // Seed the inactive tabs' counts in background without overwriting a newer filtered total.
  const seededAt = loadSeq;
  void getWantedCutoff({ page: 1, page_size: 1 })
    .then((r) => {
      if (!isUnmounted && seededAt === loadSeq && cutoffTotal.value === null) {
        cutoffTotal.value = r.total;
      }
    })
    .catch(() => {});
  void getWantedSubtitles({ page: 1, page_size: 1 })
    .then((r) => {
      if (!isUnmounted && seededAt === loadSeq && subtitlesTotal.value === null) {
        subtitlesTotal.value = r.total;
      }
    })
    .catch(() => {});
});

function toggleAll(): void {
  if (allOnPageSelected.value) {
    selectedKeys.value = new Set();
  } else {
    selectedKeys.value = new Set(filteredItems.value.map(itemKey));
  }
}

function toggleOne(item: WantedItemResponse): void {
  const key = itemKey(item);
  const next = new Set(selectedKeys.value);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  selectedKeys.value = next;
}

function toggleAllSubtitles(): void {
  if (allSubtitlesSelected.value) {
    selectedSubtitleFileIds.value = new Set();
  } else {
    selectedSubtitleFileIds.value = new Set(
      subtitleItems.value.map((i) => String(i.media_file_id)),
    );
  }
}

function toggleOneSubtitle(fileId: string): void {
  const next = new Set(selectedSubtitleFileIds.value);
  if (next.has(fileId)) next.delete(fileId);
  else next.add(fileId);
  selectedSubtitleFileIds.value = next;
}

async function searchSingleSubtitle(item: SubtitleWantedItemResponse): Promise<void> {
  if (!canManageSubtitles.value || rowSearchingSubFileId.value || searchingSubtitles.value) return;
  const fid = String(item.media_file_id);
  rowSearchingSubFileId.value = fid;
  feedback.value = '';
  error.value = '';
  try {
    const res = await searchWantedSubtitles([fid]);
    for (const jid of res.job_ids) jobsStore.track(String(jid), 'subtitle_post_import');
    feedback.value = `Queued subtitle search for "${item.title}".`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Subtitle search failed.';
  } finally {
    rowSearchingSubFileId.value = null;
  }
}

async function searchSelectedSubtitles(): Promise<void> {
  if (!canManageSubtitles.value || searchingSubtitles.value) return;
  const fileIds = Array.from(selectedSubtitleFileIds.value);
  if (fileIds.length === 0) return;
  searchingSubtitles.value = true;
  feedback.value = '';
  error.value = '';
  try {
    const res = await searchWantedSubtitles(fileIds);
    for (const jid of res.job_ids) jobsStore.track(String(jid), 'subtitle_post_import');
    selectedSubtitleFileIds.value = new Set();
    feedback.value = `Queued subtitle search for ${res.job_ids.length} file(s).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to queue subtitle searches.';
  } finally {
    searchingSubtitles.value = false;
  }
}

async function searchSingle(item: WantedItemResponse): Promise<void> {
  if (!canSearchQueue.value || rowSearchingKey.value || batchProgress.value) return;
  const key = itemKey(item);
  rowSearchingKey.value = key;
  feedback.value = '';
  error.value = '';
  try {
    const res = await automaticSearch({
      version_target_id: String(item.version_target_id),
      season: item.season_number ?? undefined,
      episode: item.episode_number ?? undefined,
    });
    const accepted = res.releases.filter((r) => r.accepted).length;
    const grabbed = res.grabbed ?? 0;
    const delayed = res.delayed ?? 0;
    const grabErrors = res.grab_errors?.length ?? 0;
    const parts = [
      `Searched "${item.title}": ${accepted}/${res.releases.length} acceptable`,
      `${grabbed} grabbed`,
      `${delayed} delayed`,
    ];
    if (grabErrors > 0) parts.push(`${grabErrors} grab error(s)`);
    feedback.value = `${parts.join(', ')}.`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Search failed.';
  } finally {
    rowSearchingKey.value = null;
  }
}

async function searchSelected(): Promise<void> {
  if (!canSearchQueue.value || batchProgress.value) return;
  const chosen = filteredItems.value.filter((i) => selectedKeys.value.has(itemKey(i)));
  if (chosen.length === 0) return;

  batchProgress.value = { current: 0, total: chosen.length };
  feedback.value = '';
  error.value = '';
  let ok = 0;
  let failed = 0;
  let totalGrabbed = 0;
  let totalDelayed = 0;
  let totalGrabErrors = 0;
  for (const item of chosen) {
    if (isUnmounted) break;
    batchProgress.value = { current: batchProgress.value.current + 1, total: chosen.length };
    try {
      const res = await automaticSearch({
        version_target_id: String(item.version_target_id),
        season: item.season_number ?? undefined,
        episode: item.episode_number ?? undefined,
      });
      ok += 1;
      totalGrabbed += res.grabbed ?? 0;
      totalDelayed += res.delayed ?? 0;
      totalGrabErrors += res.grab_errors?.length ?? 0;
    } catch {
      failed += 1;
    }
  }
  batchProgress.value = null;
  if (isUnmounted) return;
  if (failed > 0) {
    error.value = `${failed} of ${chosen.length} search request(s) failed.`;
  }
  if (ok > 0) {
    const parts = [
      `Batch search completed for ${ok}/${chosen.length} item(s)`,
      `${totalGrabbed} grabbed`,
      `${totalDelayed} delayed`,
    ];
    if (totalGrabErrors > 0) parts.push(`${totalGrabErrors} grab error(s)`);
    feedback.value = `${parts.join(', ')}.`;
  }
}
</script>

<template>
  <div class="space-y-4 min-w-0">
    <CommandBar :metrics="[{ label: `${total} items` }]">
      <template #actions>
        <button
          v-if="activeTab === 'subtitles' && canManageSubtitles"
          type="button"
          data-wanted-subtitles-bulk-btn
          class="btn btn-primary"
          :disabled="selectedSubtitleFileIds.size === 0 || searchingSubtitles"
          @click="searchSelectedSubtitles"
        >
          <Loader2 v-if="searchingSubtitles" class="h-3.5 w-3.5 animate-spin" />
          <Zap v-else class="h-3.5 w-3.5" />
          <span>Search Missing ({{ selectedSubtitleFileIds.size }})</span>
        </button>

        <button
          v-else-if="activeTab !== 'subtitles' && canSearchQueue"
          type="button"
          class="btn btn-primary"
          :disabled="selectedKeys.size === 0 || Boolean(batchProgress)"
          @click="searchSelected"
        >
          <Loader2 v-if="batchProgress" class="h-3.5 w-3.5 animate-spin" />
          <Zap v-else class="h-3.5 w-3.5" />
          <span v-if="batchProgress">
            Searching {{ batchProgress.current }} / {{ batchProgress.total }}…
          </span>
          <span v-else>Search Selected ({{ selectedKeys.size }})</span>
        </button>

        <button type="button" class="btn" :disabled="loading" @click="loadPage">
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Refresh</span>
        </button>
      </template>
    </CommandBar>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Wanted sections" />

    <!-- Filters -->
    <div class="flex flex-wrap items-center justify-between gap-2.5">
      <div class="flex flex-wrap items-center gap-1.5">
        <button
          v-for="mt in (['all', 'movie', 'series', 'anime'] as const)"
          :key="mt"
          type="button"
          class="px-2.5 py-1 text-xs font-mono uppercase border rounded-ui cursor-pointer"
          :class="
            mediaTypeFilter === mt
              ? 'border-border-strong bg-obi text-fg font-semibold'
              : 'border-border bg-card text-muted hover:text-fg'
          "
          @click="mediaTypeFilter = mt"
        >
          {{ mt }}
        </button>
      </div>

      <div class="flex flex-wrap items-center gap-3">
        <select
          v-if="activeTab === 'subtitles'"
          v-model="languageFilter"
          data-wanted-subtitles-lang
          class="field w-auto max-w-full min-w-0 text-base sm:text-sm"
          aria-label="Filter by subtitle language"
        >
          <option value="">All Languages</option>
          <option v-for="lang in COMMON_SUBTITLE_LANGUAGES" :key="lang.code" :value="lang.code">
            {{ lang.label }}
          </option>
        </select>

        <label v-else class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="includeUnreleased" type="checkbox" class="accent-[var(--accent)]" />
          <span>Include Unreleased</span>
        </label>

        <select
          v-model="libraryFilter"
          class="field w-auto max-w-full min-w-0 text-base sm:text-sm"
          aria-label="Filter by library"
        >
          <option value="all">All Libraries</option>
          <option v-for="lib in shell.libraries" :key="String(lib.id)" :value="String(lib.id)">
            {{ lib.name }}
          </option>
        </select>
      </div>
    </div>

    <p v-if="feedback" class="alert alert-ok font-mono text-xs" role="status">{{ feedback }}</p>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <!-- Missing Subtitles Ledger -->
    <template v-if="activeTab === 'subtitles'">
      <div
        v-if="!loading && subtitleItems.length === 0"
        class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
      >
        No missing subtitles for the current filters.
      </div>

      <div v-else class="border border-border rounded-ui bg-card overflow-hidden">
        <div class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2 text-xs">
          <label
            v-if="canManageSubtitles"
            class="inline-flex items-center gap-2 cursor-pointer font-mono text-muted"
          >
            <input
              type="checkbox"
              class="accent-[var(--accent)]"
              :checked="allSubtitlesSelected"
              @change="toggleAllSubtitles"
            />
            <span>Select All on Page</span>
          </label>
          <span v-else class="font-mono text-muted">{{ subtitleItems.length }} on page</span>
          <span class="font-mono text-[11px] tabular-nums text-muted">
            Page {{ page }} / {{ totalPages }}
          </span>
        </div>

        <ul class="divide-y divide-border">
          <li
            v-for="item in subtitleItems"
            :key="String(item.media_file_id)"
            data-wanted-subtitle-row
            class="px-3.5 py-2.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0 hover:bg-obi/50"
          >
            <div class="flex items-start gap-2.5 min-w-0 flex-1">
              <input
                v-if="canManageSubtitles"
                type="checkbox"
                class="mt-1 accent-[var(--accent)] shrink-0"
                :aria-label="`Select ${item.title}`"
                :checked="selectedSubtitleFileIds.has(String(item.media_file_id))"
                @change="toggleOneSubtitle(String(item.media_file_id))"
              />
              <div class="min-w-0 flex-1 space-y-1">
                <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                  <RouterLink
                    :to="`/media/${item.media_item_id}?target=${item.version_target_id}`"
                    class="text-sm font-medium text-fg hover:text-accent truncate"
                  >
                    {{ item.title }}
                  </RouterLink>
                  <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-bg text-muted rounded-chip">
                    {{ item.media_type }}
                  </span>
                  <span
                    v-if="item.season_number != null && item.episode_number != null"
                    class="font-mono text-xs text-muted"
                  >
                    {{ episodeCode(item.season_number, item.episode_number) }}
                  </span>
                </div>
                <div class="font-mono text-[11px] text-muted break-all">
                  {{ item.relative_path }}
                </div>
                <div class="flex flex-wrap items-center gap-1">
                  <span
                    v-for="(slot, idx) in item.missing_slots"
                    :key="`${item.media_file_id}-${slot.language}-${slot.forced}-${idx}`"
                    class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] rounded-chip border"
                    :class="
                      slot.is_upgrade
                        ? 'border-warn/40 bg-warn-soft text-warn'
                        : 'border-info/40 bg-info-soft text-info'
                    "
                  >
                    <span>{{ slot.language }}</span>
                    <span v-if="slot.forced">(forced)</span>
                    <span v-if="slot.is_upgrade">(upgrade)</span>
                  </span>
                </div>
              </div>
            </div>

            <div class="flex items-center justify-end gap-1.5 shrink-0 pl-6 sm:pl-0">
              <button
                v-if="canManageSubtitles"
                type="button"
                class="btn btn-sm"
                :disabled="rowSearchingSubFileId === String(item.media_file_id) || searchingSubtitles"
                @click="searchSingleSubtitle(item)"
              >
                <Loader2
                  v-if="rowSearchingSubFileId === String(item.media_file_id)"
                  class="h-3.5 w-3.5 animate-spin"
                />
                <Zap v-else class="h-3.5 w-3.5" />
                <span>Auto</span>
              </button>
              <button
                v-if="canInteractiveSearch"
                type="button"
                class="btn btn-sm"
                :aria-label="`Interactive subtitles for ${item.title}`"
                @click="subtitleManagerTarget = item"
              >
                <Search class="h-3.5 w-3.5" />
                <span>Interactive</span>
              </button>
            </div>
          </li>
        </ul>

        <footer
          v-if="totalPages > 1"
          class="flex items-center justify-between gap-2 border-t border-border bg-obi px-3.5 py-2"
        >
          <button
            type="button"
            class="btn btn-sm"
            :disabled="page <= 1 || loading"
            @click="page -= 1"
          >
            <ChevronLeft class="h-3.5 w-3.5" />
            <span>Previous</span>
          </button>
          <span class="font-mono text-xs tabular-nums text-muted">
            {{ page }} / {{ totalPages }} ({{ total }} total)
          </span>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="page >= totalPages || loading"
            @click="page += 1"
          >
            <span>Next</span>
            <ChevronRight class="h-3.5 w-3.5" />
          </button>
        </footer>
      </div>
    </template>

    <!-- Multi-Select Ledger -->
    <div
      v-else-if="!loading && filteredItems.length === 0"
      class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
    >
      Nothing {{ activeTab === 'missing' ? 'missing' : 'below cutoff' }} for the current filters.
    </div>

    <div v-else class="border border-border rounded-ui bg-card overflow-hidden">
      <div class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2 text-xs">
        <label v-if="canSearchQueue" class="inline-flex items-center gap-2 cursor-pointer font-mono text-muted">
          <input
            type="checkbox"
            class="accent-[var(--accent)]"
            :checked="allOnPageSelected"
            @change="toggleAll"
          />
          <span>Select All on Page</span>
        </label>
        <span v-else class="font-mono text-muted">{{ filteredItems.length }} on page</span>
        <span class="font-mono text-[11px] tabular-nums text-muted">
          Page {{ page }} / {{ totalPages }}
        </span>
      </div>

      <ul class="divide-y divide-border">
        <li
          v-for="item in filteredItems"
          :key="itemKey(item)"
          class="px-3.5 py-2.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0 hover:bg-obi/50"
        >
          <div class="flex items-start gap-2.5 min-w-0 flex-1">
            <input
              v-if="canSearchQueue"
              type="checkbox"
              class="mt-1 accent-[var(--accent)] shrink-0"
              :aria-label="`Select ${item.title}`"
              :checked="selectedKeys.has(itemKey(item))"
              @change="toggleOne(item)"
            />
            <div class="min-w-0 flex-1 space-y-0.5">
              <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                <RouterLink
                  :to="`/media/${item.media_item_id}?target=${item.version_target_id}`"
                  class="text-sm font-medium text-fg hover:text-accent truncate"
                >
                  {{ item.title }}
                </RouterLink>
                <span v-if="item.year" class="font-mono text-xs tabular-nums text-muted">
                  ({{ item.year }})
                </span>
                <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-bg text-muted rounded-chip">
                  {{ item.media_type }}
                </span>
              </div>
              <div class="font-mono text-xs text-muted truncate">
                <template v-if="item.season_number != null && item.episode_number != null">
                  {{ episodeCode(item.season_number, item.episode_number) }}
                  <span v-if="item.episode_title"> — {{ item.episode_title }}</span>
                </template>
                <template v-else-if="item.best_resolution">
                  Current: {{ item.best_resolution }}
                </template>
                <template v-else>No file on disk</template>
              </div>
            </div>
          </div>

          <div class="flex items-center justify-between sm:justify-end gap-2 shrink-0 pl-6 sm:pl-0">
            <span class="font-mono text-xs tabular-nums text-muted whitespace-nowrap">
              {{ formatDate(item.air_date) }}
            </span>
            <div class="flex items-center gap-1.5">
              <button
                v-if="canSearchQueue"
                type="button"
                class="btn btn-sm"
                :disabled="rowSearchingKey === itemKey(item) || Boolean(batchProgress)"
                @click="searchSingle(item)"
              >
                <Loader2 v-if="rowSearchingKey === itemKey(item)" class="h-3.5 w-3.5 animate-spin" />
                <Zap v-else class="h-3.5 w-3.5" />
                <span>Auto</span>
              </button>
              <button
                v-if="canInteractiveSearch"
                type="button"
                class="btn btn-sm"
                :disabled="Boolean(batchProgress)"
                :aria-label="`Interactive search ${item.title}`"
                @click="openInteractiveSearch(item)"
              >
                <Search class="h-3.5 w-3.5" />
                <span>Interactive</span>
              </button>
            </div>
          </div>
        </li>
      </ul>

      <!-- Pagination -->
      <footer
        v-if="totalPages > 1"
        class="flex items-center justify-between gap-2 border-t border-border bg-obi px-3.5 py-2"
      >
        <button
          type="button"
          class="btn btn-sm"
          :disabled="page <= 1 || loading || Boolean(batchProgress)"
          @click="page -= 1"
        >
          <ChevronLeft class="h-3.5 w-3.5" />
          <span>Previous</span>
        </button>
        <span class="font-mono text-xs tabular-nums text-muted">
          {{ page }} / {{ totalPages }} ({{ total }} total)
        </span>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="page >= totalPages || loading || Boolean(batchProgress)"
          @click="page += 1"
        >
          <span>Next</span>
          <ChevronRight class="h-3.5 w-3.5" />
        </button>
      </footer>
    </div>

    <InteractiveReleasePickerModal
      :open="Boolean(interactiveTarget)"
      :target-id="interactiveTarget ? String(interactiveTarget.version_target_id) : null"
      :title="interactiveTarget?.title ?? ''"
      :media-type="interactiveTarget?.media_type ?? 'movie'"
      :scope-label="interactiveScopeLabel"
      :season="interactiveTarget?.season_number ?? null"
      :episode="interactiveTarget?.episode_number ?? null"
      :scope-episode-ids="interactiveTarget?.episode_id ? [String(interactiveTarget.episode_id)] : []"
      :available-episodes="interactiveEpisodes"
      :can-grab="canSearchQueue"
      @close="closeInteractiveSearch"
      @grabbed="handleInteractiveGrabbed"
    />

    <SubtitleManagerModal
      :open="Boolean(subtitleManagerTarget)"
      :media-file-id="subtitleManagerTarget ? String(subtitleManagerTarget.media_file_id) : null"
      :media-item-id="subtitleManagerTarget ? String(subtitleManagerTarget.media_item_id) : null"
      :version-target-id="subtitleManagerTarget ? String(subtitleManagerTarget.version_target_id) : null"
      :file-label="subtitleManagerTarget ? `${subtitleManagerTarget.title} — ${subtitleManagerTarget.relative_path}` : null"
      :can-manage="canInteractiveSearch"
      :read-only-mode="!auth.canWrite"
      @close="subtitleManagerTarget = null"
      @changed="loadPage()"
    />
  </div>
</template>

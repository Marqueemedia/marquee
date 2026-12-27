<script setup lang="ts">
/**
 * Disk file browser and manual import tab inside the Unmatched view.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { ArrowUp, FileVideo, Folder, FolderInput, Loader2, Search, X } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import { browseLibrary, type BrowseTargetCardResponse } from '@/api/libraries';
import { getMedia, type MediaItemDetailResponse } from '@/api/media';
import { importFile } from '@/api/mediaManagement';
import { browseFilesystem, type FsEntryResponse } from '@/api/system';
import { ApiClientError } from '@/lib/api';
import { episodeCode, formatBytes } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

const props = defineProps<{
  initialPath?: string;
  canManage: boolean;
  canDelete?: boolean;
}>();

const auth = useAuthStore();
const canDelete = computed(
  () => props.canDelete ?? (auth.hasPermission('library.delete') && auth.canWrite),
);
const canImport = computed(() => props.canManage && canDelete.value);

const emit = defineEmits<{
  imported: [message: string];
  error: [message: string];
}>();

const currentPath = ref('');
const parentPath = ref<string | null>(null);
const fsEntries = ref<FsEntryResponse[]>([]);
const fsLoading = ref(false);
const fsError = ref('');
const selectedFile = ref<FsEntryResponse | null>(null);

const targetQuery = ref('');
const targetResults = ref<BrowseTargetCardResponse[]>([]);
const searchingTargets = ref(false);
const selectedTarget = ref<BrowseTargetCardResponse | null>(null);

const mediaDetail = ref<MediaItemDetailResponse | null>(null);
const loadingEpisodes = ref(false);
const selectedEpisodeIds = ref<string[]>([]);
const episodeFilter = ref('');
const importingFile = ref(false);

let fsSeq = 0;
let targetSeq = 0;
let detailSeq = 0;
let targetSearchTimer: ReturnType<typeof setTimeout> | null = null;

const isEpisodicTarget = computed(
  () => selectedTarget.value?.media_type === 'series' || selectedTarget.value?.media_type === 'anime',
);

const allEpisodes = computed(() => {
  if (!mediaDetail.value) return [];
  return mediaDetail.value.seasons.flatMap((s) => s.episodes);
});

const filteredEpisodes = computed(() => {
  const q = episodeFilter.value.trim().toLowerCase();
  if (!q) return allEpisodes.value;
  return allEpisodes.value.filter((ep) => {
    const code = episodeCode(ep.season_number, ep.episode_number).toLowerCase();
    const title = (ep.title || '').toLowerCase();
    return code.includes(q) || title.includes(q);
  });
});

const canSubmitImport = computed(() => {
  if (!selectedFile.value || !selectedTarget.value || !canImport.value || importingFile.value) {
    return false;
  }
  if (isEpisodicTarget.value && selectedEpisodeIds.value.length === 0) {
    return false;
  }
  return true;
});

function parseSeasonEpisodesFromFilename(filename: string): Array<{ season: number; episode: number }> {
  const matches: Array<{ season: number; episode: number }> = [];
  const seen = new Set<string>();
  const add = (season: number, episode: number) => {
    const key = `${season}:${episode}`;
    if (!seen.has(key)) {
      seen.add(key);
      matches.push({ season, episode });
    }
  };

  // Match S01E02, S01E02E03, S01E02-E04
  const seRe = /[Ss](\d{1,3})[Ee](\d{1,4})(?:(?:[-–]?[Ee])(\d{1,4}))*/g;
  let m: RegExpExecArray | null;
  while ((m = seRe.exec(filename)) !== null) {
    const season = Number(m[1]);
    const firstEp = Number(m[2]);
    if (!Number.isFinite(season) || !Number.isFinite(firstEp)) continue;
    add(season, firstEp);
    const tail = m[0].slice(m[0].toLowerCase().indexOf('e') + 1);
    const rangeMatch = /^(\d{1,4})[-–][Ee]?(\d{1,4})$/.exec(tail);
    if (rangeMatch) {
      const start = Number(rangeMatch[1]);
      const end = Number(rangeMatch[2]);
      if (end > start && end - start <= 12) {
        for (let ep = start; ep <= end; ep++) add(season, ep);
      }
    } else {
      const multiRe = /[Ee](\d{1,4})/g;
      let em: RegExpExecArray | null;
      while ((em = multiRe.exec(m[0])) !== null) {
        add(season, Number(em[1]));
      }
    }
  }

  // Fallback 1x02 notation
  if (matches.length === 0) {
    const xRe = /\b(\d{1,2})x(\d{1,3})\b/gi;
    while ((m = xRe.exec(filename)) !== null) {
      add(Number(m[1]), Number(m[2]));
    }
  }

  return matches;
}

function autoPreselectEpisodes(filename: string): void {
  if (allEpisodes.value.length === 0) return;
  const parsed = parseSeasonEpisodesFromFilename(filename);
  if (parsed.length === 0) return;
  const matchedIds: string[] = [];
  for (const p of parsed) {
    const found = allEpisodes.value.find(
      (ep) => ep.season_number === p.season && ep.episode_number === p.episode,
    );
    if (found) matchedIds.push(String(found.id));
  }
  if (matchedIds.length > 0) {
    selectedEpisodeIds.value = matchedIds;
  }
}

async function searchTargets(q: string): Promise<void> {
  const seq = ++targetSeq;
  searchingTargets.value = true;
  try {
    const res = await browseLibrary({
      search: q.trim() || undefined,
      page: 1,
      page_size: 30,
      include_facets: false,
    });
    if (seq !== targetSeq) return;
    targetResults.value = res.items;
  } catch {
    if (seq === targetSeq) targetResults.value = [];
  } finally {
    if (seq === targetSeq) searchingTargets.value = false;
  }
}

watch(targetQuery, (q) => {
  if (targetSearchTimer) clearTimeout(targetSearchTimer);
  targetSearchTimer = setTimeout(() => {
    void searchTargets(q);
  }, 220);
});

async function selectTarget(target: BrowseTargetCardResponse): Promise<void> {
  selectedTarget.value = target;
  selectedEpisodeIds.value = [];
  episodeFilter.value = '';
  mediaDetail.value = null;

  if (target.media_type !== 'series' && target.media_type !== 'anime') {
    return;
  }

  const seq = ++detailSeq;
  loadingEpisodes.value = true;
  try {
    const detail = await getMedia(String(target.media_item_id));
    if (seq !== detailSeq) return;
    mediaDetail.value = detail;
    if (selectedFile.value) {
      autoPreselectEpisodes(selectedFile.value.name);
    }
  } catch (err) {
    if (seq === detailSeq) {
      emit('error', err instanceof ApiClientError ? err.message : 'Failed to load episodes for target.');
    }
  } finally {
    if (seq === detailSeq) loadingEpisodes.value = false;
  }
}

function clearTarget(): void {
  detailSeq += 1;
  selectedTarget.value = null;
  mediaDetail.value = null;
  selectedEpisodeIds.value = [];
  episodeFilter.value = '';
}

function selectFile(entry: FsEntryResponse): void {
  selectedFile.value = entry;
  if (isEpisodicTarget.value && allEpisodes.value.length > 0) {
    selectedEpisodeIds.value = [];
    autoPreselectEpisodes(entry.name);
  }
}

function toggleEpisode(id: string): void {
  const idx = selectedEpisodeIds.value.indexOf(id);
  if (idx >= 0) selectedEpisodeIds.value.splice(idx, 1);
  else selectedEpisodeIds.value.push(id);
}

async function browsePath(path?: string): Promise<void> {
  const seq = ++fsSeq;
  fsLoading.value = true;
  fsError.value = '';
  selectedFile.value = null;
  try {
    const res = await browseFilesystem({ path: path || undefined, include_files: true });
    if (seq !== fsSeq) return;
    currentPath.value = res.path;
    parentPath.value = res.parent ?? null;
    fsEntries.value = res.entries;
  } catch (err) {
    if (seq !== fsSeq) return;
    fsError.value = err instanceof ApiClientError ? err.message : 'Unable to browse filesystem path.';
  } finally {
    if (seq === fsSeq) {
      fsLoading.value = false;
    }
  }
}

const confirmImportOpen = ref(false);
const confirmImportError = ref<string | null>(null);

function requestDirectImport(): void {
  if (!selectedFile.value || !selectedTarget.value || !canImport.value) return;
  if (isEpisodicTarget.value && selectedEpisodeIds.value.length === 0) {
    emit('error', 'Select at least one episode for series or anime imports.');
    return;
  }
  confirmImportError.value = null;
  confirmImportOpen.value = true;
}

async function handleDirectImport(): Promise<void> {
  if (!selectedFile.value || !selectedTarget.value || !canImport.value) return;
  if (isEpisodicTarget.value && selectedEpisodeIds.value.length === 0) {
    confirmImportError.value = 'Select at least one episode for series or anime imports.';
    return;
  }
  importingFile.value = true;
  confirmImportError.value = null;
  emit('error', '');
  try {
    await importFile({
      source_path: selectedFile.value.path,
      version_target_id: String(selectedTarget.value.version_target_id),
      episode_ids: selectedEpisodeIds.value.length > 0 ? selectedEpisodeIds.value : undefined,
    });
    const name = selectedFile.value.name;
    confirmImportOpen.value = false;
    selectedFile.value = null;
    selectedEpisodeIds.value = [];
    emit('imported', `Imported "${name}" successfully.`);
    await browsePath(currentPath.value);
  } catch (err) {
    const msg = err instanceof ApiClientError ? err.message : 'Failed to import file.';
    confirmImportError.value = msg;
    emit('error', msg);
  } finally {
    importingFile.value = false;
  }
}

function refresh(): void {
  void browsePath(currentPath.value);
}

defineExpose({ refresh });

onMounted(() => {
  void browsePath(props.initialPath);
  void searchTargets('');
});

onBeforeUnmount(() => {
  if (targetSearchTimer) clearTimeout(targetSearchTimer);
});
</script>

<template>
  <section class="space-y-3">
    <p v-if="fsError" class="alert alert-err" role="alert">{{ fsError }}</p>
    <div class="flex flex-wrap items-center gap-2">
      <button
        v-if="parentPath"
        type="button"
        class="btn btn-sm"
        :disabled="fsLoading"
        @click="browsePath(parentPath)"
      >
        <ArrowUp class="h-3.5 w-3.5" />
        <span>Up</span>
      </button>
      <input
        v-model="currentPath"
        type="text"
        aria-label="Filesystem path"
        class="field font-mono text-base sm:text-sm flex-1 min-w-[200px]"
        placeholder="/path/to/media"
        @keydown.enter="browsePath(currentPath)"
      />
      <button type="button" class="btn btn-sm" :disabled="fsLoading" @click="browsePath(currentPath)">
        <Loader2 v-if="fsLoading" class="h-3.5 w-3.5 animate-spin" />
        <span>Open</span>
      </button>
    </div>

    <div class="border border-border rounded-ui bg-card divide-y divide-border max-h-[420px] overflow-y-auto">
      <div v-if="fsEntries.length === 0" class="py-8 text-center text-xs text-muted font-mono">
        Empty directory.
      </div>
      <button
        v-for="entry in fsEntries"
        :key="entry.path"
        type="button"
        class="w-full px-3.5 py-2 text-left flex items-center justify-between gap-2 text-xs font-mono hover:bg-obi cursor-pointer"
        :class="selectedFile?.path === entry.path ? 'bg-obi text-fg font-semibold' : 'text-fg'"
        @click="entry.is_dir ? browsePath(entry.path) : selectFile(entry)"
      >
        <span class="flex items-center gap-2 min-w-0">
          <Folder v-if="entry.is_dir" class="h-3.5 w-3.5 shrink-0 text-accent" />
          <FileVideo v-else class="h-3.5 w-3.5 shrink-0 text-muted" />
          <span class="truncate">{{ entry.name }}</span>
        </span>
        <span v-if="!entry.is_dir" class="tabular-nums text-muted shrink-0">
          {{ formatBytes(entry.size_bytes) }}
        </span>
      </button>
    </div>

    <div
      v-if="selectedFile && canManage && !canDelete"
      class="border border-border bg-card rounded-ui p-3.5 text-xs font-mono text-muted"
    >
      Direct disk file import requires the <code>library.delete</code> permission.
    </div>

    <div
      v-if="selectedFile && canImport"
      class="border border-border-strong bg-card rounded-ui p-3.5 space-y-3"
    >
      <div class="font-mono text-xs text-fg break-all">
        Selected: <strong>{{ selectedFile.path }}</strong>
      </div>

      <!-- Searchable Async Target Picker -->
      <div class="space-y-2">
        <span class="micro-label block">Destination Version Target</span>

        <div
          v-if="selectedTarget"
          class="flex items-center justify-between gap-2 rounded-ui border border-accent/50 bg-obi px-3 py-2 text-xs"
        >
          <div class="min-w-0">
            <span class="font-semibold text-fg">{{ selectedTarget.title }}</span>
            <span v-if="selectedTarget.year" class="text-muted"> ({{ selectedTarget.year }})</span>
            <span class="ml-1.5 font-mono text-[10px] uppercase text-accent">{{ selectedTarget.media_type }}</span>
            <span class="ml-1.5 font-mono text-[11px] text-muted">· {{ selectedTarget.label }}</span>
          </div>
          <button
            type="button"
            class="btn btn-sm shrink-0"
            aria-label="Clear selected target"
            @click="clearTarget"
          >
            <X class="h-3.5 w-3.5" />
          </button>
        </div>

        <div v-else class="space-y-1.5">
          <div class="relative">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-subtle" />
            <input
              v-model="targetQuery"
              type="search"
              aria-label="Search destination version targets"
              class="field pl-8 text-base sm:text-sm"
              placeholder="Search movies, series, or anime targets…"
            />
          </div>

          <div v-if="searchingTargets" class="text-xs font-mono text-muted flex items-center gap-1.5 py-1">
            <Loader2 class="h-3.5 w-3.5 animate-spin" />
            <span>Searching targets…</span>
          </div>

          <div
            v-else-if="targetResults.length === 0"
            class="border border-dashed border-border rounded-ui py-4 text-center text-xs font-mono text-muted"
          >
            No matching version targets found.
          </div>

          <div
            v-else
            class="border border-border rounded-ui divide-y divide-border max-h-44 overflow-y-auto bg-bg"
          >
            <button
              v-for="t in targetResults"
              :key="String(t.version_target_id)"
              type="button"
              class="w-full px-3 py-2 text-left flex items-center justify-between gap-2 text-xs hover:bg-obi cursor-pointer"
              @click="selectTarget(t)"
            >
              <span class="min-w-0 truncate text-fg font-medium">
                {{ t.title }}<span v-if="t.year" class="text-muted"> ({{ t.year }})</span>
                <span class="text-muted font-mono"> — {{ t.label }}</span>
              </span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-card text-muted rounded-chip shrink-0">
                {{ t.media_type }}
              </span>
            </button>
          </div>
        </div>
      </div>

      <!-- Episode Multi-Select for TV/Anime -->
      <div v-if="isEpisodicTarget" class="space-y-2">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="micro-label">
            Assign Episodes ({{ selectedEpisodeIds.length }} selected)
          </span>
          <input
            v-if="allEpisodes.length > 8"
            v-model="episodeFilter"
            type="search"
            aria-label="Filter episodes"
            class="field w-full sm:w-48 text-base sm:text-xs py-1"
            placeholder="Filter S01E01 or title…"
          />
        </div>

        <div v-if="loadingEpisodes" class="text-xs font-mono text-muted flex items-center gap-1.5">
          <Loader2 class="h-3.5 w-3.5 animate-spin" />
          <span>Loading episodes…</span>
        </div>

        <div
          v-else-if="filteredEpisodes.length === 0"
          class="border border-dashed border-border rounded-ui py-4 text-center text-xs font-mono text-muted"
        >
          No episodes found for this title. Refresh metadata first to populate episodes.
        </div>

        <div
          v-else
          class="border border-border rounded-ui max-h-44 overflow-y-auto divide-y divide-border bg-bg"
        >
          <label
            v-for="ep in filteredEpisodes"
            :key="String(ep.id)"
            class="flex items-center gap-2.5 px-3 py-1.5 text-xs hover:bg-obi cursor-pointer"
          >
            <input
              type="checkbox"
              class="accent-[var(--accent)]"
              :checked="selectedEpisodeIds.includes(String(ep.id))"
              @change="toggleEpisode(String(ep.id))"
            />
            <span class="font-mono text-fg shrink-0">
              {{ episodeCode(ep.season_number, ep.episode_number) }}
            </span>
            <span class="text-muted truncate">{{ ep.title || 'TBA' }}</span>
          </label>
        </div>

        <p v-if="!loadingEpisodes && selectedEpisodeIds.length === 0" class="text-[11px] font-mono text-warn">
          Select at least one episode to import a series or anime file.
        </p>
      </div>

      <div class="flex justify-end">
        <button
          type="button"
          class="btn btn-primary shrink-0"
          :disabled="!canSubmitImport"
          @click="requestDirectImport"
        >
          <Loader2 v-if="importingFile" class="h-3.5 w-3.5 animate-spin" />
          <FolderInput v-else class="h-3.5 w-3.5" />
          <span>Import into Target</span>
        </button>
      </div>
    </div>

    <ConfirmModal
      :open="confirmImportOpen && Boolean(selectedFile) && Boolean(selectedTarget)"
      title="Import File into Library?"
      :message="
        selectedFile && selectedTarget
          ? `Import '${selectedFile.name}' into '${selectedTarget.title}' (${selectedTarget.label})${isEpisodicTarget ? ` for ${selectedEpisodeIds.length} selected episode(s)` : ''}? Files will be transferred according to your Media Management import mode and may replace an existing lower-quality file.`
          : null
      "
      confirm-label="Import File"
      :busy="importingFile"
      :error="confirmImportError"
      @close="confirmImportOpen = false; confirmImportError = null"
      @confirm="handleDirectImport"
    >
      <div
        v-if="selectedFile"
        class="border border-border bg-bg px-3 py-2 font-mono text-[11px] text-muted break-all rounded-ui"
      >
        {{ selectedFile.path }}
      </div>
    </ConfirmModal>
  </section>
</template>

<script setup lang="ts">
/**
 * Manual import modal for assigning downloaded files to media targets and episodes.
 */
import { computed, ref, watch } from 'vue';
import { ArrowUp, FileVideo, Folder, FolderOpen, Loader2, ScanSearch } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { manualImportTrackedDownload, type QueueEntryResponse } from '@/api/acquisition';
import { getMedia, type MediaItemDetailResponse } from '@/api/media';
import { scanManualImport, type ManualImportCandidateResponse } from '@/api/mediaManagement';
import { browseFilesystem, type FsEntryResponse } from '@/api/system';
import { listTargets, type VersionTargetSummaryResponse } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { episodeCode, formatBytes } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

const props = defineProps<{
  open: boolean;
  entry: QueueEntryResponse | null;
}>();

const emit = defineEmits<{
  close: [];
  imported: [];
}>();

const filePath = ref('');
const targetId = ref('');
const selectedEpisodeIds = ref<string[]>([]);
const targets = ref<VersionTargetSummaryResponse[]>([]);
const mediaDetail = ref<MediaItemDetailResponse | null>(null);
const loadingEpisodes = ref(false);

const currentDirPath = ref('');
const parentDirPath = ref<string | null>(null);
const fsEntries = ref<FsEntryResponse[]>([]);
const loadingFs = ref(false);
const saving = ref(false);
const scanning = ref(false);
const scanCandidates = ref<ManualImportCandidateResponse[]>([]);
const selectedCandidatePaths = ref<string[]>([]);
const batchProgress = ref('');
const error = ref('');

const auth = useAuthStore();
const tracked = computed(() => props.entry?.tracked_download ?? null);
const canManualImport = computed(
  () =>
    auth.hasPermission('queue.manage') &&
    auth.hasPermission('library.manage') &&
    auth.hasPermission('library.delete') &&
    auth.canWrite,
);

let loadSeq = 0;
let fsSeq = 0;
let episodeSeq = 0;
let scanSeq = 0;

const sortedFsEntries = computed(() => {
  return [...fsEntries.value].sort((a, b) => {
    if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
    return a.name.localeCompare(b.name);
  });
});

function parseSeasonEpisodesFromName(name: string): Array<{ season: number; episode: number }> {
  const matches: Array<{ season: number; episode: number }> = [];
  const seen = new Set<string>();
  const add = (season: number, episode: number) => {
    const key = `${season}:${episode}`;
    if (!seen.has(key)) {
      seen.add(key);
      matches.push({ season, episode });
    }
  };
  const seRe = /[Ss](\d{1,3})[Ee](\d{1,4})(?:(?:[-–]?[Ee])(\d{1,4}))*/g;
  let m: RegExpExecArray | null;
  while ((m = seRe.exec(name)) !== null) {
    const season = Number(m[1]);
    const firstEp = Number(m[2]);
    if (!Number.isFinite(season) || !Number.isFinite(firstEp)) continue;
    add(season, firstEp);
    const multiRe = /[Ee](\d{1,4})/g;
    let em: RegExpExecArray | null;
    while ((em = multiRe.exec(m[0])) !== null) {
      add(season, Number(em[1]));
    }
  }
  if (matches.length === 0) {
    const xRe = /\b(\d{1,2})x(\d{1,3})\b/gi;
    while ((m = xRe.exec(name)) !== null) {
      add(Number(m[1]), Number(m[2]));
    }
  }
  return matches;
}

function tryAutoSelectEpisodes(detail: MediaItemDetailResponse): void {
  if (selectedEpisodeIds.value.length > 0) return;
  const sourceName = filePath.value || props.entry?.item.title || '';
  if (!sourceName) return;
  const parsed = parseSeasonEpisodesFromName(sourceName);
  if (parsed.length === 0) return;
  const episodes = detail.seasons.flatMap((s) => s.episodes);
  const matched: string[] = [];
  for (const p of parsed) {
    const ep = episodes.find((e) => e.season_number === p.season && e.episode_number === p.episode);
    if (ep) matched.push(String(ep.id));
  }
  if (matched.length > 0) {
    selectedEpisodeIds.value = matched;
  }
}

async function loadMediaForTargetId(tid: string): Promise<void> {
  if (!tid) {
    mediaDetail.value = null;
    selectedEpisodeIds.value = [];
    return;
  }
  const target = targets.value.find((t) => String(t.id) === tid);
  const mediaItemId = target?.media_item_id
    ? String(target.media_item_id)
    : tracked.value?.media_item_id
      ? String(tracked.value.media_item_id)
      : null;

  if (!mediaItemId) {
    mediaDetail.value = null;
    return;
  }
  if (mediaDetail.value && String(mediaDetail.value.id) === mediaItemId) {
    return;
  }

  const seq = ++episodeSeq;
  loadingEpisodes.value = true;
  try {
    const detail = await getMedia(mediaItemId);
    if (seq !== episodeSeq) return;
    mediaDetail.value = detail;
    if (detail.media_type === 'movie') {
      selectedEpisodeIds.value = [];
    } else {
      const validIds = new Set(detail.seasons.flatMap((s) => s.episodes.map((e) => String(e.id))));
      selectedEpisodeIds.value = selectedEpisodeIds.value.filter((id) => validIds.has(id));
      tryAutoSelectEpisodes(detail);
    }
  } catch {
    if (seq === episodeSeq) {
      mediaDetail.value = null;
    }
  } finally {
    if (seq === episodeSeq) {
      loadingEpisodes.value = false;
    }
  }
}

async function loadInitial(): Promise<void> {
  if (!props.open || !props.entry) return;
  const seq = ++loadSeq;
  scanSeq += 1;
  scanning.value = false;
  error.value = '';
  const initialPath = props.entry.item.mapped_output_path ?? props.entry.item.remote_output_path ?? '';
  filePath.value = initialPath;
  targetId.value = tracked.value?.version_target_id ? String(tracked.value.version_target_id) : '';
  selectedEpisodeIds.value = (tracked.value?.episode_ids ?? []).map((id) => String(id));
  fsEntries.value = [];
  currentDirPath.value = '';
  parentDirPath.value = null;
  mediaDetail.value = null;
  scanCandidates.value = [];
  selectedCandidatePaths.value = [];
  batchProgress.value = '';

  try {
    const mediaItemIdNum = tracked.value?.media_item_id ? Number(tracked.value.media_item_id) : NaN;
    const tPage = await listTargets({
      media_item_id: Number.isFinite(mediaItemIdNum) ? mediaItemIdNum : undefined,
      page: 1,
      page_size: 100,
    });
    if (seq !== loadSeq) return;
    targets.value = tPage.items;
    if (!targetId.value && tPage.items[0]) {
      targetId.value = String(tPage.items[0].id);
    }
    if (targetId.value) {
      await loadMediaForTargetId(targetId.value);
    } else if (tracked.value?.media_item_id) {
      const detail = await getMedia(String(tracked.value.media_item_id));
      if (seq !== loadSeq) return;
      mediaDetail.value = detail;
    }
  } catch {
    // Non-fatal; user can still type path/target
  }

  if (seq === loadSeq && initialPath) {
    void inspectDirectory(initialPath, false);
  }
}

async function inspectDirectory(path: string, surfaceError = true): Promise<void> {
  const seq = ++fsSeq;
  loadingFs.value = true;
  if (surfaceError) error.value = '';
  try {
    const res = await browseFilesystem({ path, include_files: true });
    if (seq !== fsSeq) return;
    currentDirPath.value = res.path;
    parentDirPath.value = res.parent ?? null;
    fsEntries.value = res.entries;
    const filesOnly = res.entries.filter((e) => !e.is_dir);
    const dirsOnly = res.entries.filter((e) => e.is_dir);
    if (filesOnly.length === 1 && dirsOnly.length === 0) {
      filePath.value = filesOnly[0]!.path;
    }
  } catch (err) {
    if (seq !== fsSeq) return;
    fsEntries.value = [];
    if (surfaceError) {
      error.value = err instanceof ApiClientError ? err.message : 'Unable to list directory contents.';
    }
  } finally {
    if (seq === fsSeq) {
      loadingFs.value = false;
    }
  }
}

function handleEntryClick(entry: FsEntryResponse): void {
  if (entry.is_dir) {
    void inspectDirectory(entry.path, true);
  } else {
    filePath.value = entry.path;
    if (mediaDetail.value && mediaDetail.value.media_type !== 'movie') {
      selectedEpisodeIds.value = [];
      tryAutoSelectEpisodes(mediaDetail.value);
    }
  }
}

watch(
  () => [props.open, props.entry],
  ([isOpen]) => {
    if (isOpen) {
      void loadInitial();
    } else {
      scanSeq += 1;
      scanning.value = false;
    }
  },
  { immediate: true },
);

watch(targetId, (nextTargetId) => {
  if (!props.open) return;
  void loadMediaForTargetId(nextTargetId);
});

const allEpisodes = computed(() => {
  if (!mediaDetail.value) return [];
  return mediaDetail.value.seasons.flatMap((s) => s.episodes);
});

function toggleEpisode(id: string): void {
  const idx = selectedEpisodeIds.value.indexOf(id);
  if (idx >= 0) selectedEpisodeIds.value.splice(idx, 1);
  else selectedEpisodeIds.value.push(id);
}

const selectedCandidates = computed(() =>
  scanCandidates.value.filter((c) => selectedCandidatePaths.value.includes(c.path)),
);

function toggleCandidate(path: string): void {
  const idx = selectedCandidatePaths.value.indexOf(path);
  if (idx >= 0) selectedCandidatePaths.value.splice(idx, 1);
  else selectedCandidatePaths.value.push(path);
}

async function runFolderScan(): Promise<void> {
  const folder = (currentDirPath.value || filePath.value).trim();
  if (!folder) return;
  const seq = ++scanSeq;
  scanning.value = true;
  error.value = '';
  try {
    const candidates = await scanManualImport({
      folder,
      version_target_id: targetId.value || null,
      filter_existing_files: false,
    });
    if (seq !== scanSeq || !props.open) return;
    scanCandidates.value = candidates;
    selectedCandidatePaths.value = candidates
      .filter(
        (c) =>
          c.rejections.length === 0 &&
          (c.version_target_id != null || Boolean(targetId.value)) &&
          (mediaDetail.value?.media_type === 'movie' || c.episode_ids.length > 0),
      )
      .map((c) => c.path);
  } catch (err) {
    if (seq !== scanSeq || !props.open) return;
    scanCandidates.value = [];
    selectedCandidatePaths.value = [];
    error.value = err instanceof ApiClientError ? err.message : 'Folder scan failed.';
  } finally {
    if (seq === scanSeq) {
      scanning.value = false;
    }
  }
}

async function submitBatchImport(): Promise<void> {
  if (!canManualImport.value || !tracked.value) return;
  const trackedId = String(tracked.value.id);
  const queue = selectedCandidates.value;
  if (queue.length === 0) return;
  saving.value = true;
  error.value = '';
  const failures: string[] = [];
  try {
    for (let idx = 0; idx < queue.length; idx++) {
      const cand = queue[idx]!;
      const resolvedTargetId = cand.version_target_id ? String(cand.version_target_id) : targetId.value;
      if (!resolvedTargetId) {
        failures.push(`${cand.name}: missing version target`);
        continue;
      }
      batchProgress.value = `Importing ${idx + 1} of ${queue.length}…`;
      const remainingAfterThis = scanCandidates.value.filter((c) => c.path !== cand.path).length;
      const keepOpen = remainingAfterThis > 0 || failures.length > 0;
      try {
        await manualImportTrackedDownload(trackedId, {
          file_path: cand.path,
          version_target_id: resolvedTargetId,
          episode_ids: cand.episode_ids.length > 0 ? cand.episode_ids.map(String) : undefined,
          keep_open: keepOpen,
        });
        scanCandidates.value = scanCandidates.value.filter((c) => c.path !== cand.path);
        selectedCandidatePaths.value = selectedCandidatePaths.value.filter((p) => p !== cand.path);
      } catch (err) {
        failures.push(
          `${cand.name}: ${err instanceof ApiClientError ? err.message : 'Import failed'}`,
        );
      }
    }
    emit('imported');
    if (failures.length > 0) {
      error.value = `Imported with ${failures.length} error(s): ${failures.join('; ')}`;
    } else if (scanCandidates.value.length === 0) {
      emit('close');
    }
  } finally {
    saving.value = false;
    batchProgress.value = '';
  }
}

async function submitImport(): Promise<void> {
  if (!canManualImport.value) {
    error.value =
      'Manual import requires queue.manage, library.manage, and library.delete permissions (and write mode).';
    return;
  }
  if (!tracked.value) {
    error.value = 'No tracked download record available for manual import.';
    return;
  }
  if (!filePath.value.trim() || !targetId.value) {
    error.value = 'Select a file path and version target.';
    return;
  }
  const trimmedPath = filePath.value.trim();
  const hasOtherCandidates = scanCandidates.value.some((c) => c.path !== trimmedPath);
  saving.value = true;
  error.value = '';
  try {
    await manualImportTrackedDownload(String(tracked.value.id), {
      file_path: trimmedPath,
      version_target_id: targetId.value,
      episode_ids: selectedEpisodeIds.value.length > 0 ? selectedEpisodeIds.value : undefined,
      keep_open: hasOtherCandidates,
    });
    scanCandidates.value = scanCandidates.value.filter((c) => c.path !== trimmedPath);
    selectedCandidatePaths.value = selectedCandidatePaths.value.filter((p) => p !== trimmedPath);
    emit('imported');
    if (!hasOtherCandidates) {
      emit('close');
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Manual import failed.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Manual Import"
    :subtitle="entry?.item.title"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <div
        v-if="tracked?.status_message"
        class="border border-warn/40 bg-warn-soft text-warn p-3 rounded-ui text-xs font-mono break-words"
      >
        {{ tracked.status_message }}
      </div>

      <!-- File Path -->
      <div class="space-y-1.5">
        <div class="flex items-center justify-between gap-2">
          <span class="micro-label">Source File Path</span>
          <div class="flex items-center gap-3">
            <button
              v-if="canManualImport && (currentDirPath || filePath)"
              type="button"
              class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline cursor-pointer disabled:opacity-50"
              :disabled="scanning || saving"
              @click="runFolderScan"
            >
              <Loader2 v-if="scanning" class="h-3 w-3 animate-spin" />
              <ScanSearch v-else class="h-3 w-3" />
              <span>Scan Folder</span>
            </button>
            <button
              v-if="filePath"
              type="button"
              class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline cursor-pointer"
              @click="inspectDirectory(filePath)"
            >
              <FolderOpen class="h-3 w-3" />
              <span>List folder</span>
            </button>
          </div>
        </div>
        <input
          v-model="filePath"
          type="text"
          aria-label="Source file path"
          class="field font-mono text-base sm:text-sm"
          placeholder="/downloads/complete/..."
        />

        <div v-if="loadingFs" class="text-xs font-mono text-muted flex items-center gap-1.5">
          <Loader2 class="h-3.5 w-3.5 animate-spin" />
          <span>Listing files…</span>
        </div>

        <div
          v-else-if="sortedFsEntries.length > 0 || currentDirPath"
          class="border border-border rounded-ui bg-bg overflow-hidden"
        >
          <div
            v-if="currentDirPath"
            class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3 py-1.5 text-[11px] font-mono text-muted"
          >
            <span class="truncate">{{ currentDirPath }}</span>
            <button
              v-if="parentDirPath"
              type="button"
              class="inline-flex items-center gap-1 text-accent hover:underline shrink-0 cursor-pointer"
              @click="inspectDirectory(parentDirPath)"
            >
              <ArrowUp class="h-3 w-3" />
              <span>..</span>
            </button>
          </div>

          <div class="divide-y divide-border max-h-44 overflow-y-auto">
            <div v-if="sortedFsEntries.length === 0" class="px-3 py-3 text-xs font-mono text-muted text-center">
              Empty directory.
            </div>
            <button
              v-for="f in sortedFsEntries"
              :key="f.path"
              type="button"
              class="w-full px-3 py-1.5 text-left flex items-center justify-between gap-2 text-xs font-mono hover:bg-obi cursor-pointer"
              :class="!f.is_dir && filePath === f.path ? 'bg-obi text-fg font-semibold' : 'text-muted'"
              @click="handleEntryClick(f)"
            >
              <span class="flex items-center gap-2 min-w-0">
                <Folder v-if="f.is_dir" class="h-3.5 w-3.5 shrink-0 text-accent" />
                <FileVideo v-else class="h-3.5 w-3.5 shrink-0 text-subtle" />
                <span class="truncate" :class="f.is_dir ? 'text-fg' : ''">{{ f.name }}</span>
              </span>
              <span v-if="!f.is_dir" class="tabular-nums shrink-0">{{ formatBytes(f.size_bytes) }}</span>
              <span v-else class="text-[10px] uppercase text-subtle shrink-0">DIR</span>
            </button>
          </div>
        </div>
      </div>

      <!-- Target Selector -->
      <label class="block space-y-1">
        <span class="micro-label">Version Target</span>
        <select v-model="targetId" class="field text-base sm:text-sm">
          <option value="">Select version target…</option>
          <option v-for="t in targets" :key="String(t.id)" :value="String(t.id)">
            {{ t.label }} — {{ t.folder_path }}
          </option>
        </select>
      </label>

      <!-- Episode Multi-Select (TV/Anime) -->
      <div v-if="loadingEpisodes" class="text-xs font-mono text-muted flex items-center gap-1.5">
        <Loader2 class="h-3.5 w-3.5 animate-spin" />
        <span>Loading episodes…</span>
      </div>
      <div v-else-if="allEpisodes.length > 0" class="space-y-1.5">
        <span class="micro-label">Assign Episodes ({{ selectedEpisodeIds.length }} selected)</span>
        <div class="border border-border rounded-ui max-h-44 overflow-y-auto divide-y divide-border bg-bg">
          <label
            v-for="ep in allEpisodes"
            :key="String(ep.id)"
            class="flex items-center gap-2.5 px-3 py-1.5 text-xs hover:bg-obi cursor-pointer"
          >
            <input
              type="checkbox"
              class="accent-[var(--accent)]"
              :checked="selectedEpisodeIds.includes(String(ep.id))"
              @change="toggleEpisode(String(ep.id))"
            />
            <span class="font-mono text-fg shrink-0">{{ episodeCode(ep.season_number, ep.episode_number) }}</span>
            <span class="text-muted truncate">{{ ep.title || 'TBA' }}</span>
          </label>
        </div>
      </div>

      <div v-if="scanCandidates.length > 0" class="space-y-1.5">
        <div class="flex items-center justify-between gap-2">
          <span class="micro-label">
            Scanned Candidates ({{ selectedCandidates.length }}/{{ scanCandidates.length }} selected)
          </span>
          <button
            type="button"
            class="font-mono text-[11px] text-muted hover:text-fg cursor-pointer"
            @click="scanCandidates = []; selectedCandidatePaths = []"
          >
            Clear scan
          </button>
        </div>
        <div class="border border-border rounded-ui max-h-48 overflow-y-auto divide-y divide-border bg-bg">
          <label
            v-for="cand in scanCandidates"
            :key="cand.path"
            class="flex items-start gap-2.5 px-3 py-2 text-xs hover:bg-obi cursor-pointer"
          >
            <input
              type="checkbox"
              class="mt-0.5 accent-[var(--accent)]"
              :checked="selectedCandidatePaths.includes(cand.path)"
              @change="toggleCandidate(cand.path)"
            />
            <div class="min-w-0 flex-1 space-y-0.5">
              <div class="flex items-center justify-between gap-2">
                <span class="font-mono text-fg truncate">{{ cand.name }}</span>
                <span class="font-mono text-[11px] text-subtle shrink-0 tabular-nums">{{ formatBytes(cand.size_bytes) }}</span>
              </div>
              <div class="flex flex-wrap items-center gap-2 text-[11px] font-mono text-muted">
                <span>{{ cand.quality }}</span>
                <span v-if="cand.parsed_season != null && cand.parsed_episodes.length > 0">
                  S{{ String(cand.parsed_season).padStart(2, '0') }}E{{ cand.parsed_episodes.map((e) => String(e).padStart(2, '0')).join('E') }}
                </span>
                <span v-if="cand.episode_ids.length > 0" class="text-ok">{{ cand.episode_ids.length }} ep matched</span>
                <span v-if="cand.rejections.length > 0" class="text-warn">{{ cand.rejections.join(', ') }}</span>
              </div>
            </div>
          </label>
        </div>
      </div>

      <p v-if="batchProgress" class="text-xs font-mono text-accent">{{ batchProgress }}</p>
      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
    </div>

    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
      <button
        v-if="scanCandidates.length > 0"
        type="button"
        class="btn btn-primary"
        :disabled="saving || !canManualImport || selectedCandidates.length === 0"
        @click="submitBatchImport"
      >
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <span>Import Selected ({{ selectedCandidates.length }})</span>
      </button>
      <button v-else type="button" class="btn btn-primary" :disabled="saving || !canManualImport" @click="submitImport">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <span>Import File</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>

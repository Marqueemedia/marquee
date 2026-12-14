<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { FolderOpen, Loader2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { manualImportTrackedDownload, type QueueEntryResponse } from '@/api/acquisition';
import { getMedia, type MediaItemDetailResponse } from '@/api/media';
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
const fsEntries = ref<FsEntryResponse[]>([]);
const loadingFs = ref(false);
const saving = ref(false);
const error = ref('');

const auth = useAuthStore();
const tracked = computed(() => props.entry?.tracked_download ?? null);
let loadSeq = 0;
let fsSeq = 0;

async function loadInitial(): Promise<void> {
  if (!props.open || !props.entry) return;
  const seq = ++loadSeq;
  error.value = '';
  const initialPath = props.entry.item.mapped_output_path ?? props.entry.item.remote_output_path ?? '';
  filePath.value = initialPath;
  targetId.value = tracked.value?.version_target_id ? String(tracked.value.version_target_id) : '';
  selectedEpisodeIds.value = (tracked.value?.episode_ids ?? []).map((id) => String(id));
  fsEntries.value = [];

  try {
    const mediaItemIdNum = tracked.value?.media_item_id ? Number(tracked.value.media_item_id) : NaN;
    const tPage = await listTargets({
      media_item_id: Number.isFinite(mediaItemIdNum) ? mediaItemIdNum : undefined,
      page: 1,
      page_size: 50,
    });
    if (seq !== loadSeq) return;
    targets.value = tPage.items;
    if (!targetId.value && tPage.items[0]) {
      targetId.value = String(tPage.items[0].id);
    }
    if (tracked.value?.media_item_id) {
      const detail = await getMedia(String(tracked.value.media_item_id));
      if (seq !== loadSeq) return;
      mediaDetail.value = detail;
    } else {
      mediaDetail.value = null;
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
    fsEntries.value = res.entries.filter((e) => !e.is_dir);
    if (fsEntries.value.length === 1) {
      filePath.value = fsEntries.value[0].path;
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

watch(
  () => [props.open, props.entry],
  ([isOpen]) => {
    if (isOpen) void loadInitial();
  },
  { immediate: true },
);

const allEpisodes = computed(() => {
  if (!mediaDetail.value) return [];
  return mediaDetail.value.seasons.flatMap((s) => s.episodes);
});

function toggleEpisode(id: string): void {
  const idx = selectedEpisodeIds.value.indexOf(id);
  if (idx >= 0) selectedEpisodeIds.value.splice(idx, 1);
  else selectedEpisodeIds.value.push(id);
}

async function submitImport(): Promise<void> {
  if (auth.readOnlyMode || !auth.hasPermission('library.manage')) {
    error.value = 'Manual import is disabled in Read-Only Safe Mode or without library permissions.';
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
  saving.value = true;
  error.value = '';
  try {
    await manualImportTrackedDownload(String(tracked.value.id), {
      file_path: filePath.value.trim(),
      version_target_id: targetId.value,
      episode_ids: selectedEpisodeIds.value.length > 0 ? selectedEpisodeIds.value : undefined,
    });
    emit('imported');
    emit('close');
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

        <div v-else-if="fsEntries.length > 0" class="border border-border rounded-ui divide-y divide-border max-h-40 overflow-y-auto bg-bg">
          <button
            v-for="f in fsEntries"
            :key="f.path"
            type="button"
            class="w-full px-3 py-1.5 text-left flex items-center justify-between gap-2 text-xs font-mono hover:bg-obi cursor-pointer"
            :class="filePath === f.path ? 'bg-obi text-fg font-semibold' : 'text-muted'"
            @click="filePath = f.path"
          >
            <span class="truncate">{{ f.name }}</span>
            <span class="tabular-nums shrink-0">{{ formatBytes(f.size_bytes) }}</span>
          </button>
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
      <div v-if="allEpisodes.length > 0" class="space-y-1.5">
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

      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
    </div>

    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
      <button type="button" class="btn btn-primary" :disabled="saving" @click="submitImport">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <span>Import File</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>

<script setup lang="ts">
/**
 * Unmatched TV/anime episode file resolution tab inside the Unmatched view.
 */
import { ref } from 'vue';
import { RouterLink } from 'vue-router';
import { Loader2, Trash2 } from 'lucide-vue-next';
import {
  assignFileEpisodes,
  getMedia,
  type SeasonWithEpisodesResponse,
  type UnmatchedFileResponse,
} from '@/api/media';
import { ApiClientError } from '@/lib/api';
import { episodeCode, formatBytes } from '@/lib/format';

defineProps<{
  files: UnmatchedFileResponse[];
  loading: boolean;
  canManage: boolean;
  canDeleteFile: boolean;
}>();

const emit = defineEmits<{
  assigned: [message: string];
  deleteFile: [file: UnmatchedFileResponse];
  error: [message: string];
}>();

const seasonsCache = ref<Record<string, SeasonWithEpisodesResponse[]>>({});
const loadingSeasonsFor = ref<Record<string, boolean>>({});
const selectedEpisodeByFile = ref<Record<string, string>>({});
const assigningFileId = ref<string | null>(null);

async function ensureSeasonsLoaded(mediaItemId: string): Promise<void> {
  if (seasonsCache.value[mediaItemId] || loadingSeasonsFor.value[mediaItemId]) return;
  loadingSeasonsFor.value = { ...loadingSeasonsFor.value, [mediaItemId]: true };
  try {
    const detail = await getMedia(mediaItemId);
    seasonsCache.value = { ...seasonsCache.value, [mediaItemId]: detail.seasons };
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to load episodes for series.');
  } finally {
    loadingSeasonsFor.value = { ...loadingSeasonsFor.value, [mediaItemId]: false };
  }
}

async function handleAssignEpisode(file: UnmatchedFileResponse): Promise<void> {
  const fid = String(file.file_id);
  const epId = selectedEpisodeByFile.value[fid];
  if (!epId) return;
  assigningFileId.value = fid;
  emit('error', '');
  try {
    await assignFileEpisodes(fid, { episode_ids: [epId] });
    emit('assigned', `Assigned "${file.relative_path}" to episode.`);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to assign episode.');
  } finally {
    assigningFileId.value = null;
  }
}
</script>

<template>
  <section class="space-y-2.5">
    <div
      v-if="!loading && files.length === 0"
      class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
    >
      All series and anime files are linked to episodes.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="file in files"
        :key="String(file.file_id)"
        class="p-3.5 flex flex-col lg:flex-row lg:items-center justify-between gap-3 min-w-0"
      >
        <div class="min-w-0 space-y-0.5">
          <div class="flex flex-wrap items-center gap-2">
            <RouterLink :to="`/media/${file.media_item_id}`" class="text-sm font-semibold text-fg hover:underline">
              {{ file.media_title }}
            </RouterLink>
            <span class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip">
              {{ file.library_name }} · {{ file.version_label }}
            </span>
          </div>
          <div class="font-mono text-xs text-fg break-all">{{ file.relative_path }}</div>
          <div class="font-mono text-[11px] text-muted">
            {{ formatBytes(file.size_bytes) }}
            <template v-if="file.resolution"> · {{ file.resolution }}</template>
            <template v-if="file.video_codec"> · {{ file.video_codec }}</template>
          </div>
        </div>

        <div v-if="canManage || canDeleteFile" class="flex flex-wrap items-center gap-2 shrink-0">
          <template v-if="canManage">
            <select
              v-model="selectedEpisodeByFile[String(file.file_id)]"
              aria-label="Select episode to assign"
              class="field text-base sm:text-sm w-full sm:w-56"
              @focus="ensureSeasonsLoaded(String(file.media_item_id))"
            >
              <option value="">
                {{ loadingSeasonsFor[String(file.media_item_id)] ? 'Loading episodes…' : 'Select episode…' }}
              </option>
              <optgroup
                v-for="season in seasonsCache[String(file.media_item_id)] ?? []"
                :key="season.season_number"
                :label="season.name || `Season ${season.season_number}`"
              >
                <option v-for="ep in season.episodes" :key="String(ep.id)" :value="String(ep.id)">
                  {{ episodeCode(ep.season_number, ep.episode_number) }}{{ ep.title ? ` — ${ep.title}` : '' }}
                </option>
              </optgroup>
            </select>
            <button
              type="button"
              class="btn btn-sm btn-primary"
              :disabled="!selectedEpisodeByFile[String(file.file_id)] || assigningFileId === String(file.file_id)"
              @click="handleAssignEpisode(file)"
            >
              <Loader2 v-if="assigningFileId === String(file.file_id)" class="h-3.5 w-3.5 animate-spin" />
              <span>Assign</span>
            </button>
          </template>
          <button
            v-if="canDeleteFile"
            type="button"
            class="btn btn-sm text-err"
            aria-label="Delete unmatched file"
            title="Delete unmatched file"
            @click="emit('deleteFile', file)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
  </section>
</template>

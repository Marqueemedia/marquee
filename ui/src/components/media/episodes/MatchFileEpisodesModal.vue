<script setup lang="ts">
/**
 * Modal for reassigning an existing media file to one or more episodes.
 */
import { ref, watch } from 'vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  assignFileEpisodes,
  type MediaFileResponse,
  type SeasonWithEpisodesResponse,
} from '@/api/media';
import { ApiClientError } from '@/lib/api';
import { pad2, seasonLabel } from '@/lib/episodeStatus';

const props = defineProps<{
  file: MediaFileResponse | null;
  orderedSeasons: SeasonWithEpisodesResponse[];
  canManage: boolean;
}>();

const emit = defineEmits<{
  close: [];
  saved: [];
}>();

const selectedEpisodeIds = ref<string[]>([]);
const saving = ref(false);
const error = ref('');

watch(
  () => props.file,
  (next) => {
    if (next) {
      selectedEpisodeIds.value = next.episode_ids.map(String);
      error.value = '';
    }
  },
  { immediate: true },
);

function toggleEpisode(epId: string): void {
  if (selectedEpisodeIds.value.includes(epId)) {
    selectedEpisodeIds.value = selectedEpisodeIds.value.filter((id) => id !== epId);
  } else {
    selectedEpisodeIds.value = [...selectedEpisodeIds.value, epId];
  }
}

async function saveMatch(): Promise<void> {
  if (!props.file || !props.canManage) return;
  saving.value = true;
  error.value = '';
  try {
    await assignFileEpisodes(String(props.file.id), {
      episode_ids: selectedEpisodeIds.value,
    });
    emit('close');
    emit('saved');
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to reassign file to episode.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="Boolean(file)"
    title="Match File to Episode"
    :subtitle="file?.relative_path ?? null"
    size="sm"
    :busy="saving"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <div
        v-if="error"
        role="alert"
        class="border border-err/40 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
      >
        {{ error }}
      </div>

      <div class="space-y-2">
        <div class="flex items-center justify-between gap-2">
          <span class="micro-label">
            ASSIGN TO EPISODE(S)
            <span class="text-subtle">({{ selectedEpisodeIds.length }} selected)</span>
          </span>
          <button
            v-if="selectedEpisodeIds.length > 0"
            type="button"
            class="text-xs font-mono text-muted hover:text-fg underline"
            @click="selectedEpisodeIds = []"
          >
            Unmatch (clear all)
          </button>
        </div>
        <p v-if="selectedEpisodeIds.length === 0" class="text-xs text-muted font-mono">
          Saving with no episodes selected will mark this file as unmatched.
        </p>
        <div class="max-h-72 overflow-y-auto border border-border rounded-ui divide-y divide-border bg-bg">
          <div v-for="s in orderedSeasons" :key="String(s.id)">
            <div class="px-3 py-1.5 bg-obi font-mono text-[11px] font-semibold text-muted sticky top-0">
              {{ seasonLabel(s) }}
            </div>
            <div class="divide-y divide-border/50">
              <label
                v-for="ep in s.episodes"
                :key="String(ep.id)"
                class="flex items-center gap-2.5 px-3 py-2 text-xs cursor-pointer hover:bg-obi/50"
              >
                <input
                  type="checkbox"
                  class="h-4 w-4 accent-[var(--accent)]"
                  :checked="selectedEpisodeIds.includes(String(ep.id))"
                  @change="toggleEpisode(String(ep.id))"
                />
                <span class="font-mono text-muted shrink-0">
                  S{{ pad2(ep.season_number) }}E{{ pad2(ep.episode_number) }}
                </span>
                <span class="text-fg truncate">
                  {{ ep.title || `Episode ${ep.episode_number}` }}
                </span>
              </label>
            </div>
          </div>
        </div>
      </div>
    </div>

    <template #footer>
      <div class="flex justify-end gap-2">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="saving"
          @click="emit('close')"
        >
          Cancel
        </button>
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="saving"
          @click="saveMatch"
        >
          {{ saving ? 'Saving…' : 'Save Match' }}
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>

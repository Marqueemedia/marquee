<script setup lang="ts">
/**
 * Manual single-file import modal scoped to a media detail target (`canDelete`-gated).
 */
import { reactive, ref, watch } from 'vue';
import { FolderInput, Loader2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import type { EpisodeResponse, MediaType } from '@/api/media';
import { importFile, type ImportModeDto } from '@/api/mediaManagement';
import { ApiClientError } from '@/lib/api';

const props = withDefaults(
  defineProps<{
    open: boolean;
    targetId: string | null;
    mediaTitle: string;
    mediaType: MediaType;
    episodes: EpisodeResponse[];
    canManage: boolean;
    canDelete?: boolean;
    readOnlyMode: boolean;
  }>(),
  {
    canDelete: false,
  },
);

const emit = defineEmits<{
  close: [];
  imported: [payload: { targetId: string; destinationPath: string }];
}>();

const form = reactive({
  source_path: '',
  mode: 'auto' as ImportModeDto,
  replace_existing: false,
  episode_ids: [] as string[],
});
const submitting = ref(false);
const error = ref('');

watch(
  () => [props.open, props.targetId] as const,
  ([isOpen]) => {
    if (!isOpen) return;
    form.source_path = '';
    form.mode = props.canDelete ? 'auto' : 'hardlink_or_copy';
    form.replace_existing = false;
    form.episode_ids = [];
    error.value = '';
  },
);

function toggleEpisode(epId: string): void {
  const idx = form.episode_ids.indexOf(epId);
  if (idx >= 0) form.episode_ids.splice(idx, 1);
  else form.episode_ids.push(epId);
}

async function submit(): Promise<void> {
  if (props.readOnlyMode || !props.canManage) {
    error.value = 'Manual import is disabled in Read-Only Safe Mode or without manage permission.';
    return;
  }
  if (!props.targetId || !form.source_path.trim()) {
    error.value = 'Enter the full source file path on disk.';
    return;
  }
  const targetId = props.targetId;
  submitting.value = true;
  error.value = '';
  try {
    const res = await importFile({
      version_target_id: targetId,
      source_path: form.source_path.trim(),
      mode: form.mode,
      replace_existing: form.replace_existing,
      episode_ids:
        props.mediaType !== 'movie' && form.episode_ids.length > 0
          ? form.episode_ids
          : undefined,
    });
    emit('imported', { targetId, destinationPath: res.destination_path });
    emit('close');
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Manual import failed.';
  } finally {
    submitting.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Manual File Import"
    :subtitle="mediaTitle"
    size="md"
    :busy="submitting"
    @close="emit('close')"
  >
    <form class="space-y-3" @submit.prevent="submit">
      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

      <label class="block space-y-1">
        <span class="micro-label">Source File Path on Disk</span>
        <input
          v-model="form.source_path"
          type="text"
          class="field font-mono text-base sm:text-sm"
          placeholder="/downloads/Movie.2024.2160p.mkv"
          required
        />
      </label>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Import Mode</span>
          <select v-model="form.mode" class="field text-base sm:text-sm">
            <option value="auto" :disabled="!canDelete">Auto (configured default)</option>
            <option value="hardlink_or_copy">Hardlink or Copy</option>
            <option value="copy">Copy</option>
            <option value="move" :disabled="!canDelete">Move</option>
          </select>
        </label>
        <label
          class="flex items-center gap-2 text-xs text-fg pt-5"
          :class="canDelete ? 'cursor-pointer' : 'opacity-50 cursor-not-allowed'"
          :title="!canDelete ? 'Requires library.delete permission' : undefined"
        >
          <input
            v-model="form.replace_existing"
            type="checkbox"
            :disabled="!canDelete"
            class="accent-[var(--accent)]"
          />
          <span>Replace existing file(s)</span>
        </label>
      </div>

      <div v-if="mediaType !== 'movie' && episodes.length > 0" class="space-y-1.5">
        <span class="micro-label">Assign Episodes (optional)</span>
        <div class="max-h-40 overflow-y-auto border border-border rounded-ui bg-bg divide-y divide-border">
          <label
            v-for="ep in episodes"
            :key="String(ep.id)"
            class="flex items-center gap-2 px-2.5 py-1.5 text-xs hover:bg-obi/40 cursor-pointer"
          >
            <input
              type="checkbox"
              class="accent-[var(--accent)]"
              :checked="form.episode_ids.includes(String(ep.id))"
              @change="toggleEpisode(String(ep.id))"
            />
            <span class="font-mono text-muted shrink-0">
              S{{ String(ep.season_number).padStart(2, '0') }}E{{ String(ep.episode_number).padStart(2, '0') }}
            </span>
            <span class="truncate text-fg">{{ ep.title || `Episode ${ep.episode_number}` }}</span>
          </label>
        </div>
      </div>

      <div class="flex items-center justify-end gap-2 pt-2 border-t border-border">
        <button
          type="button"
          class="btn"
          :disabled="submitting"
          @click="emit('close')"
        >
          Cancel
        </button>
        <button type="submit" class="btn btn-primary" :disabled="submitting">
          <Loader2 v-if="submitting" class="h-3.5 w-3.5 animate-spin" />
          <FolderInput v-else class="h-3.5 w-3.5" />
          <span>Import File</span>
        </button>
      </div>
    </form>
  </ArchitecturalModal>
</template>

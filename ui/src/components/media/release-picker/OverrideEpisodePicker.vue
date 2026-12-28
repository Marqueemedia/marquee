<script setup lang="ts">
/**
 * Episode selection prompt when grabbing a release that needs manual mapping.
 */
import { Download } from 'lucide-vue-next';
import type { EpisodeResponse } from '@/api/media';
import { pad2, type OverridePromptState } from './useInteractiveSearch';

defineProps<{
  prompt: OverridePromptState;
  availableEpisodes: EpisodeResponse[];
  grabbingKey: string | null;
  errorMessage?: string | null;
}>();

const emit = defineEmits<{
  cancel: [];
  toggleEpisode: [episodeId: string];
  confirm: [];
}>();
</script>

<template>
  <div class="border border-accent/40 bg-accent-soft/40 rounded-ui p-3 space-y-2.5">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div>
        <div class="micro-label text-accent">SELECT TARGET EPISODE(S) FOR OVERRIDE</div>
        <div class="font-mono text-xs text-fg break-all mt-0.5">{{ prompt.rel.title }}</div>
      </div>
      <button type="button" class="btn btn-sm" @click="emit('cancel')">Cancel</button>
    </div>
    <p v-if="errorMessage" class="alert alert-err text-xs" role="alert">{{ errorMessage }}</p>
    <div class="max-h-40 overflow-y-auto border border-border rounded-ui bg-bg divide-y divide-border/50">
      <label
        v-for="ep in availableEpisodes"
        :key="String(ep.id)"
        class="flex items-center gap-2 px-2.5 py-1.5 text-xs cursor-pointer hover:bg-obi/50"
      >
        <input
          type="checkbox"
          class="h-4 w-4 accent-[var(--accent)]"
          :checked="prompt.selectedIds.includes(String(ep.id))"
          @change="emit('toggleEpisode', String(ep.id))"
        />
        <span class="font-mono text-muted">S{{ pad2(ep.season_number) }}E{{ pad2(ep.episode_number) }}</span>
        <span class="text-fg truncate">{{ ep.title || `Episode ${ep.episode_number}` }}</span>
      </label>
    </div>
    <div class="flex items-center justify-end gap-2">
      <button
        type="button"
        class="btn btn-sm btn-primary"
        :disabled="prompt.selectedIds.length === 0 || Boolean(grabbingKey)"
        @click="emit('confirm')"
      >
        <Download class="h-3.5 w-3.5" />
        <span>Grab for {{ prompt.selectedIds.length }} Episode(s)</span>
      </button>
    </div>
  </div>
</template>

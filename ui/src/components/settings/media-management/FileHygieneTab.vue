<script setup lang="ts">
import { Save } from 'lucide-vue-next';
import type { HygienePolicy } from '@/api/mediaManagement';

defineProps<{
  hygiene: HygienePolicy;
  blockedExtText: string;
  saving: boolean;
}>();

const emit = defineEmits<{
  'update:blockedExtText': [value: string];
  save: [];
}>();
</script>

<template>
  <form
    class="border border-border bg-card rounded-ui overflow-hidden"
    @submit.prevent="emit('save')"
  >
    <header class="border-b border-border bg-obi px-4 py-2.5">
      <span class="micro-label">DOWNLOAD HYGIENE POLICY</span>
    </header>
    <div class="p-4 space-y-4">
      <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
        <input v-model="hygiene.block_no_video_torrents" type="checkbox" class="accent-[var(--accent)]" />
        <span>Reject downloads containing no video files</span>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Blocked File Extensions (comma-separated)</span>
        <textarea
          :value="blockedExtText"
          rows="3"
          class="field font-mono text-base sm:text-sm"
          @input="emit('update:blockedExtText', ($event.target as HTMLTextAreaElement).value)"
        />
      </label>
    </div>
    <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
      <button type="submit" class="btn btn-primary" :disabled="saving">
        <Save class="h-3.5 w-3.5" />
        <span>Save Hygiene Policy</span>
      </button>
    </footer>
  </form>
</template>

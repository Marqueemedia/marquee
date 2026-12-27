<script setup lang="ts">
/**
 * Download hygiene policy tab for `DownloadsSettingsView`.
 *
 * Configures blocked extensions, glob patterns, allowed exceptions, no-video rejection,
 * and packed-archive wait windows via `/api/v1/media-management/hygiene`.
 */
import { Save } from 'lucide-vue-next';
import type { HygienePolicy } from '@/api/mediaManagement';

defineProps<{
  hygiene: HygienePolicy;
  blockedExtText: string;
  blockedPatternsText: string;
  allowedPatternsText: string;
  saving: boolean;
}>();

const emit = defineEmits<{
  'update:blockedExtText': [value: string];
  'update:blockedPatternsText': [value: string];
  'update:allowedPatternsText': [value: string];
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
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="hygiene.block_no_video_torrents" type="checkbox" class="accent-[var(--accent)]" />
          <span>Reject downloads containing no video files</span>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="hygiene.block_packed_archives" type="checkbox" class="accent-[var(--accent)]" />
          <span>Block packed-archive-only downloads after wait window</span>
        </label>
      </div>

      <label class="block space-y-1 max-w-xs">
        <span class="micro-label">Packed Archive Unpack Wait (min, 0 = immediate)</span>
        <input
          v-model.number="hygiene.packed_archive_wait_mins"
          type="number"
          min="0"
          max="1440"
          class="field font-mono text-base sm:text-sm"
        />
        <p class="text-[11px] text-muted">
          Wait window for external unpackers (e.g. Unpackerr) to extract RAR/ZIP/7z releases before escalating or blocking.
        </p>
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

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Blocked Filename Patterns (glob, comma-separated)</span>
          <textarea
            :value="blockedPatternsText"
            rows="2"
            placeholder="*codec*setup*, *read_me_first*"
            class="field font-mono text-base sm:text-sm"
            @input="emit('update:blockedPatternsText', ($event.target as HTMLTextAreaElement).value)"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Allowed Exceptions (glob, comma-separated)</span>
          <textarea
            :value="allowedPatternsText"
            rows="2"
            placeholder="*.iso, *.sh"
            class="field font-mono text-base sm:text-sm"
            @input="emit('update:allowedPatternsText', ($event.target as HTMLTextAreaElement).value)"
          />
          <p class="text-[11px] text-muted">
            Exempts benign pack extras without weakening path-traversal, BiDi, NUL, or NTFS ADS blocks.
          </p>
        </label>
      </div>
    </div>
    <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
      <button type="submit" class="btn btn-primary" :disabled="saving">
        <Save class="h-3.5 w-3.5" />
        <span>Save Hygiene Policy</span>
      </button>
    </footer>
  </form>
</template>

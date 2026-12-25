<script setup lang="ts">
/**
 * Provider-specific advanced download client options (qBittorrent piece/layout/tag/category
 * overrides and SABnzbd/NZBGet recent vs. older Usenet priorities).
 * Owned by `DownloadClientFormModal.vue` via v-model props.
 */
import type { DownloadClientType } from '@/api/acquisition';

defineProps<{
  clientType: DownloadClientType;
}>();

const qbitSequentialDownload = defineModel<boolean>('qbitSequentialDownload', { required: true });
const qbitFirstLastPiecePrio = defineModel<boolean>('qbitFirstLastPiecePrio', { required: true });
const qbitForceStart = defineModel<boolean>('qbitForceStart', { required: true });
const qbitContentLayout = defineModel<'' | 'original' | 'subfolder' | 'no_subfolder'>(
  'qbitContentLayout',
  { required: true },
);
const qbitTagsText = defineModel<string>('qbitTagsText', { required: true });
const postImportCategory = defineModel<string>('postImportCategory', { required: true });

const usenetRecentPriority = defineModel<
  'default' | 'paused' | 'low' | 'normal' | 'high' | 'force'
>('usenetRecentPriority', { required: true });
const usenetOlderPriority = defineModel<
  'default' | 'paused' | 'low' | 'normal' | 'high' | 'force'
>('usenetOlderPriority', { required: true });
const usenetRecentAgeDays = defineModel<number>('usenetRecentAgeDays', { required: true });
</script>

<template>
  <!-- qBittorrent Specific Options -->
  <div
    v-if="clientType === 'qbittorrent'"
    class="space-y-3 border-t border-border pt-3"
  >
    <span class="micro-label block">qBittorrent Options</span>
    <div class="flex flex-wrap gap-4">
      <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
        <input v-model="qbitSequentialDownload" type="checkbox" class="accent-[var(--accent)]" />
        <span>Sequential Download</span>
      </label>
      <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
        <input v-model="qbitFirstLastPiecePrio" type="checkbox" class="accent-[var(--accent)]" />
        <span>First/Last Piece Priority</span>
      </label>
      <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
        <input v-model="qbitForceStart" type="checkbox" class="accent-[var(--accent)]" />
        <span>Force Start</span>
      </label>
    </div>
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
      <label class="block space-y-1">
        <span class="micro-label">Content Layout</span>
        <select v-model="qbitContentLayout" class="field text-base sm:text-xs">
          <option value="">Default</option>
          <option value="original">Original</option>
          <option value="subfolder">Create Subfolder</option>
          <option value="no_subfolder">No Subfolder</option>
        </select>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Extra Tags (comma-separated)</span>
        <input
          v-model="qbitTagsText"
          type="text"
          placeholder="marquee, auto"
          class="field font-mono text-base sm:text-xs"
        />
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Post-Import Category</span>
        <input
          v-model="postImportCategory"
          type="text"
          placeholder="imported"
          class="field font-mono text-base sm:text-xs"
        />
      </label>
    </div>
  </div>

  <!-- Usenet Priority Options (SABnzbd / NZBGet) -->
  <div
    v-if="clientType === 'sabnzbd' || clientType === 'nzbget'"
    class="space-y-2.5 border-t border-border pt-3"
  >
    <span class="micro-label block">Usenet Priorities</span>
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
      <label class="block space-y-1">
        <span class="micro-label">Recent Priority</span>
        <select v-model="usenetRecentPriority" class="field text-base sm:text-xs">
          <option value="default">Default</option>
          <option value="paused">Paused</option>
          <option value="low">Low</option>
          <option value="normal">Normal</option>
          <option value="high">High</option>
          <option value="force">Force</option>
        </select>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Older Priority</span>
        <select v-model="usenetOlderPriority" class="field text-base sm:text-xs">
          <option value="default">Default</option>
          <option value="paused">Paused</option>
          <option value="low">Low</option>
          <option value="normal">Normal</option>
          <option value="high">High</option>
          <option value="force">Force</option>
        </select>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Recent Age (Days)</span>
        <input
          v-model.number="usenetRecentAgeDays"
          type="number"
          min="1"
          max="3650"
          class="field font-mono text-base sm:text-xs"
        />
      </label>
    </div>
  </div>
</template>

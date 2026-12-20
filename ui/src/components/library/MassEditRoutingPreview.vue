<script setup lang="ts">
/**
 * Post-edit routing rule match preview panel for `MassEditModal.vue`.
 *
 * Displays targets that newly match a library routing rule after mass editing, highlights
 * collision handling (`Keep both`), and toggles on-disk file relocation (disabled in Read-Only mode).
 */
import { ArrowRight } from 'lucide-vue-next';
import type { ReconcileItemPreviewResponse } from '@/api/routing';

defineProps<{
  matches: ReconcileItemPreviewResponse[];
  moveFiles: boolean;
  busy: boolean;
  readOnlyMode: boolean;
}>();

const emit = defineEmits<{
  'update:moveFiles': [value: boolean];
}>();
</script>

<template>
  <div class="border border-accent/40 bg-accent-soft px-3.5 py-2.5 rounded-ui text-xs text-fg space-y-1">
    <div class="font-semibold text-accent">
      Routing Rule Matched ({{ matches.length }} target{{ matches.length === 1 ? '' : 's' }})
    </div>
    <p class="text-muted leading-relaxed">
      Your mass edit changes were saved. The following edited target{{ matches.length === 1 ? '' : 's' }} now match a library routing rule and can be moved now:
    </p>
  </div>

  <div class="max-h-56 overflow-y-auto divide-y divide-border border border-border rounded-ui bg-bg">
    <div
      v-for="item in matches"
      :key="String(item.version_target_id)"
      class="px-3 py-2 text-xs space-y-0.5"
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span class="font-medium text-fg">
          {{ item.title }}<span v-if="item.year" class="text-muted"> ({{ item.year }})</span>
        </span>
        <span class="px-1.5 py-0.5 font-mono text-[10px] border border-accent/40 bg-accent-soft text-accent rounded-chip">
          {{ item.matched_rule_name }}
        </span>
      </div>
      <div class="flex flex-wrap items-center gap-1.5 font-mono text-[11px] text-muted">
        <span>{{ item.current_library_name }}</span>
        <ArrowRight class="h-3 w-3 shrink-0" />
        <span class="text-fg">{{ item.dest_library_name }}</span>
        <span class="truncate">({{ item.dest_root_folder_path }})</span>
        <span
          v-if="item.collision.level !== 'none'"
          class="px-1.5 py-0.5 text-[10px] bg-warn-soft text-warn rounded-chip"
        >
          Keep both
        </span>
      </div>
    </div>
  </div>

  <label class="inline-flex min-h-10 sm:min-h-0 items-center gap-2 text-xs text-fg cursor-pointer">
    <input
      :checked="moveFiles"
      type="checkbox"
      :disabled="busy || readOnlyMode"
      class="accent-[var(--accent)]"
      @change="emit('update:moveFiles', ($event.target as HTMLInputElement).checked)"
    />
    <span>
      Move media files &amp; sidecars on disk
      <span v-if="readOnlyMode" class="text-muted">(disabled in Read-Only Safe Mode)</span>
    </span>
  </label>
</template>

<script setup lang="ts">
/**
 * Bulk Actions panel (Auto-Search, Organize & Rename, Remove Selected) and inline
 * confirmation sections rendered inside `MassEditModal`.
 */
import { FolderSync, Loader2, Trash2, Zap } from 'lucide-vue-next';

defineProps<{
  activeCount: number;
  hasChanges: boolean;
  tagConflict: boolean;
  isBusy: boolean;
  searchingBulk: boolean;
  organizingBulk: boolean;
  deletingBulk: boolean;
  savingApplyAndSearch: boolean;
  deleteProgress: { current: number; total: number };
  canGrab: boolean;
  canDelete: boolean;
  readOnlyMode: boolean;
  recycleBinPath: string | null;
}>();

const confirmBulkSearch = defineModel<boolean>('confirmBulkSearch', { required: true });
const confirmBulkOrganize = defineModel<boolean>('confirmBulkOrganize', { required: true });
const confirmBulkDelete = defineModel<boolean>('confirmBulkDelete', { required: true });
const deleteFilesOnRemove = defineModel<boolean>('deleteFilesOnRemove', { required: true });
const addExclusionsOnDelete = defineModel<boolean>('addExclusionsOnDelete', { required: true });

const emit = defineEmits<{
  runBulkSearch: [];
  applyAndSearch: [];
  runBulkOrganize: [];
  runBulkDelete: [];
}>();
</script>

<template>
  <div class="border-t border-border pt-3 space-y-2.5">
    <span class="micro-label">BULK ACTIONS</span>
    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="btn btn-sm"
        :disabled="!canGrab || isBusy || activeCount === 0"
        :title="!canGrab ? 'Requires queue.manage permission' : undefined"
        @click="
          confirmBulkSearch = !confirmBulkSearch;
          if (confirmBulkSearch) {
            confirmBulkOrganize = false;
            confirmBulkDelete = false;
          }
        "
      >
        <Loader2 v-if="searchingBulk" class="h-3.5 w-3.5 animate-spin" />
        <Zap v-else class="h-3.5 w-3.5" />
        <span>Auto-Search Selected ({{ activeCount }})…</span>
      </button>
      <button
        type="button"
        class="btn btn-sm"
        :disabled="readOnlyMode || isBusy || activeCount === 0"
        :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : undefined"
        @click="
          confirmBulkOrganize = !confirmBulkOrganize;
          if (confirmBulkOrganize) {
            confirmBulkSearch = false;
            confirmBulkDelete = false;
          }
        "
      >
        <Loader2 v-if="organizingBulk" class="h-3.5 w-3.5 animate-spin" />
        <FolderSync v-else class="h-3.5 w-3.5" />
        <span>Organize &amp; Rename ({{ activeCount }})…</span>
      </button>
      <button
        v-if="canDelete"
        type="button"
        class="btn btn-sm text-err"
        :disabled="isBusy || activeCount === 0"
        @click="
          confirmBulkDelete = !confirmBulkDelete;
          if (confirmBulkDelete) {
            confirmBulkSearch = false;
            confirmBulkOrganize = false;
          }
        "
      >
        <Trash2 class="h-3.5 w-3.5" />
        <span>Remove Selected…</span>
      </button>
    </div>

    <div
      v-if="confirmBulkSearch && canGrab"
      class="border border-accent/40 bg-accent-soft rounded-ui p-3 space-y-2.5 text-xs"
    >
      <p class="text-fg font-medium">
        {{
          hasChanges
            ? `Save your edits above and queue background search for ${activeCount} selected target(s)?`
            : `Queue background search and auto-grab for ${activeCount} selected target(s)?`
        }}
      </p>
      <p class="text-[11px] text-muted">
        Runs in the background paced to your indexer rate limits so you can close this modal and keep browsing.
      </p>
      <div class="flex flex-wrap items-center justify-end gap-2 pt-1">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="isBusy"
          @click="confirmBulkSearch = false"
        >
          Cancel
        </button>
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="isBusy || activeCount === 0 || (hasChanges && tagConflict)"
          @click="hasChanges ? emit('applyAndSearch') : emit('runBulkSearch')"
        >
          <Loader2 v-if="searchingBulk || savingApplyAndSearch" class="h-3.5 w-3.5 animate-spin" />
          <span>
            {{
              hasChanges
                ? `Save & Start Auto-Search (${activeCount})`
                : `Start Auto-Search (${activeCount})`
            }}
          </span>
        </button>
      </div>
    </div>

    <div
      v-if="confirmBulkOrganize && !readOnlyMode"
      class="border border-warn/40 bg-warn-soft rounded-ui p-3 space-y-2.5 text-xs"
    >
      <p class="text-warn font-medium">
        Rename and organize files on disk for {{ activeCount }} selected target(s) using
        your active Media Management naming templates?
      </p>
      <p class="text-[11px] text-muted">
        Existing files on disk will be moved/renamed in the background. Use Media Management
        Settings &rarr; Bulk Organize if you want to inspect per-file diffs first.
      </p>
      <div class="flex items-center justify-end gap-2 pt-1">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="organizingBulk"
          @click="confirmBulkOrganize = false"
        >
          Cancel
        </button>
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="organizingBulk || activeCount === 0"
          @click="emit('runBulkOrganize')"
        >
          <Loader2 v-if="organizingBulk" class="h-3.5 w-3.5 animate-spin" />
          <span>Confirm Organize &amp; Rename</span>
        </button>
      </div>
    </div>

    <div
      v-if="confirmBulkDelete && canDelete"
      class="border border-err/40 bg-err-soft rounded-ui p-3 space-y-2.5 text-xs"
    >
      <p class="text-err font-medium">
        {{
          deleteFilesOnRemove && !readOnlyMode
            ? `Remove ${activeCount} target(s) from Marquee and delete their media files from disk?`
            : `Remove ${activeCount} target(s) from Marquee? Files on disk will be preserved.`
        }}
      </p>
      <div class="flex flex-col gap-1.5">
        <label
          class="inline-flex items-center gap-2 text-fg"
          :class="readOnlyMode ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'"
          :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : undefined"
        >
          <input
            v-model="deleteFilesOnRemove"
            type="checkbox"
            :disabled="readOnlyMode || isBusy"
            class="accent-[var(--accent)]"
          />
          <span>Also delete media files from disk</span>
        </label>
        <p
          v-if="deleteFilesOnRemove && !readOnlyMode"
          class="pl-6 text-[11px] font-mono text-muted break-all"
        >
          {{
            recycleBinPath
              ? `Recycle Bin enabled: deleted files move to ${recycleBinPath}.`
              : 'Recycle Bin is off: files will be permanently deleted from disk.'
          }}
        </p>
        <label class="inline-flex items-center gap-2 text-fg cursor-pointer">
          <input
            v-model="addExclusionsOnDelete"
            type="checkbox"
            :disabled="isBusy"
            class="accent-[var(--accent)]"
          />
          <span>Add removed items to import exclusion list</span>
        </label>
      </div>
      <div class="flex gap-2">
        <button
          type="button"
          class="btn btn-sm bg-err text-white border-err"
          :disabled="isBusy"
          @click="emit('runBulkDelete')"
        >
          <Loader2 v-if="deletingBulk" class="h-3.5 w-3.5 animate-spin" />
          <span v-if="deletingBulk && deleteProgress.total > 0">
            Removing {{ deleteProgress.current }} / {{ deleteProgress.total }}…
          </span>
          <span v-else>Confirm Remove ({{ activeCount }})</span>
        </button>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="isBusy"
          @click="confirmBulkDelete = false"
        >
          Cancel
        </button>
      </div>
    </div>
  </div>
</template>

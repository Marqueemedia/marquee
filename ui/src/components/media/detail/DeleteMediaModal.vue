<script setup lang="ts">
/**
 * Confirmation modal for deleting a version target or entire media item.
 */
import { computed, ref, watch } from 'vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import { deleteMedia, type MediaItemDetailResponse } from '@/api/media';
import { deleteTarget, type VersionTargetDetailResponse } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';

const props = defineProps<{
  deleteMediaOpen: boolean;
  removeTargetId: string | null;
  media: MediaItemDetailResponse;
  targets: VersionTargetDetailResponse[];
  activeTarget: VersionTargetDetailResponse | null;
  canDelete: boolean;
  readOnlyMode: boolean;
  recycleBinPath: string | null;
  libraryNameForId: (libraryId: string | number) => string;
}>();

const emit = defineEmits<{
  'update:deleteMediaOpen': [value: boolean];
  'update:removeTargetId': [value: string | null];
  'update:deletingMedia': [value: boolean];
  targetRemoved: [deletedTargetId: string];
  mediaDeleted: [];
}>();

const deleteMediaScope = ref<'active_target' | 'all_libraries'>('all_libraries');
const deleteMediaFiles = ref(false);
const deleteMediaExclusion = ref(false);
const deletingMedia = ref(false);
const deleteMediaError = ref<string | null>(null);

const removeTargetDeleteFiles = ref(false);
const removingTarget = ref(false);
const removeError = ref<string | null>(null);

const totalMediaFilesCount = computed(() =>
  props.targets.reduce((acc, t) => acc + (t.summary.file_count || 0), 0),
);

const totalMediaSizeBytes = computed(() =>
  props.targets.reduce((acc, t) => acc + (t.summary.total_size_bytes || 0), 0),
);

const removingTargetObj = computed(
  () => props.targets.find((t) => String(t.summary.id) === props.removeTargetId) ?? null,
);

const deleteSelectedFilesCount = computed(() => {
  if (props.targets.length > 1 && deleteMediaScope.value === 'active_target') {
    return props.activeTarget?.summary.file_count ?? 0;
  }
  return totalMediaFilesCount.value;
});

watch(deleteSelectedFilesCount, (count) => {
  if (count === 0 && deleteMediaFiles.value) {
    deleteMediaFiles.value = false;
  }
});

watch(
  () => props.media.id,
  () => {
    deletingMedia.value = false;
    emit('update:deletingMedia', false);
    removingTarget.value = false;
    deleteMediaError.value = null;
    removeError.value = null;
  },
);

watch(
  () => props.deleteMediaOpen,
  (isOpen) => {
    if (!isOpen) return;
    deleteMediaScope.value = props.targets.length > 1 ? 'active_target' : 'all_libraries';
    deleteMediaFiles.value = false;
    deleteMediaExclusion.value = false;
    deleteMediaError.value = null;
  },
);

watch(
  () => props.removeTargetId,
  (nextId) => {
    if (!nextId) return;
    removeTargetDeleteFiles.value = false;
    removeError.value = null;
  },
);

async function confirmDeleteMedia(): Promise<void> {
  if (!props.canDelete) return;
  const itemId = String(props.media.id);
  deletingMedia.value = true;
  emit('update:deletingMedia', true);
  deleteMediaError.value = null;
  const deleteDiskFiles = props.readOnlyMode ? false : deleteMediaFiles.value;
  try {
    if (props.targets.length > 1 && deleteMediaScope.value === 'active_target' && props.activeTarget) {
      const deletedTargetId = String(props.activeTarget.summary.id);
      await deleteTarget(deletedTargetId, { deleteFiles: deleteDiskFiles });
      if (String(props.media.id) !== itemId) return;
      emit('update:deleteMediaOpen', false);
      emit('targetRemoved', deletedTargetId);
      return;
    }
    await deleteMedia(itemId, {
      deleteFiles: deleteDiskFiles,
      addImportExclusion: deleteMediaExclusion.value,
    });
    if (String(props.media.id) !== itemId) return;
    emit('update:deleteMediaOpen', false);
    emit('mediaDeleted');
  } catch (err) {
    if (String(props.media.id) !== itemId) return;
    deleteMediaError.value =
      err instanceof ApiClientError ? err.message : 'Failed to delete title from library.';
  } finally {
    deletingMedia.value = false;
    emit('update:deletingMedia', false);
  }
}

async function confirmRemoveTarget(): Promise<void> {
  if (!props.removeTargetId || !props.canDelete) return;
  const itemId = String(props.media.id);
  const deletedId = props.removeTargetId;
  removingTarget.value = true;
  removeError.value = null;
  try {
    await deleteTarget(deletedId, {
      deleteFiles: props.readOnlyMode ? false : removeTargetDeleteFiles.value,
    });
    if (String(props.media.id) !== itemId) return;
    emit('update:removeTargetId', null);
    emit('targetRemoved', deletedId);
  } catch (err) {
    if (String(props.media.id) !== itemId) return;
    removeError.value = err instanceof ApiClientError ? err.message : 'Failed to delete version.';
  } finally {
    removingTarget.value = false;
  }
}
</script>

<template>
  <!-- Delete Title / Multi-Library Copy Confirmation -->
  <ConfirmModal
    :open="deleteMediaOpen"
    :title="targets.length > 1 ? `Remove '${media.title}'` : `Delete '${media.title}' from Library`"
    :message="
      targets.length > 1
        ? `'${media.title}' has ${targets.length} version copies. Choose whether to remove only the active copy or delete the title from all libraries.`
        : `Remove '${media.title}' and its version target from Marquee?`
    "
    :confirm-label="
      targets.length > 1 && deleteMediaScope === 'active_target' ? 'Remove Copy' : 'Delete Title'
    "
    danger
    :busy="deletingMedia"
    :error="deleteMediaError"
    @close="emit('update:deleteMediaOpen', false)"
    @confirm="confirmDeleteMedia"
  >
    <div class="space-y-3 pt-1">
      <div v-if="targets.length > 1 && activeTarget" class="space-y-2">
        <label
          class="flex items-start gap-2.5 border p-2.5 rounded-ui text-xs cursor-pointer transition-colors"
          :class="
            deleteMediaScope === 'active_target'
              ? 'border-accent bg-accent-soft text-fg'
              : 'border-border bg-bg text-muted'
          "
        >
          <input
            v-model="deleteMediaScope"
            type="radio"
            value="active_target"
            class="mt-0.5 accent-[var(--accent)]"
          />
          <span class="min-w-0 flex-1">
            <span class="block font-semibold text-fg">
              Remove from {{ libraryNameForId(activeTarget.summary.library_id) }} only
            </span>
            <span class="block font-mono text-[11px] text-muted">
              Version "{{ activeTarget.summary.label }}" ·
              {{ activeTarget.summary.file_count }}
              {{ activeTarget.summary.file_count === 1 ? 'file' : 'files' }}
              <template v-if="activeTarget.summary.total_size_bytes > 0">
                · {{ formatBytes(activeTarget.summary.total_size_bytes) }}
              </template>
            </span>
          </span>
        </label>

        <label
          class="flex items-start gap-2.5 border p-2.5 rounded-ui text-xs cursor-pointer transition-colors"
          :class="
            deleteMediaScope === 'all_libraries'
              ? 'border-err/60 bg-err-soft text-fg'
              : 'border-border bg-bg text-muted'
          "
        >
          <input
            v-model="deleteMediaScope"
            type="radio"
            value="all_libraries"
            class="mt-0.5 accent-[var(--accent)]"
          />
          <span class="min-w-0 flex-1">
            <span class="block font-semibold text-fg">
              Delete title from all libraries ({{ targets.length }} versions)
            </span>
            <span class="mt-1 block space-y-0.5 font-mono text-[10px] text-muted">
              <span
                v-for="t in targets"
                :key="String(t.summary.id)"
                class="block truncate"
              >
                • {{ libraryNameForId(t.summary.library_id) }} — {{ t.summary.label }}
                ({{ t.summary.file_count }} {{ t.summary.file_count === 1 ? 'file' : 'files' }})
              </span>
            </span>
          </span>
        </label>
      </div>

      <div
        v-else-if="totalMediaFilesCount > 0"
        class="border border-border bg-bg px-3 py-2 font-mono text-[11px] text-muted tabular-nums rounded-ui"
      >
        {{ targets.length }} {{ targets.length === 1 ? 'version' : 'versions' }} ·
        {{ totalMediaFilesCount }} {{ totalMediaFilesCount === 1 ? 'file' : 'files' }}
        <span v-if="totalMediaSizeBytes > 0"> · {{ formatBytes(totalMediaSizeBytes) }}</span>
      </div>

      <label class="flex items-start gap-2 text-xs text-fg cursor-pointer">
        <input
          v-model="deleteMediaFiles"
          type="checkbox"
          class="mt-0.5 accent-[var(--accent)]"
          :disabled="readOnlyMode || deleteSelectedFilesCount === 0"
        />
        <span>
          {{
            targets.length > 1 && deleteMediaScope === 'active_target'
              ? 'Delete media files for this copy from disk'
              : 'Delete all media files from disk'
          }}
          <span class="block text-[11px] text-muted">
            {{
              readOnlyMode
                ? 'Disabled in Read-Only Safe Mode (files on disk will not be touched).'
                : recycleBinPath
                  ? `Files will be moved to the recycle bin (${recycleBinPath}).`
                  : 'Files will be permanently deleted from disk. This cannot be undone.'
            }}
          </span>
        </span>
      </label>

      <label
        v-if="targets.length <= 1 || deleteMediaScope === 'all_libraries'"
        class="flex items-start gap-2 text-xs text-fg cursor-pointer"
      >
        <input
          v-model="deleteMediaExclusion"
          type="checkbox"
          class="mt-0.5 accent-[var(--accent)]"
        />
        <span>Add to import exclusion list (prevent automatic re-add from lists or scans)</span>
      </label>
    </div>
  </ConfirmModal>

  <!-- Delete Individual Version Confirmation -->
  <ConfirmModal
    :open="Boolean(removeTargetId)"
    :title="removingTargetObj ? `Delete Version '${removingTargetObj.summary.label}'` : 'Delete Version'"
    message="Remove this version target from Marquee? Other versions of this title will remain intact."
    confirm-label="Delete Version"
    danger
    :busy="removingTarget"
    :error="removeError"
    @close="emit('update:removeTargetId', null)"
    @confirm="confirmRemoveTarget"
  >
    <div class="space-y-2.5 pt-1">
      <div
        v-if="removingTargetObj && removingTargetObj.summary.file_count > 0"
        class="border border-border bg-bg px-3 py-2 font-mono text-[11px] text-muted tabular-nums rounded-ui"
      >
        {{ removingTargetObj.summary.file_count }}
        {{ removingTargetObj.summary.file_count === 1 ? 'file' : 'files' }}
        <span v-if="removingTargetObj.summary.total_size_bytes > 0">
          · {{ formatBytes(removingTargetObj.summary.total_size_bytes) }}
        </span>
      </div>

      <label class="flex items-start gap-2 text-xs text-fg cursor-pointer">
        <input
          v-model="removeTargetDeleteFiles"
          type="checkbox"
          class="mt-0.5 accent-[var(--accent)]"
          :disabled="readOnlyMode || (removingTargetObj?.summary.file_count ?? 0) === 0"
        />
        <span>
          Delete attached files for this version from disk
          <span class="block text-[11px] text-muted">
            {{
              readOnlyMode
                ? 'Disabled in Read-Only Safe Mode (files on disk will not be touched).'
                : recycleBinPath
                  ? `Files will be moved to the recycle bin (${recycleBinPath}).`
                  : 'Files will be permanently deleted from disk. This cannot be undone.'
            }}
          </span>
        </span>
      </label>
    </div>
  </ConfirmModal>
</template>

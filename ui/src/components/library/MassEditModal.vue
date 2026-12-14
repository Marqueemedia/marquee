<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import { FolderSync, Loader2, Trash2, Zap } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { automaticSearch } from '@/api/acquisition';
import type { RootFolderResponse } from '@/api/libraries';
import { applyOrganizeBulk } from '@/api/mediaManagement';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { listTags, type TagResponse } from '@/api/tags';
import { bulkEditTargets, deleteTarget, type MinimumAvailability } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { qualityProfileOptionLabel } from '@/lib/quality';
import { useJobsStore } from '@/stores/jobs';

const BULK_EDIT_CHUNK_SIZE = 500;

const props = withDefaults(
  defineProps<{
    open: boolean;
    targetIds: string[];
    profiles?: QualityProfileResponse[];
    tags?: TagResponse[];
    rootFolders?: RootFolderResponse[];
    canDelete?: boolean;
    canGrab?: boolean;
    readOnlyMode?: boolean;
    recycleBinPath?: string | null;
  }>(),
  {
    profiles: undefined,
    tags: undefined,
    rootFolders: () => [],
    canDelete: false,
    canGrab: false,
    readOnlyMode: false,
    recycleBinPath: null,
  },
);

const emit = defineEmits<{
  close: [];
  saved: [];
  removed: [targetIds: string[]];
}>();

const fetchedProfiles = ref<QualityProfileResponse[]>([]);
const fetchedTags = ref<TagResponse[]>([]);

const effectiveProfiles = computed(() =>
  props.profiles && props.profiles.length > 0 ? props.profiles : fetchedProfiles.value,
);
const effectiveTags = computed(() =>
  props.tags && props.tags.length > 0 ? props.tags : fetchedTags.value,
);

const monitoredChoice = ref<'unchanged' | 'true' | 'false'>('unchanged');
const profileId = ref<string>('');
const minAvailability = ref<'' | MinimumAvailability>('');
const rootFolderId = ref<string>('');
const addTagId = ref<string>('');
const removeTagId = ref<string>('');
const jobsStore = useJobsStore();
const saving = ref(false);
const searchingBulk = ref(false);
const organizingBulk = ref(false);
const deletingBulk = ref(false);
const searchProgress = ref({ current: 0, total: 0 });
const deleteProgress = ref({ current: 0, total: 0 });
const confirmBulkSearch = ref(false);
const confirmBulkOrganize = ref(false);
const confirmBulkDelete = ref(false);
let searchCancelled = false;

onUnmounted(() => {
  searchCancelled = true;
});
const deleteFilesOnRemove = ref(false);
const addExclusionsOnDelete = ref(false);
const errorMsg = ref('');
const statusMsg = ref('');

const isBusy = computed(
  () => saving.value || searchingBulk.value || organizingBulk.value || deletingBulk.value,
);
const tagConflict = computed(() => addTagId.value !== '' && addTagId.value === removeTagId.value);

const hasChanges = computed(
  () =>
    monitoredChoice.value !== 'unchanged' ||
    profileId.value !== '' ||
    minAvailability.value !== '' ||
    rootFolderId.value !== '' ||
    addTagId.value !== '' ||
    removeTagId.value !== '',
);

async function loadOptions(): Promise<void> {
  const needProfiles = !props.profiles || props.profiles.length === 0;
  const needTags = !props.tags || props.tags.length === 0;
  if (!needProfiles && !needTags) return;
  try {
    const [p, t] = await Promise.all([
      needProfiles ? listQualityProfiles() : Promise.resolve(null),
      needTags ? listTags() : Promise.resolve(null),
    ]);
    if (p) fetchedProfiles.value = p;
    if (t) fetchedTags.value = t;
  } catch {
    // non-fatal
  }
}

async function applyBulk(): Promise<void> {
  if (props.targetIds.length === 0 || !hasChanges.value || tagConflict.value || isBusy.value) return;
  saving.value = true;
  errorMsg.value = '';
  try {
    const qualityProfilePatch =
      profileId.value === ''
        ? undefined
        : profileId.value === '__clear__'
          ? null
          : profileId.value;
    const monitoredPatch =
      monitoredChoice.value === 'unchanged' ? undefined : monitoredChoice.value === 'true';
    for (let i = 0; i < props.targetIds.length; i += BULK_EDIT_CHUNK_SIZE) {
      const chunk = props.targetIds.slice(i, i + BULK_EDIT_CHUNK_SIZE);
      await bulkEditTargets({
        target_ids: chunk,
        monitored: monitoredPatch,
        quality_profile_id: qualityProfilePatch,
        minimum_availability: minAvailability.value || undefined,
        root_folder_id: rootFolderId.value || undefined,
        add_tag_ids: addTagId.value ? [addTagId.value] : undefined,
        remove_tag_ids: removeTagId.value ? [removeTagId.value] : undefined,
      });
    }
    emit('saved');
    emit('close');
  } catch (err) {
    errorMsg.value = err instanceof ApiClientError ? err.message : 'Bulk update failed.';
  } finally {
    saving.value = false;
  }
}

function cancelBulkSearch(): void {
  searchCancelled = true;
}

async function runBulkSearch(): Promise<void> {
  if (props.targetIds.length === 0 || !props.canGrab || isBusy.value) return;
  confirmBulkSearch.value = false;
  searchingBulk.value = true;
  searchCancelled = false;
  errorMsg.value = '';
  statusMsg.value = '';
  const ids = [...props.targetIds];
  searchProgress.value = { current: 0, total: ids.length };
  let searched = 0;
  let grabbed = 0;
  let delayed = 0;
  const failures: string[] = [];
  try {
    for (let i = 0; i < ids.length; i += 1) {
      if (searchCancelled) break;
      const tid = ids[i];
      searchProgress.value = { current: i + 1, total: ids.length };
      try {
        const res = await automaticSearch({ version_target_id: tid });
        searched += 1;
        grabbed += res.grabbed ?? 0;
        delayed += res.delayed ?? 0;
        if (res.grab_errors?.length) {
          failures.push(...res.grab_errors);
        }
        if (res.indexer_errors?.length) {
          failures.push(...res.indexer_errors);
        }
      } catch (err) {
        failures.push(err instanceof ApiClientError ? err.message : 'Search failed');
      }
    }
    if (searched > 0 || searchCancelled) {
      const parts = [
        searchCancelled
          ? `Cancelled after searching ${searched} of ${ids.length} target(s).`
          : `Searched ${searched} of ${ids.length} target(s).`,
      ];
      if (grabbed > 0) parts.push(`Grabbed ${grabbed}.`);
      if (delayed > 0) parts.push(`Queued ${delayed} (delayed).`);
      statusMsg.value = parts.join(' ');
    }
    if (failures.length > 0) {
      const unique = Array.from(new Set(failures));
      errorMsg.value = `${failures.length} error(s): ${unique.slice(0, 3).join('; ')}`;
    }
  } finally {
    searchingBulk.value = false;
    searchCancelled = false;
    searchProgress.value = { current: 0, total: 0 };
  }
}

async function runBulkOrganize(): Promise<void> {
  if (props.targetIds.length === 0 || props.readOnlyMode || isBusy.value) return;
  organizingBulk.value = true;
  errorMsg.value = '';
  statusMsg.value = '';
  try {
    const job = await applyOrganizeBulk({ target_ids: [...props.targetIds] });
    jobsStore.track(job.job_id, 'organize_apply_bulk');
    confirmBulkOrganize.value = false;
    statusMsg.value = `Queued bulk organize & rename job #${job.job_id} for ${props.targetIds.length} target(s).`;
  } catch (err) {
    errorMsg.value = err instanceof ApiClientError ? err.message : 'Failed to queue bulk organize.';
  } finally {
    organizingBulk.value = false;
  }
}

async function runBulkDelete(): Promise<void> {
  if (props.targetIds.length === 0 || !props.canDelete || isBusy.value) return;
  deletingBulk.value = true;
  errorMsg.value = '';
  statusMsg.value = '';
  const ids = [...props.targetIds];
  deleteProgress.value = { current: 0, total: ids.length };
  const removedIds: string[] = [];
  const failures: string[] = [];
  const shouldDeleteFiles = deleteFilesOnRemove.value && !props.readOnlyMode;
  try {
    for (let i = 0; i < ids.length; i += 1) {
      const tid = ids[i];
      deleteProgress.value = { current: i + 1, total: ids.length };
      try {
        await deleteTarget(tid, {
          deleteFiles: shouldDeleteFiles,
          addImportExclusion: addExclusionsOnDelete.value,
        });
        removedIds.push(tid);
      } catch (err) {
        failures.push(err instanceof ApiClientError ? err.message : 'Remove failed');
      }
    }
    confirmBulkOrganize.value = false;
    confirmBulkDelete.value = false;
    if (removedIds.length > 0) {
      emit('removed', removedIds);
    }
    if (failures.length === 0) {
      emit('close');
    } else {
      const unique = Array.from(new Set(failures));
      errorMsg.value = `Removed ${removedIds.length} of ${ids.length}; ${failures.length} failed: ${unique.slice(0, 3).join('; ')}`;
    }
  } finally {
    deletingBulk.value = false;
    deleteProgress.value = { current: 0, total: 0 };
  }
}

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) return;
    errorMsg.value = '';
    statusMsg.value = '';
    confirmBulkSearch.value = false;
    confirmBulkOrganize.value = false;
    confirmBulkDelete.value = false;
    deleteFilesOnRemove.value = false;
    addExclusionsOnDelete.value = false;
    monitoredChoice.value = 'unchanged';
    profileId.value = '';
    minAvailability.value = '';
    rootFolderId.value = '';
    addTagId.value = '';
    removeTagId.value = '';
    void loadOptions();
  },
);
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :busy="isBusy"
    :title="`Mass Edit (${targetIds.length} selected)`"
    size="md"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <p class="text-xs text-muted">
        Only fields you change below will be updated across the selected targets.
      </p>

      <div
        v-if="errorMsg"
        role="alert"
        class="border border-err/50 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
      >
        {{ errorMsg }}
      </div>

      <div
        v-if="tagConflict"
        role="alert"
        class="border border-warn/50 bg-warn-soft px-3 py-2 text-xs text-warn rounded-ui"
      >
        Add Tag and Remove Tag cannot be the same tag.
      </div>

      <div
        v-if="statusMsg"
        role="status"
        class="border border-ok/40 bg-ok-soft px-3 py-2 text-xs font-mono text-ok rounded-ui"
      >
        {{ statusMsg }}
      </div>

      <div class="grid gap-3 sm:grid-cols-2">
        <div class="space-y-1">
          <label for="mass-edit-monitoring" class="block micro-label">Monitoring</label>
          <select
            id="mass-edit-monitoring"
            v-model="monitoredChoice"
            :disabled="isBusy"
            class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
          >
            <option value="unchanged">No Change</option>
            <option value="true">Monitor</option>
            <option value="false">Unmonitor</option>
          </select>
        </div>

        <div class="space-y-1">
          <label for="mass-edit-profile" class="block micro-label">Quality Profile</label>
          <select
            id="mass-edit-profile"
            v-model="profileId"
            :disabled="isBusy"
            class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
          >
            <option value="">No Change</option>
            <option value="__clear__">Clear (No Profile)</option>
            <option v-for="p in effectiveProfiles" :key="String(p.id)" :value="String(p.id)">
              {{ qualityProfileOptionLabel(p) }}
            </option>
          </select>
        </div>

        <div class="space-y-1">
          <label for="mass-edit-min-avail" class="block micro-label">Minimum Availability</label>
          <select
            id="mass-edit-min-avail"
            v-model="minAvailability"
            :disabled="isBusy"
            class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
          >
            <option value="">No Change</option>
            <option value="announced">Announced</option>
            <option value="in_cinemas">In Cinemas</option>
            <option value="released">Released</option>
          </select>
        </div>

        <div v-if="rootFolders.length > 1" class="space-y-1">
          <label for="mass-edit-root-folder" class="block micro-label">Root Folder</label>
          <select
            id="mass-edit-root-folder"
            v-model="rootFolderId"
            :disabled="isBusy"
            class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
          >
            <option value="">No Change</option>
            <option v-for="rf in rootFolders" :key="String(rf.id)" :value="String(rf.id)">
              {{ rf.path }}
            </option>
          </select>
        </div>

        <div class="space-y-1">
          <label for="mass-edit-add-tag" class="block micro-label">Add Tag</label>
          <select
            id="mass-edit-add-tag"
            v-model="addTagId"
            :disabled="isBusy"
            class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
          >
            <option value="">None</option>
            <option v-for="t in effectiveTags" :key="String(t.id)" :value="String(t.id)">
              {{ t.name }}
            </option>
          </select>
        </div>

        <div class="space-y-1" :class="rootFolders.length > 1 ? '' : 'sm:col-span-2'">
          <label for="mass-edit-remove-tag" class="block micro-label">Remove Tag</label>
          <select
            id="mass-edit-remove-tag"
            v-model="removeTagId"
            :disabled="isBusy"
            class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
          >
            <option value="">None</option>
            <option v-for="t in effectiveTags" :key="String(t.id)" :value="String(t.id)">
              {{ t.name }}
            </option>
          </select>
        </div>
      </div>

      <!-- Bulk Actions: Search & Remove -->
      <div class="border-t border-border pt-3 space-y-2.5">
        <span class="micro-label">BULK ACTIONS</span>
        <div class="flex flex-wrap items-center gap-2">
          <button
            v-if="searchingBulk"
            type="button"
            class="btn btn-sm text-warn"
            @click="cancelBulkSearch"
          >
            <Loader2 class="h-3.5 w-3.5 animate-spin" />
            <span>
              Stop Search ({{ searchProgress.current }} / {{ searchProgress.total }})
            </span>
          </button>
          <button
            v-else
            type="button"
            class="btn btn-sm"
            :disabled="!canGrab || isBusy || targetIds.length === 0"
            :title="!canGrab ? 'Requires queue.manage permission' : undefined"
            @click="
              confirmBulkSearch = !confirmBulkSearch;
              if (confirmBulkSearch) {
                confirmBulkOrganize = false;
                confirmBulkDelete = false;
              }
            "
          >
            <Zap class="h-3.5 w-3.5" />
            <span>Auto-Search Selected ({{ targetIds.length }})…</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="readOnlyMode || isBusy || targetIds.length === 0"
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
            <span>Organize &amp; Rename ({{ targetIds.length }})…</span>
          </button>
          <button
            v-if="canDelete"
            type="button"
            class="btn btn-sm text-err"
            :disabled="isBusy || targetIds.length === 0"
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
            Query indexers and automatically grab releases for {{ targetIds.length }} selected target(s)?
          </p>
          <p class="text-[11px] text-muted">
            Each target will query enabled indexers sequentially; you can stop the batch at any time.
          </p>
          <div class="flex items-center justify-end gap-2 pt-1">
            <button
              type="button"
              class="btn btn-sm"
              :disabled="searchingBulk"
              @click="confirmBulkSearch = false"
            >
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-sm btn-primary"
              :disabled="searchingBulk || targetIds.length === 0"
              @click="runBulkSearch"
            >
              Start Auto-Search ({{ targetIds.length }})
            </button>
          </div>
        </div>

        <div
          v-if="confirmBulkOrganize && !readOnlyMode"
          class="border border-warn/40 bg-warn-soft rounded-ui p-3 space-y-2.5 text-xs"
        >
          <p class="text-warn font-medium">
            Rename and organize files on disk for {{ targetIds.length }} selected target(s) using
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
              :disabled="organizingBulk || targetIds.length === 0"
              @click="runBulkOrganize"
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
                ? `Remove ${targetIds.length} target(s) from Marquee and delete their media files from disk?`
                : `Remove ${targetIds.length} target(s) from Marquee? Files on disk will be preserved.`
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
              @click="runBulkDelete"
            >
              <Loader2 v-if="deletingBulk" class="h-3.5 w-3.5 animate-spin" />
              <span v-if="deletingBulk && deleteProgress.total > 0">
                Removing {{ deleteProgress.current }} / {{ deleteProgress.total }}…
              </span>
              <span v-else>Confirm Remove ({{ targetIds.length }})</span>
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
    </div>

    <template #footer>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          :disabled="isBusy"
          class="h-9 border border-border bg-bg px-3.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="emit('close')"
        >
          Cancel
        </button>
        <button
          type="button"
          :disabled="isBusy || targetIds.length === 0 || !hasChanges || tagConflict"
          class="inline-flex h-9 items-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="applyBulk"
        >
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          Apply Changes
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>

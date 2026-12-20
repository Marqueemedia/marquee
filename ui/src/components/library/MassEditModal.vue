<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { ArrowRight, FolderSync, Loader2, Trash2, Zap } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { bulkAutoSearch } from '@/api/acquisition';
import type { RootFolderResponse } from '@/api/libraries';
import { applyOrganizeBulk } from '@/api/mediaManagement';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import {
  applyRoutingReconcile,
  previewRoutingReconcile,
  type MoveCollisionActionBody,
  type ReconcileApplyItemBody,
  type ReconcileItemPreviewResponse,
} from '@/api/routing';
import { listTags, type TagResponse } from '@/api/tags';
import { bulkEditTargets, deleteTarget, type MinimumAvailability } from '@/api/targets';
import { ApiClientError, errorMessage } from '@/lib/api';
import { qualityProfileOptionLabel } from '@/lib/quality';
import { useJobsStore } from '@/stores/jobs';

const BULK_EDIT_CHUNK_SIZE = 100;

const props = withDefaults(
  defineProps<{
    open: boolean;
    targetIds: string[];
    mediaType?: 'movie' | 'series' | 'anime' | null;
    profiles?: QualityProfileResponse[];
    tags?: TagResponse[];
    rootFolders?: RootFolderResponse[];
    suggestedLabels?: string[];
    canDelete?: boolean;
    canGrab?: boolean;
    readOnlyMode?: boolean;
    recycleBinPath?: string | null;
  }>(),
  {
    mediaType: null,
    profiles: undefined,
    tags: undefined,
    rootFolders: () => [],
    suggestedLabels: () => [],
    canDelete: false,
    canGrab: false,
    readOnlyMode: false,
    recycleBinPath: null,
  },
);

const emit = defineEmits<{
  close: [];
  saved: [payload?: { count: number; searched: boolean }];
  removed: [targetIds: string[]];
  searchQueued: [payload: { jobId: string; count: number }];
}>();

const fetchedProfiles = ref<QualityProfileResponse[]>([]);
const fetchedTags = ref<TagResponse[]>([]);

const rawProfiles = computed(() =>
  props.profiles && props.profiles.length > 0 ? props.profiles : fetchedProfiles.value,
);
const effectiveProfiles = computed(() => {
  const mt = props.mediaType;
  if (!mt) return rawProfiles.value;
  return rawProfiles.value.filter(
    (p) => !p.media_type || p.media_type === 'any' || p.media_type === mt,
  );
});
function formatProfileOption(p: QualityProfileResponse): string {
  const base = qualityProfileOptionLabel(p);
  if (props.mediaType || !p.media_type || p.media_type === 'any') return base;
  const scope = p.media_type === 'series' ? 'TV' : p.media_type === 'anime' ? 'Anime' : 'Movie';
  return `${base} · ${scope}`;
}
const effectiveTags = computed(() =>
  props.tags && props.tags.length > 0 ? props.tags : fetchedTags.value,
);

const versionLabel = ref<string>('');
const monitoredChoice = ref<'unchanged' | 'true' | 'false'>('unchanged');
const profileId = ref<string>('');
const minAvailability = ref<'' | MinimumAvailability>('');
const rootFolderId = ref<string>('');
const addTagId = ref<string>('');
const removeTagId = ref<string>('');

const DEFAULT_VERSION_LABELS = ['Default', '1080p', '4K', 'Director\'s Cut', 'Extended', 'IMAX', 'Remastered'];
const labelSuggestions = computed(() => {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const l of [...props.suggestedLabels, ...DEFAULT_VERSION_LABELS]) {
    const clean = l.trim();
    if (!clean) continue;
    const key = clean.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(clean);
  }
  return out;
});
const jobsStore = useJobsStore();
const workingTargetIds = ref<string[]>([]);
const savedTargetIds = ref<Set<string>>(new Set());
const saving = ref(false);
const savingAction = ref<'apply' | 'applyAndSearch' | null>(null);
const saveProgress = ref({ current: 0, total: 0 });
const searchingBulk = ref(false);
const organizingBulk = ref(false);
const deletingBulk = ref(false);
const deleteProgress = ref({ current: 0, total: 0 });
const confirmBulkSearch = ref(false);
const confirmBulkOrganize = ref(false);
const confirmBulkDelete = ref(false);
const deleteFilesOnRemove = ref(false);
const addExclusionsOnDelete = ref(false);
const routingMatches = ref<ReconcileItemPreviewResponse[]>([]);
const movingRouted = ref(false);
const moveRoutedFiles = ref(true);
const errorMsg = ref('');
const statusMsg = ref('');

const activeTargetIds = computed(() =>
  workingTargetIds.value.length > 0 ? workingTargetIds.value : props.targetIds,
);

const isBusy = computed(
  () =>
    saving.value ||
    searchingBulk.value ||
    organizingBulk.value ||
    deletingBulk.value ||
    movingRouted.value,
);
const tagConflict = computed(() => addTagId.value !== '' && addTagId.value === removeTagId.value);

const hasChanges = computed(
  () =>
    versionLabel.value.trim() !== '' ||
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

async function applyBulk(andSearch = false): Promise<void> {
  const ids = [...activeTargetIds.value];
  if (ids.length === 0 || !hasChanges.value || tagConflict.value || isBusy.value) return;
  if (andSearch && !props.canGrab) return;
  confirmBulkSearch.value = false;
  saving.value = true;
  savingAction.value = andSearch ? 'applyAndSearch' : 'apply';
  errorMsg.value = '';
  let savedAnyChunk = savedTargetIds.value.size > 0;
  let savedAllEdits = false;
  try {
    const qualityProfilePatch =
      profileId.value === ''
        ? undefined
        : profileId.value === '__clear__'
          ? null
          : profileId.value;
    const monitoredPatch =
      monitoredChoice.value === 'unchanged' ? undefined : monitoredChoice.value === 'true';
    const labelPatch = versionLabel.value.trim() || undefined;
    const remainingIds = ids.filter((id) => !savedTargetIds.value.has(id));
    saveProgress.value = { current: ids.length - remainingIds.length, total: ids.length };
    for (let i = 0; i < remainingIds.length; i += BULK_EDIT_CHUNK_SIZE) {
      const chunk = remainingIds.slice(i, i + BULK_EDIT_CHUNK_SIZE);
      await bulkEditTargets({
        target_ids: chunk,
        label: labelPatch,
        monitored: monitoredPatch,
        quality_profile_id: qualityProfilePatch,
        minimum_availability: minAvailability.value || undefined,
        root_folder_id: rootFolderId.value || undefined,
        add_tag_ids: addTagId.value ? [addTagId.value] : undefined,
        remove_tag_ids: removeTagId.value ? [removeTagId.value] : undefined,
      });
      for (const id of chunk) savedTargetIds.value.add(id);
      savedAnyChunk = true;
      saveProgress.value = { current: savedTargetIds.value.size, total: ids.length };
    }
    savedAllEdits = true;
    const routingFieldsChanged =
      !rootFolderId.value &&
      (addTagId.value !== '' ||
        removeTagId.value !== '' ||
        profileId.value !== '' ||
        versionLabel.value.trim() !== '');
    if (andSearch) {
      const job = await bulkAutoSearch({ target_ids: ids });
      jobsStore.track(String(job.job_id), job.kind || 'target_search');
      emit('searchQueued', { jobId: String(job.job_id), count: ids.length });
    }
    emit('saved', { count: ids.length, searched: andSearch });

    if (!andSearch && routingFieldsChanged) {
      try {
        const preview = await previewRoutingReconcile({
          media_type: props.mediaType ?? undefined,
        });
        const editedSet = new Set(ids);
        const matched = (preview ?? []).filter((item) =>
          editedSet.has(String(item.version_target_id)),
        );
        if (matched.length > 0) {
          routingMatches.value = matched;
          moveRoutedFiles.value = !props.readOnlyMode;
          statusMsg.value = '';
          return;
        }
      } catch {
        // Non-fatal: edits are already saved, close normally if preview is unavailable.
      }
    }
    emit('close');
  } catch (err) {
    const msg = errorMessage(err, 'Bulk update failed.');
    if (savedAllEdits) {
      emit('saved');
      errorMsg.value = `Changes were saved, but failed to queue search: ${msg}`;
    } else if (savedAnyChunk) {
      emit('saved');
      errorMsg.value = `Saved ${savedTargetIds.value.size} of ${ids.length} target(s) before an error occurred: ${msg}`;
    } else {
      errorMsg.value = msg;
    }
  } finally {
    saving.value = false;
    savingAction.value = null;
    saveProgress.value = { current: 0, total: 0 };
  }
}

async function runBulkSearch(): Promise<void> {
  const ids = [...activeTargetIds.value];
  if (ids.length === 0 || !props.canGrab || isBusy.value) return;
  confirmBulkSearch.value = false;
  searchingBulk.value = true;
  errorMsg.value = '';
  statusMsg.value = '';
  try {
    const job = await bulkAutoSearch({ target_ids: ids });
    jobsStore.track(String(job.job_id), job.kind || 'target_search');
    emit('searchQueued', { jobId: String(job.job_id), count: ids.length });
    emit('close');
  } catch (err) {
    errorMsg.value = errorMessage(err, 'Failed to queue bulk search.');
  } finally {
    searchingBulk.value = false;
  }
}

async function runBulkOrganize(): Promise<void> {
  const ids = [...activeTargetIds.value];
  if (ids.length === 0 || props.readOnlyMode || isBusy.value) return;
  organizingBulk.value = true;
  errorMsg.value = '';
  statusMsg.value = '';
  try {
    const job = await applyOrganizeBulk({ target_ids: ids });
    jobsStore.track(job.job_id, 'organize_apply_bulk');
    confirmBulkOrganize.value = false;
    statusMsg.value = `Queued bulk organize & rename job #${job.job_id} for ${ids.length} target(s).`;
  } catch (err) {
    errorMsg.value = errorMessage(err, 'Failed to queue bulk organize.');
  } finally {
    organizingBulk.value = false;
  }
}

async function runBulkDelete(): Promise<void> {
  const ids = [...activeTargetIds.value];
  if (ids.length === 0 || !props.canDelete || isBusy.value) return;
  deletingBulk.value = true;
  errorMsg.value = '';
  statusMsg.value = '';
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
      const removedSet = new Set(removedIds);
      workingTargetIds.value = workingTargetIds.value.filter((id) => !removedSet.has(id));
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

async function runMoveRouted(): Promise<void> {
  if (routingMatches.value.length === 0 || isBusy.value) return;
  movingRouted.value = true;
  errorMsg.value = '';
  const effectiveMoveFiles = moveRoutedFiles.value && !props.readOnlyMode;
  try {
    const payloadItems: ReconcileApplyItemBody[] = routingMatches.value.map((item) => {
      const collision_action: MoveCollisionActionBody =
        item.collision.level !== 'none' ? { action: 'keep_both' } : { action: 'fail' };
      return {
        version_target_id: String(item.version_target_id),
        dest_library_id: String(item.dest_library_id),
        dest_root_folder_id: String(item.dest_root_folder_id),
        dest_folder_path: item.suggested_folder_path ?? null,
        new_label: item.suggested_label ?? null,
        routed_by_rule_id: String(item.matched_rule_id),
        collision_action,
        move_files: effectiveMoveFiles,
      };
    });
    for (let i = 0; i < payloadItems.length; i += 500) {
      const job = await applyRoutingReconcile({ items: payloadItems.slice(i, i + 500) });
      jobsStore.track(String(job.job_id), job.kind || 'routing_reconcile_apply');
    }
    emit('saved', { count: payloadItems.length, searched: false });
    emit('close');
  } catch (err) {
    errorMsg.value = errorMessage(err, 'Failed to queue routing move.');
  } finally {
    movingRouted.value = false;
  }
}

watch(
  [versionLabel, monitoredChoice, profileId, minAvailability, rootFolderId, addTagId, removeTagId],
  () => {
    if (savedTargetIds.value.size > 0) {
      savedTargetIds.value = new Set();
    }
  },
);

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) {
      workingTargetIds.value = [];
      savedTargetIds.value = new Set();
      return;
    }
    workingTargetIds.value = [...props.targetIds];
    savedTargetIds.value = new Set();
    errorMsg.value = '';
    statusMsg.value = '';
    confirmBulkSearch.value = false;
    confirmBulkOrganize.value = false;
    confirmBulkDelete.value = false;
    deleteFilesOnRemove.value = false;
    addExclusionsOnDelete.value = false;
    routingMatches.value = [];
    movingRouted.value = false;
    moveRoutedFiles.value = !props.readOnlyMode;
    versionLabel.value = '';
    monitoredChoice.value = 'unchanged';
    profileId.value = '';
    minAvailability.value = '';
    rootFolderId.value = '';
    addTagId.value = '';
    removeTagId.value = '';
    void loadOptions();
  },
  { immediate: true },
);
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :busy="isBusy"
    :title="`Mass Edit (${activeTargetIds.length} selected)`"
    size="md"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <div
        v-if="errorMsg"
        role="alert"
        class="border border-err/50 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
      >
        {{ errorMsg }}
      </div>

      <template v-if="routingMatches.length > 0">
        <div class="border border-accent/40 bg-accent-soft px-3.5 py-2.5 rounded-ui text-xs text-fg space-y-1">
          <div class="font-semibold text-accent">
            Routing Rule Matched ({{ routingMatches.length }} target{{ routingMatches.length === 1 ? '' : 's' }})
          </div>
          <p class="text-muted leading-relaxed">
            Your mass edit changes were saved. The following edited target{{ routingMatches.length === 1 ? '' : 's' }} now match a library routing rule and can be moved now:
          </p>
        </div>

        <div class="max-h-56 overflow-y-auto divide-y divide-border border border-border rounded-ui bg-bg">
          <div
            v-for="item in routingMatches"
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
            v-model="moveRoutedFiles"
            type="checkbox"
            :disabled="isBusy || readOnlyMode"
            class="accent-[var(--accent)]"
          />
          <span>
            Move media files &amp; sidecars on disk
            <span v-if="readOnlyMode" class="text-muted">(disabled in Read-Only Safe Mode)</span>
          </span>
        </label>
      </template>

      <template v-else>
      <p class="text-xs text-muted">
        Only fields you change below will be updated across the selected targets.
      </p>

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
          <label for="mass-edit-version-label" class="block micro-label">Version Label</label>
          <input
            id="mass-edit-version-label"
            v-model="versionLabel"
            type="text"
            list="mass-edit-version-label-list"
            placeholder="No Change (e.g. 1080p, 4K)"
            :disabled="isBusy"
            class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
          />
          <datalist id="mass-edit-version-label-list">
            <option v-for="lbl in labelSuggestions" :key="lbl" :value="lbl" />
          </datalist>
        </div>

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
              {{ formatProfileOption(p) }}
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

        <div class="space-y-1" :class="rootFolders.length > 1 ? 'sm:col-span-2' : ''">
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
            type="button"
            class="btn btn-sm"
            :disabled="!canGrab || isBusy || activeTargetIds.length === 0"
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
            <span>Auto-Search Selected ({{ activeTargetIds.length }})…</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="readOnlyMode || isBusy || activeTargetIds.length === 0"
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
            <span>Organize &amp; Rename ({{ activeTargetIds.length }})…</span>
          </button>
          <button
            v-if="canDelete"
            type="button"
            class="btn btn-sm text-err"
            :disabled="isBusy || activeTargetIds.length === 0"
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
                ? `Save your edits above and queue background search for ${activeTargetIds.length} selected target(s)?`
                : `Queue background search and auto-grab for ${activeTargetIds.length} selected target(s)?`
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
              :disabled="isBusy || activeTargetIds.length === 0 || (hasChanges && tagConflict)"
              @click="hasChanges ? applyBulk(true) : runBulkSearch()"
            >
              <Loader2 v-if="searchingBulk || savingAction === 'applyAndSearch'" class="h-3.5 w-3.5 animate-spin" />
              <span>
                {{
                  hasChanges
                    ? `Save & Start Auto-Search (${activeTargetIds.length})`
                    : `Start Auto-Search (${activeTargetIds.length})`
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
            Rename and organize files on disk for {{ activeTargetIds.length }} selected target(s) using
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
              :disabled="organizingBulk || activeTargetIds.length === 0"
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
                ? `Remove ${activeTargetIds.length} target(s) from Marquee and delete their media files from disk?`
                : `Remove ${activeTargetIds.length} target(s) from Marquee? Files on disk will be preserved.`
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
              <span v-else>Confirm Remove ({{ activeTargetIds.length }})</span>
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
    </div>

    <template #footer>
      <div v-if="routingMatches.length > 0" class="flex flex-wrap items-center justify-end gap-2">
        <button
          type="button"
          :disabled="isBusy"
          class="h-9 border border-border bg-bg px-3.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="emit('close')"
        >
          Keep Here
        </button>
        <button
          type="button"
          :disabled="isBusy"
          class="inline-flex h-9 items-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="runMoveRouted"
        >
          <Loader2 v-if="movingRouted" class="h-3.5 w-3.5 animate-spin" />
          <FolderSync v-else class="h-3.5 w-3.5" />
          <span>Move Now ({{ routingMatches.length }})</span>
        </button>
      </div>
      <div v-else class="flex flex-wrap items-center justify-end gap-2">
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
          :disabled="isBusy || activeTargetIds.length === 0 || !hasChanges || tagConflict"
          class="inline-flex h-9 items-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="applyBulk(false)"
        >
          <Loader2 v-if="savingAction === 'apply'" class="h-3.5 w-3.5 animate-spin" />
          <span v-if="savingAction === 'apply' && saveProgress.total > BULK_EDIT_CHUNK_SIZE">
            Saving {{ saveProgress.current }} / {{ saveProgress.total }}…
          </span>
          <span v-else>Apply Changes</span>
        </button>
        <button
          v-if="canGrab"
          type="button"
          :disabled="isBusy || activeTargetIds.length === 0 || !hasChanges || tagConflict"
          class="inline-flex h-9 items-center gap-1.5 border border-accent/60 bg-accent-soft px-3.5 text-xs font-semibold text-accent hover:bg-accent hover:text-accent-fg transition-colors rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="applyBulk(true)"
        >
          <Loader2 v-if="savingAction === 'applyAndSearch'" class="h-3.5 w-3.5 animate-spin" />
          <Zap v-else class="h-3.5 w-3.5" />
          <span v-if="savingAction === 'applyAndSearch' && saveProgress.total > BULK_EDIT_CHUNK_SIZE">
            Saving {{ saveProgress.current }} / {{ saveProgress.total }}…
          </span>
          <span v-else>Apply &amp; Search</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>

<script setup lang="ts">
/**
 * Mass Edit modal for bulk-updating version targets, queuing auto-search/organize, or removing targets.
 *
 * Owns bulk-edit form state and chunked target mutations. Delegates bulk action buttons and
 * confirmations to `MassEditBulkActions.vue`, and post-edit routing-rule reconciliation to
 * `useMassEditRouting.ts` and `MassEditRoutingPreview.vue`.
 * Respects `canDelete`, `canGrab`, and `readOnlyMode` props.
 */
import { computed, ref, watch } from 'vue';
import { FolderSync, Loader2, Zap } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { bulkAutoSearch } from '@/api/acquisition';
import type { RootFolderResponse } from '@/api/libraries';
import { applyOrganizeBulk } from '@/api/mediaManagement';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import {
  bulkSetSubtitleAssignments,
  listSubtitleProfiles,
  type SubtitleProfileResponse,
} from '@/api/subtitles';
import { listTags, type TagResponse } from '@/api/tags';
import {
  bulkEditTargets,
  deleteTarget,
  type MinimumAvailability,
  type MonitorNewItems,
  type MonitorPreset,
} from '@/api/targets';
import { useMassEditRouting } from '@/composables/useMassEditRouting';
import { ApiClientError, errorMessage } from '@/lib/api';
import { qualityProfileOptionLabel } from '@/lib/quality';
import {
  MINIMUM_AVAILABILITY_OPTIONS,
  MONITOR_NEW_ITEMS_OPTIONS,
  MONITOR_PRESET_OPTIONS,
} from '@/lib/targets';
import { useJobsStore } from '@/stores/jobs';
import MassEditBulkActions from './MassEditBulkActions.vue';
import MassEditRoutingPreview from './MassEditRoutingPreview.vue';

const BULK_EDIT_CHUNK_SIZE = 100;

const props = withDefaults(
  defineProps<{
    open: boolean;
    targetIds: string[];
    mediaType?: 'movie' | 'series' | 'anime' | null;
    selectedMediaCounts?: { movies: number; series: number; anime: number } | null;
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
    selectedMediaCounts: null,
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
const fetchedSubtitleProfiles = ref<SubtitleProfileResponse[]>([]);
const fetchedTags = ref<TagResponse[]>([]);

const rawProfiles = computed(() =>
  props.profiles && props.profiles.length > 0 ? props.profiles : fetchedProfiles.value,
);
const hasMovies = computed(() => {
  if (props.selectedMediaCounts) return props.selectedMediaCounts.movies > 0;
  if (props.mediaType) return props.mediaType === 'movie';
  return true;
});

const hasEpisodic = computed(() => {
  if (props.selectedMediaCounts) {
    return props.selectedMediaCounts.series > 0 || props.selectedMediaCounts.anime > 0;
  }
  if (props.mediaType) return props.mediaType === 'series' || props.mediaType === 'anime';
  return true;
});

const isMixedSelection = computed(() => hasMovies.value && hasEpisodic.value);

const selectionContextNote = computed(() => {
  const c = props.selectedMediaCounts;
  if (!c || !isMixedSelection.value) return '';
  const showCount = c.series + c.anime;
  const movieLabel = c.movies === 1 ? '1 movie' : `${c.movies} movies`;
  const showLabel = showCount === 1 ? '1 show' : `${showCount} shows`;
  return `Mixed selection (${movieLabel}, ${showLabel}). Movie-only and episode-only fields apply only to matching titles.`;
});

const effectiveProfiles = computed(() => {
  const c = props.selectedMediaCounts;
  if (c) {
    const activeTypes = new Set<string>();
    if (c.movies > 0) activeTypes.add('movie');
    if (c.series > 0) activeTypes.add('series');
    if (c.anime > 0) activeTypes.add('anime');
    if (activeTypes.size > 0 && activeTypes.size < 3) {
      return rawProfiles.value.filter(
        (p) => !p.media_type || p.media_type === 'any' || activeTypes.has(p.media_type),
      );
    }
    return rawProfiles.value;
  }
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
const monitorPreset = ref<'' | MonitorPreset>('');
const monitorNewItems = ref<'' | MonitorNewItems>('');
const useSeasonFoldersChoice = ref<'unchanged' | 'true' | 'false'>('unchanged');
const profileId = ref<string>('');
const subtitleProfileChoice = ref<string>('');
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
const savedSubtitleTargetIds = ref<Set<string>>(new Set());
const pendingSavedCount = ref<number | null>(null);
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
const errorMsg = ref('');
const statusMsg = ref('');

const {
  routingMatches,
  movingRouted,
  moveRoutedFiles,
  resetRoutingState,
  checkPostEditRouting,
  runMoveRouted,
} = useMassEditRouting({
  mediaType: () => props.mediaType,
  readOnlyMode: () => props.readOnlyMode,
  onError: (msg) => {
    errorMsg.value = msg;
  },
  onCompleted: (count) => {
    pendingSavedCount.value = null;
    emit('saved', { count, searched: false });
    emit('close');
  },
});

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

const hasNonSubtitleChanges = computed(
  () =>
    versionLabel.value.trim() !== '' ||
    monitoredChoice.value !== 'unchanged' ||
    profileId.value !== '' ||
    (hasMovies.value && minAvailability.value !== '') ||
    (hasEpisodic.value &&
      (monitorPreset.value !== '' ||
        monitorNewItems.value !== '' ||
        useSeasonFoldersChoice.value !== 'unchanged')) ||
    rootFolderId.value !== '' ||
    addTagId.value !== '' ||
    removeTagId.value !== '',
);

const hasSubtitleChanges = computed(() => subtitleProfileChoice.value !== '');

const hasChanges = computed(() => hasNonSubtitleChanges.value || hasSubtitleChanges.value);

function handleClose(): void {
  if (pendingSavedCount.value !== null) {
    const count = pendingSavedCount.value;
    pendingSavedCount.value = null;
    emit('saved', { count, searched: false });
  }
  emit('close');
}

async function loadOptions(): Promise<void> {
  const needProfiles = !props.profiles || props.profiles.length === 0;
  const needTags = !props.tags || props.tags.length === 0;
  try {
    const [p, t, sp] = await Promise.all([
      needProfiles ? listQualityProfiles() : Promise.resolve(null),
      needTags ? listTags() : Promise.resolve(null),
      listSubtitleProfiles().catch(() => null),
    ]);
    if (p) fetchedProfiles.value = p;
    if (t) fetchedTags.value = t;
    if (sp) fetchedSubtitleProfiles.value = sp;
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
  let savedAnyChunk = savedTargetIds.value.size > 0 || savedSubtitleTargetIds.value.size > 0;
  let savedAllEdits = false;
  try {
    if (hasNonSubtitleChanges.value) {
      const qualityProfilePatch =
        profileId.value === ''
          ? undefined
          : profileId.value === '__clear__'
            ? null
            : profileId.value;
      const monitoredPatch =
        monitoredChoice.value === 'unchanged' ? undefined : monitoredChoice.value === 'true';
      const monitorPresetPatch =
        hasEpisodic.value && monitorPreset.value ? monitorPreset.value : undefined;
      const monitorNewItemsPatch =
        hasEpisodic.value && monitorNewItems.value ? monitorNewItems.value : undefined;
      const useSeasonFoldersPatch =
        hasEpisodic.value && useSeasonFoldersChoice.value !== 'unchanged'
          ? useSeasonFoldersChoice.value === 'true'
          : undefined;
      const minAvailabilityPatch =
        hasMovies.value && minAvailability.value ? minAvailability.value : undefined;
      const labelPatch = versionLabel.value.trim() || undefined;
      const remainingIds = ids.filter((id) => !savedTargetIds.value.has(id));
      saveProgress.value = { current: ids.length - remainingIds.length, total: ids.length };
      for (let i = 0; i < remainingIds.length; i += BULK_EDIT_CHUNK_SIZE) {
        const chunk = remainingIds.slice(i, i + BULK_EDIT_CHUNK_SIZE);
        await bulkEditTargets({
          target_ids: chunk,
          label: labelPatch,
          monitored: monitoredPatch,
          monitor_preset: monitorPresetPatch,
          monitor_new_items: monitorNewItemsPatch,
          use_season_folders: useSeasonFoldersPatch,
          quality_profile_id: qualityProfilePatch,
          minimum_availability: minAvailabilityPatch,
          root_folder_id: rootFolderId.value || undefined,
          add_tag_ids: addTagId.value ? [addTagId.value] : undefined,
          remove_tag_ids: removeTagId.value ? [removeTagId.value] : undefined,
        });
        for (const id of chunk) savedTargetIds.value.add(id);
        savedAnyChunk = true;
        saveProgress.value = { current: savedTargetIds.value.size, total: ids.length };
      }
    }
    if (hasSubtitleChanges.value) {
      const subPayload =
        subtitleProfileChoice.value === '__inherit__'
          ? { clear: true }
          : subtitleProfileChoice.value === '__disabled__'
            ? { disabled: true }
            : { subtitle_profile_id: Number(subtitleProfileChoice.value), disabled: false };
      const remainingSubIds = ids.filter((id) => !savedSubtitleTargetIds.value.has(id));
      saveProgress.value = { current: ids.length - remainingSubIds.length, total: ids.length };
      for (let i = 0; i < remainingSubIds.length; i += BULK_EDIT_CHUNK_SIZE) {
        const chunk = remainingSubIds.slice(i, i + BULK_EDIT_CHUNK_SIZE);
        await bulkSetSubtitleAssignments({ target_ids: chunk, ...subPayload });
        for (const id of chunk) savedSubtitleTargetIds.value.add(id);
        savedAnyChunk = true;
        saveProgress.value = { current: savedSubtitleTargetIds.value.size, total: ids.length };
      }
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

    if (!andSearch && routingFieldsChanged) {
      const hasMatches = await checkPostEditRouting(ids);
      if (hasMatches) {
        pendingSavedCount.value = ids.length;
        statusMsg.value = '';
        return;
      }
    }
    pendingSavedCount.value = null;
    emit('saved', { count: ids.length, searched: andSearch });
    emit('close');
  } catch (err) {
    const msg = errorMessage(err, 'Bulk update failed.');
    if (savedAllEdits) {
      emit('saved');
      errorMsg.value = `Changes were saved, but failed to queue search: ${msg}`;
    } else if (savedAnyChunk) {
      emit('saved');
      const count = Math.max(savedTargetIds.value.size, savedSubtitleTargetIds.value.size);
      errorMsg.value = `Saved ${count} of ${ids.length} target(s) before an error occurred: ${msg}`;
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

watch(
  [
    versionLabel,
    monitoredChoice,
    monitorPreset,
    monitorNewItems,
    useSeasonFoldersChoice,
    profileId,
    subtitleProfileChoice,
    minAvailability,
    rootFolderId,
    addTagId,
    removeTagId,
  ],
  () => {
    if (savedTargetIds.value.size > 0) {
      savedTargetIds.value = new Set();
    }
    if (savedSubtitleTargetIds.value.size > 0) {
      savedSubtitleTargetIds.value = new Set();
    }
  },
);

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) {
      workingTargetIds.value = [];
      savedTargetIds.value = new Set();
      savedSubtitleTargetIds.value = new Set();
      pendingSavedCount.value = null;
      return;
    }
    workingTargetIds.value = [...props.targetIds];
    savedTargetIds.value = new Set();
    savedSubtitleTargetIds.value = new Set();
    pendingSavedCount.value = null;
    errorMsg.value = '';
    statusMsg.value = '';
    confirmBulkSearch.value = false;
    confirmBulkOrganize.value = false;
    confirmBulkDelete.value = false;
    deleteFilesOnRemove.value = false;
    addExclusionsOnDelete.value = false;
    resetRoutingState();
    versionLabel.value = '';
    monitoredChoice.value = 'unchanged';
    monitorPreset.value = '';
    monitorNewItems.value = '';
    useSeasonFoldersChoice.value = 'unchanged';
    profileId.value = '';
    subtitleProfileChoice.value = '';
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
    @close="handleClose"
  >
    <div class="space-y-4">
      <div
        v-if="errorMsg"
        role="alert"
        class="border border-err/50 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
      >
        {{ errorMsg }}
      </div>

      <MassEditRoutingPreview
        v-if="routingMatches.length > 0"
        v-model:move-files="moveRoutedFiles"
        :matches="routingMatches"
        :busy="isBusy"
        :read-only-mode="readOnlyMode"
      />

      <template v-else>
        <p class="text-xs text-muted">
          Only fields you change below will be updated across the selected targets.
        </p>

        <div
          v-if="selectionContextNote"
          class="border border-border bg-obi/60 px-3 py-2 text-xs text-muted rounded-ui"
        >
          {{ selectionContextNote }}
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
            <label for="mass-edit-subtitle-profile" class="block micro-label">Subtitle Profile</label>
            <select
              id="mass-edit-subtitle-profile"
              v-model="subtitleProfileChoice"
              :disabled="isBusy"
              class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
            >
              <option value="">No Change</option>
              <option value="__inherit__">Inherit (Clear Override)</option>
              <option value="__disabled__">Disable Subtitles</option>
              <option v-for="sp in fetchedSubtitleProfiles" :key="sp.id" :value="String(sp.id)">
                {{ sp.name }}
              </option>
            </select>
          </div>

          <div v-if="hasMovies" class="space-y-1">
            <label for="mass-edit-min-avail" class="block micro-label">
              Minimum Availability{{ isMixedSelection ? ' (Movies)' : '' }}
            </label>
            <select
              id="mass-edit-min-avail"
              v-model="minAvailability"
              :disabled="isBusy"
              class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
            >
              <option value="">No Change</option>
              <option v-for="opt in MINIMUM_AVAILABILITY_OPTIONS" :key="opt.value" :value="opt.value">
                {{ opt.label }}
              </option>
            </select>
          </div>

          <div v-if="hasEpisodic" class="space-y-1">
            <label for="mass-edit-monitor-preset" class="block micro-label">
              Monitor Episodes{{ isMixedSelection ? ' (Shows)' : '' }}
            </label>
            <select
              id="mass-edit-monitor-preset"
              v-model="monitorPreset"
              :disabled="isBusy"
              class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
            >
              <option value="">No Change</option>
              <option v-for="opt in MONITOR_PRESET_OPTIONS" :key="opt.value" :value="opt.value">
                {{ opt.label }}
              </option>
            </select>
            <p v-if="monitorPreset" class="text-[11px] text-muted">
              {{
                monitorPreset === 'none'
                  ? 'Unmonitors all episodes for selected shows.'
                  : monitoredChoice === 'unchanged'
                    ? 'Applies to episodes and enables monitoring on paused shows.'
                    : 'Re-evaluates episode monitoring for selected shows.'
              }}
            </p>
          </div>

          <div v-if="hasEpisodic" class="space-y-1">
            <label for="mass-edit-monitor-new-items" class="block micro-label">
              Monitor New Seasons{{ isMixedSelection ? ' (Shows)' : '' }}
            </label>
            <select
              id="mass-edit-monitor-new-items"
              v-model="monitorNewItems"
              :disabled="isBusy"
              class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
            >
              <option value="">No Change</option>
              <option v-for="opt in MONITOR_NEW_ITEMS_OPTIONS" :key="opt.value" :value="opt.value">
                {{ opt.label }}
              </option>
            </select>
          </div>

          <div v-if="hasEpisodic" class="space-y-1">
            <label for="mass-edit-season-folders" class="block micro-label">
              Season Folders{{ isMixedSelection ? ' (Shows)' : '' }}
            </label>
            <select
              id="mass-edit-season-folders"
              v-model="useSeasonFoldersChoice"
              :disabled="isBusy"
              class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui disabled:opacity-50"
            >
              <option value="unchanged">No Change</option>
              <option value="true">Use Season Folders</option>
              <option value="false">No Season Folders</option>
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

        <MassEditBulkActions
          v-model:confirm-bulk-search="confirmBulkSearch"
          v-model:confirm-bulk-organize="confirmBulkOrganize"
          v-model:confirm-bulk-delete="confirmBulkDelete"
          v-model:delete-files-on-remove="deleteFilesOnRemove"
          v-model:add-exclusions-on-delete="addExclusionsOnDelete"
          :active-count="activeTargetIds.length"
          :has-changes="hasChanges"
          :tag-conflict="tagConflict"
          :is-busy="isBusy"
          :searching-bulk="searchingBulk"
          :organizing-bulk="organizingBulk"
          :deleting-bulk="deletingBulk"
          :saving-apply-and-search="savingAction === 'applyAndSearch'"
          :delete-progress="deleteProgress"
          :can-grab="canGrab"
          :can-delete="canDelete"
          :read-only-mode="readOnlyMode"
          :recycle-bin-path="recycleBinPath"
          @run-bulk-search="runBulkSearch"
          @apply-and-search="applyBulk(true)"
          @run-bulk-organize="runBulkOrganize"
          @run-bulk-delete="runBulkDelete"
        />
      </template>
    </div>

    <template #footer>
      <div v-if="routingMatches.length > 0" class="flex flex-wrap items-center justify-end gap-2">
        <button
          type="button"
          :disabled="isBusy"
          class="h-9 border border-border bg-bg px-3.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="handleClose"
        >
          Keep Here
        </button>
        <button
          type="button"
          :disabled="isBusy"
          class="inline-flex h-9 items-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="runMoveRouted(isBusy)"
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
          @click="handleClose"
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

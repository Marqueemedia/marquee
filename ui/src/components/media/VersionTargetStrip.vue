<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue';
import {
  AlertTriangle,
  ArrowRightLeft,
  Clock,
  Download,
  Eye,
  EyeOff,
  FolderInput,
  FolderSync,
  Loader2,
  Pencil,
  Plus,
  Search,
  Sparkles,
  Trash2,
  X,
  Zap,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import SignalChainCard from '@/components/primitives/SignalChainCard.vue';
import { type LifecycleTone } from '@/components/primitives/types';
import type { PendingDelayedGrabResponse, QueueEntryResponse } from '@/api/acquisition';
import type { LibraryResponse } from '@/api/libraries';
import type { MediaType } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import { qualityProfileOptionLabel } from '@/lib/quality';
import {
  evaluateRouting,
  type EvaluateRoutingResponse,
  type RoutingSuggestionResponse,
} from '@/api/routing';
import type { TagResponse } from '@/api/tags';
import {
  createTarget,
  updateTarget,
  type MinimumAvailability,
  type MonitorPreset,
  type RoutingMode,
  type VersionTargetDetailResponse,
} from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { formatBytes, sanitizeFolderName } from '@/lib/format';

const props = withDefaults(
  defineProps<{
    mediaItemId: string;
    mediaType: MediaType;
    mediaTitle: string;
    targets: VersionTargetDetailResponse[];
    activeTargetId: string | null;
    libraries: LibraryResponse[];
    profiles: QualityProfileResponse[];
    tags: TagResponse[];
    canManage: boolean;
    canDelete?: boolean;
    canGrab?: boolean;
    readOnlyMode?: boolean;
    busyAction?: string | null;
    queueEntries?: QueueEntryResponse[];
    delayedGrabs?: PendingDelayedGrabResponse[];
  }>(),
  {
    canDelete: undefined,
    canGrab: undefined,
    readOnlyMode: false,
    busyAction: null,
    queueEntries: () => [],
    delayedGrabs: () => [],
  },
);

const effectiveCanDelete = computed(() => props.canDelete ?? props.canManage);
const effectiveCanGrab = computed(() => props.canGrab ?? props.canManage);

const emit = defineEmits<{
  'update:activeTargetId': [id: string];
  changed: [selectTargetId?: string];
  autoSearchTarget: [targetId: string];
  interactiveSearchTarget: [targetId: string];
  organizeTarget: [targetId: string];
  manualImportTarget: [targetId: string];
  moveTarget: [targetId: string];
  removeTarget: [targetId: string];
  grabDelayedNow: [delayedGrabId: string];
  cancelDelayedGrab: [delayedGrabId: string];
  removeQueueEntry: [payload: { clientId: string; externalId: string; blocklist: boolean }];
  routingSuggestion: [payload: { targetId: string; suggestion: RoutingSuggestionResponse }];
}>();

const profileNameMap = computed(() => {
  const m: Record<string, string> = {};
  for (const p of props.profiles) m[String(p.id)] = p.name;
  return m;
});

const tagNameMap = computed(() => {
  const m: Record<string, string> = {};
  for (const t of props.tags) m[String(t.id)] = t.name;
  return m;
});

const libraryNameMap = computed(() => {
  const m: Record<string, string> = {};
  for (const l of props.libraries) m[String(l.id)] = l.name;
  return m;
});

const rootFolderPathMap = computed(() => {
  const m: Record<string, string> = {};
  for (const l of props.libraries) {
    for (const rf of l.root_folders) {
      m[String(rf.id)] = rf.path;
    }
  }
  return m;
});

function targetDisplayPath(t: VersionTargetDetailResponse): string | null {
  const folder = t.summary.folder_path?.trim();
  const root = rootFolderPathMap.value[String(t.summary.root_folder_id)]?.replace(/\/+$/, '');
  if (!folder) return root || null;
  if (folder.startsWith('/') || !root) return folder;
  return `${root}/${folder.replace(/^\/+/, '')}`;
}

const compatibleLibraries = computed(() =>
  props.libraries.filter((l) => l.media_type === props.mediaType && l.enabled),
);

const canMoveTarget = computed(() => {
  if (compatibleLibraries.value.length > 1) return true;
  const totalRoots = compatibleLibraries.value.reduce((acc, l) => acc + l.root_folders.length, 0);
  return totalRoots > 1;
});

const activeTarget = computed(
  () => props.targets.find((t) => String(t.summary.id) === props.activeTargetId) ?? props.targets[0] ?? null,
);

const activeSearchDisabledReason = computed(() => {
  if (!effectiveCanGrab.value) return 'Requires queue.manage permission';
  if (!activeTarget.value?.summary.quality_profile_id) {
    return 'Assign a quality profile to use Auto Search';
  }
  return undefined;
});

const profileCutoffMap = computed<Record<string, number>>(() => {
  const m: Record<string, number> = {};
  for (const p of props.profiles) {
    if (typeof p.cutoff_format_score === 'number' && p.cutoff_format_score > 0) {
      m[String(p.id)] = p.cutoff_format_score;
    }
  }
  return m;
});

function targetCfCutoff(t: VersionTargetDetailResponse): number | null {
  const pid = t.summary.quality_profile_id ? String(t.summary.quality_profile_id) : null;
  return pid && pid in profileCutoffMap.value ? profileCutoffMap.value[pid] : null;
}

function targetTone(t: VersionTargetDetailResponse): LifecycleTone {
  const s = t.summary;
  if (!s.monitored) return 'muted';
  if (s.cutoff_met) return 'ok';
  if (props.mediaType !== 'movie' && (s.missing_monitored_count ?? 0) > 0) return 'err';
  if (s.file_count > 0) return 'warn';
  return 'err';
}

function targetStatusLabel(t: VersionTargetDetailResponse): string {
  const s = t.summary;
  if (!s.monitored) return 'Unmonitored';
  if (s.cutoff_met) return 'Cutoff Met';
  if (props.mediaType !== 'movie' && (s.missing_monitored_count ?? 0) > 0) {
    return `Missing (${s.missing_monitored_count})`;
  }
  if (s.file_count > 0) return 'Upgrade Wanted';
  return 'Missing';
}

function targetSpecs(t: VersionTargetDetailResponse): string | null {
  if (props.mediaType === 'movie') {
    const first = t.files[0];
    if (first) {
      const parts = [
        first.resolution,
        first.hdr_format,
        first.video_codec,
        first.audio_codec,
        first.audio_channels,
      ].filter((x): x is string => Boolean(x));
      if (parts.length) return parts.join(' · ');
    }
  } else {
    const rollup = [
      t.summary.best_resolution,
      t.summary.best_hdr,
      t.summary.file_count > 0 ? `${t.summary.file_count} file${t.summary.file_count === 1 ? '' : 's'}` : null,
    ].filter((x): x is string => Boolean(x));
    if (rollup.length) return rollup.join(' · ');
  }
  const fallback = [t.summary.best_resolution, t.summary.best_hdr].filter((x): x is string => Boolean(x));
  return fallback.length ? fallback.join(' · ') : null;
}

function targetReleaseGroup(t: VersionTargetDetailResponse): string | null {
  if (props.mediaType !== 'movie') return null;
  return t.files[0]?.release_group ?? null;
}

function targetCfScore(t: VersionTargetDetailResponse): number | null {
  const scores = t.files
    .map((f) => f.custom_format_score)
    .filter((v): v is number => typeof v === 'number');
  if (!scores.length) return null;
  return Math.max(...scores);
}

// ── Add / Edit Target Modal ───────────────────────────────────────────────

const modalOpen = ref(false);
const modalMode = ref<'create' | 'edit'>('create');
const saving = ref(false);
const formError = ref('');

const form = reactive({
  id: '',
  library_id: '',
  root_folder_id: '',
  label: 'Standard',
  edition: '',
  folder_path: '',
  quality_profile_id: '',
  minimum_availability: 'released' as MinimumAvailability,
  monitor_preset: 'all' as MonitorPreset,
  use_season_folders: true,
  monitored: true,
  search_on_add: false,
  tag_ids: [] as string[],
  routing_mode: 'auto' as RoutingMode,
});

const selectedLibrary = computed(
  () => props.libraries.find((l) => String(l.id) === form.library_id) ?? null,
);
const availableRootFolders = computed(() => selectedLibrary.value?.root_folders ?? []);

const labelTouched = ref(false);
const destinationOverridden = ref(false);
const evalResult = ref<EvaluateRoutingResponse | null>(null);
const evaluatingRouting = ref(false);
let evalSeq = 0;

const destLibrarySiblings = computed(() => {
  if (modalMode.value !== 'create' || !form.library_id) return [];
  return props.targets.filter((t) => String(t.summary.library_id) === form.library_id);
});

async function runLiveRoutingEval(): Promise<void> {
  if (!modalOpen.value || modalMode.value !== 'create') return;
  const seq = ++evalSeq;
  evaluatingRouting.value = true;
  try {
    const res = await evaluateRouting({
      stage: 'add_time',
      media_item_id: props.mediaItemId,
      media_type: props.mediaType,
      quality_profile_id: form.quality_profile_id || null,
      tag_ids: form.tag_ids,
      edition: form.edition.trim() || null,
    });
    if (seq !== evalSeq) return;
    evalResult.value = res;
    if (res.evaluation.matched_rule_id && res.evaluation.target_library_id && !destinationOverridden.value) {
      form.library_id = String(res.evaluation.target_library_id);
      if (res.evaluation.target_root_folder_id) {
        form.root_folder_id = String(res.evaluation.target_root_folder_id);
      }
      if ((res.resolved_label ?? res.evaluation.default_label) && !labelTouched.value) {
        form.label = (res.resolved_label ?? res.evaluation.default_label)!;
      }
      form.routing_mode = 'auto';
    }
  } catch {
    if (seq === evalSeq) evalResult.value = null;
  } finally {
    if (seq === evalSeq) evaluatingRouting.value = false;
  }
}

function onManualDestinationChange(): void {
  if (modalMode.value !== 'create') return;
  destinationOverridden.value = true;
  form.routing_mode = 'pinned';
}

watch(
  () => [form.quality_profile_id, form.edition, form.tag_ids.join(',')],
  () => {
    if (modalOpen.value && modalMode.value === 'create') {
      void runLiveRoutingEval();
    }
  },
);

watch(
  () => form.library_id,
  () => {
    const roots = availableRootFolders.value;
    if (roots.length && !roots.some((r) => String(r.id) === form.root_folder_id)) {
      form.root_folder_id = String(roots[0].id);
    }
    if (modalMode.value === 'create' && !labelTouched.value && selectedLibrary.value) {
      const hasOtherLibraries = props.targets.some(
        (t) => String(t.summary.library_id) !== form.library_id,
      );
      if (props.targets.length > 0 && hasOtherLibraries) {
        form.label = selectedLibrary.value.name;
      }
    }
  },
);

function openCreateModal(): void {
  modalMode.value = 'create';
  formError.value = '';
  labelTouched.value = false;
  destinationOverridden.value = false;
  evalResult.value = null;
  const existingLibIds = new Set(props.targets.map((t) => String(t.summary.library_id)));
  const defaultLib =
    compatibleLibraries.value.find((l) => !existingLibIds.has(String(l.id))) ??
    compatibleLibraries.value[0] ??
    null;
  form.id = '';
  form.library_id = defaultLib ? String(defaultLib.id) : '';
  form.root_folder_id = defaultLib?.root_folders[0] ? String(defaultLib.root_folders[0].id) : '';
  const isDifferentLibrary =
    defaultLib !== null && props.targets.length > 0 && !existingLibIds.has(String(defaultLib.id));
  form.label = isDifferentLibrary
    ? defaultLib.name
    : props.targets.length === 0
      ? 'Standard'
      : '4K';
  form.edition = '';
  form.folder_path = sanitizeFolderName(props.mediaTitle);
  form.quality_profile_id =
    defaultLib?.default_quality_profile_id
      ? String(defaultLib.default_quality_profile_id)
      : props.profiles[0]
        ? String(props.profiles[0].id)
        : '';
  form.minimum_availability = (defaultLib?.default_minimum_availability ?? 'released') as MinimumAvailability;
  form.monitor_preset = (defaultLib?.default_monitor_preset ?? 'all') as MonitorPreset;
  form.use_season_folders = defaultLib?.default_use_season_folders ?? true;
  form.monitored = true;
  form.search_on_add = false;
  form.tag_ids = [];
  form.routing_mode = 'auto';
  modalOpen.value = true;
  void runLiveRoutingEval();
}

function openEditModal(target: VersionTargetDetailResponse): void {
  modalMode.value = 'edit';
  formError.value = '';
  evalResult.value = null;
  const s = target.summary;
  form.id = String(s.id);
  form.library_id = String(s.library_id);
  form.root_folder_id = String(s.root_folder_id);
  form.label = s.label;
  form.edition = s.edition ?? '';
  form.folder_path = s.folder_path;
  form.quality_profile_id = s.quality_profile_id ? String(s.quality_profile_id) : '';
  form.minimum_availability = s.minimum_availability;
  form.monitor_preset = s.monitor_preset;
  form.use_season_folders = s.use_season_folders;
  form.monitored = s.monitored;
  form.tag_ids = s.tag_ids.map((id) => String(id));
  form.routing_mode = s.routing_mode ?? 'auto';
  modalOpen.value = true;
}

function toggleTag(tagId: string): void {
  const idx = form.tag_ids.indexOf(tagId);
  if (idx >= 0) form.tag_ids.splice(idx, 1);
  else form.tag_ids.push(tagId);
}

async function submitTarget(): Promise<void> {
  if (!form.folder_path.trim()) {
    formError.value = 'Folder path is required.';
    return;
  }
  saving.value = true;
  formError.value = '';
  try {
    if (modalMode.value === 'create') {
      if (!form.library_id || !form.root_folder_id) {
        formError.value = 'Select a library and root folder.';
        saving.value = false;
        return;
      }
      const created = await createTarget(props.mediaItemId, {
        library_id: form.library_id,
        root_folder_id: form.root_folder_id,
        folder_path: form.folder_path.trim(),
        label: form.label.trim() || 'Standard',
        edition: form.edition.trim() || null,
        quality_profile_id: form.quality_profile_id || null,
        minimum_availability: form.minimum_availability,
        monitor_preset: form.monitor_preset,
        use_season_folders: form.use_season_folders,
        monitored: form.monitored,
        search_on_add: form.search_on_add,
        tag_ids: form.tag_ids,
        routing_mode: form.routing_mode,
        routed_by_rule_id:
          form.routing_mode === 'auto' && evalResult.value?.evaluation.matched_rule_id
            ? String(evalResult.value.evaluation.matched_rule_id)
            : null,
      });
      modalOpen.value = false;
      emit('changed', String(created.summary.id));
    } else {
      const updated = await updateTarget(form.id, {
        label: form.label.trim() || 'Standard',
        edition: form.edition.trim() || null,
        folder_path: form.folder_path.trim(),
        quality_profile_id: form.quality_profile_id || null,
        root_folder_id: form.root_folder_id || null,
        minimum_availability: form.minimum_availability,
        monitor_preset: form.monitor_preset,
        use_season_folders: form.use_season_folders,
        monitored: form.monitored,
        tag_ids: form.tag_ids,
        routing_mode: form.routing_mode,
      });
      modalOpen.value = false;
      if (updated.routing_suggestion) {
        emit('routingSuggestion', {
          targetId: form.id,
          suggestion: updated.routing_suggestion,
        });
      }
      emit('changed', form.id);
    }
  } catch (err) {
    formError.value = err instanceof ApiClientError ? err.message : 'Failed to save version target.';
  } finally {
    saving.value = false;
  }
}

const togglingMonitor = ref(false);
const monitorError = ref('');
async function toggleActiveMonitor(): Promise<void> {
  if (!activeTarget.value || !props.canManage) return;
  togglingMonitor.value = true;
  monitorError.value = '';
  try {
    await updateTarget(String(activeTarget.value.summary.id), {
      monitored: !activeTarget.value.summary.monitored,
    });
    emit('changed', String(activeTarget.value.summary.id));
  } catch (err) {
    monitorError.value = err instanceof ApiClientError ? err.message : 'Failed to update target monitoring.';
  } finally {
    togglingMonitor.value = false;
  }
}
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <div
      v-if="monitorError"
      role="alert"
      class="border-b border-err/40 bg-err-soft px-4 py-2 text-xs text-err"
    >
      {{ monitorError }}
    </div>
    <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <div class="flex items-center gap-2 min-w-0">
        <span class="micro-label">VERSION TARGETS</span>
        <span class="font-mono text-[11px] tabular-nums text-muted">
          ({{ targets.length }})
        </span>
      </div>
      <button
        v-if="canManage"
        type="button"
        class="btn btn-sm"
        @click="openCreateModal"
      >
        <Plus class="h-3.5 w-3.5" />
        <span>Add Version</span>
      </button>
    </header>

    <div class="p-4 space-y-4">
      <div v-if="targets.length === 0" class="py-6 text-center space-y-2">
        <p class="text-sm text-muted">No version targets configured for this title yet.</p>
        <button v-if="canManage" type="button" class="btn btn-primary" @click="openCreateModal">
          <Plus class="h-3.5 w-3.5" />
          <span>Add Version Target</span>
        </button>
      </div>

      <template v-else>
        <!-- Signal-Chain Multi-Version Target Grid -->
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <SignalChainCard
            v-for="target in targets"
            :key="String(target.summary.id)"
            :label="target.summary.label"
            :library-name="libraryNameMap[String(target.summary.library_id)] ?? null"
            :folder-path="targetDisplayPath(target)"
            :profile-name="
              target.summary.quality_profile_id
                ? profileNameMap[String(target.summary.quality_profile_id)] ?? 'Profile'
                : 'No Profile'
            "
            :status="targetTone(target)"
            :status-label="targetStatusLabel(target)"
            :size-label="target.summary.total_size_bytes > 0 ? formatBytes(target.summary.total_size_bytes) : '0 B'"
            :specs="targetSpecs(target)"
            :release-group="targetReleaseGroup(target)"
            :cf-score="targetCfScore(target)"
            :cf-cutoff="targetCfCutoff(target)"
            :monitored="target.summary.monitored"
            :routing-mode="target.summary.routing_mode ?? null"
            :active="String(target.summary.id) === String(activeTarget?.summary.id)"
            clickable
            @select="emit('update:activeTargetId', String(target.summary.id))"
          />
        </div>

        <!-- Active Version Target Control Strip -->
        <div
          v-if="activeTarget"
          class="border border-border bg-bg rounded-ui p-3.5 space-y-3"
        >
          <div
            v-if="canManage || activeTarget.summary.edition || activeTarget.summary.tag_ids.length > 0"
            class="flex flex-wrap items-center justify-between gap-2.5 min-w-0"
          >
            <div v-if="canManage" class="flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                class="btn btn-sm"
                :disabled="togglingMonitor"
                @click="toggleActiveMonitor"
              >
                <Loader2 v-if="togglingMonitor" class="h-3.5 w-3.5 animate-spin" />
                <Eye v-else-if="activeTarget.summary.monitored" class="h-3.5 w-3.5 text-ok" />
                <EyeOff v-else class="h-3.5 w-3.5 text-subtle" />
                <span>{{ activeTarget.summary.monitored ? 'Monitored' : 'Unmonitored' }}</span>
              </button>

              <button
                type="button"
                class="btn btn-sm"
                :disabled="Boolean(busyAction) || Boolean(activeSearchDisabledReason)"
                :title="activeSearchDisabledReason"
                @click="emit('autoSearchTarget', String(activeTarget.summary.id))"
              >
                <Zap class="h-3.5 w-3.5" />
                <span>Search</span>
              </button>

              <button
                type="button"
                class="btn btn-sm"
                :disabled="Boolean(busyAction)"
                @click="emit('interactiveSearchTarget', String(activeTarget.summary.id))"
              >
                <Search class="h-3.5 w-3.5" />
                <span>Interactive</span>
              </button>

              <button
                type="button"
                class="btn btn-sm"
                @click="emit('organizeTarget', String(activeTarget.summary.id))"
              >
                <FolderSync class="h-3.5 w-3.5" />
                <span>Organize</span>
              </button>

              <button
                v-if="!readOnlyMode"
                type="button"
                class="btn btn-sm"
                title="Manually import a file on disk into this version target"
                @click="emit('manualImportTarget', String(activeTarget.summary.id))"
              >
                <FolderInput class="h-3.5 w-3.5" />
                <span>Manual Import</span>
              </button>

              <button
                type="button"
                class="btn btn-sm"
                @click="openEditModal(activeTarget)"
              >
                <Pencil class="h-3.5 w-3.5" />
                <span>Edit</span>
              </button>

              <button
                v-if="canMoveTarget"
                type="button"
                class="btn btn-sm"
                :title="readOnlyMode ? 'Move version (DB-only in Read-Only Safe Mode)' : 'Move version to another library or root folder'"
                @click="emit('moveTarget', String(activeTarget.summary.id))"
              >
                <ArrowRightLeft class="h-3.5 w-3.5" />
                <span>Move…</span>
              </button>

              <button
                v-if="targets.length > 1 && effectiveCanDelete"
                type="button"
                class="btn btn-sm text-err hover:bg-err-soft"
                :title="readOnlyMode ? 'Remove version from Marquee (DB-only in Read-Only Safe Mode)' : 'Delete version'"
                aria-label="Delete version"
                @click="emit('removeTarget', String(activeTarget.summary.id))"
              >
                <Trash2 class="h-3.5 w-3.5" />
              </button>
            </div>

            <div
              v-if="activeTarget.summary.edition || activeTarget.summary.tag_ids.length > 0"
              class="flex flex-wrap items-center gap-1.5 font-mono text-[11px] text-muted"
            >
              <span v-if="activeTarget.summary.edition" class="px-1.5 py-0.5 border border-border bg-card rounded-chip">
                Edition: {{ activeTarget.summary.edition }}
              </span>
              <span
                v-for="tid in activeTarget.summary.tag_ids"
                :key="String(tid)"
                class="px-1.5 py-0.5 border border-border bg-obi text-fg rounded-chip"
              >
                #{{ tagNameMap[String(tid)] ?? tid }}
              </span>
            </div>
          </div>

          <!-- Live Queue & Delayed Grabs Strip (Spec Gap #1) -->
          <div
            v-if="queueEntries.length > 0 || delayedGrabs.length > 0"
            class="space-y-1.5 border border-border bg-card rounded-ui p-2.5 text-xs"
          >
            <div
              v-for="entry in queueEntries"
              :key="`${entry.item.client_id}-${entry.item.external_id}`"
              class="flex flex-wrap items-center justify-between gap-2"
            >
              <div class="flex items-center gap-2 min-w-0">
                <Download class="h-3.5 w-3.5 shrink-0 text-accent" />
                <span class="font-medium text-fg truncate">{{ entry.item.title }}</span>
                <span class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip shrink-0">
                  {{
                    entry.tracked_download?.state === 'needs_manual_import'
                      ? 'Manual Import'
                      : entry.item.is_stalled
                        ? 'Stalled'
                        : `${Math.round((entry.item.progress ?? 0) * 100)}%`
                  }}
                </span>
              </div>
              <div v-if="effectiveCanGrab" class="flex items-center gap-1 shrink-0">
                <button
                  type="button"
                  class="btn btn-xs text-muted hover:text-err"
                  title="Remove from download queue"
                  @click="
                    emit('removeQueueEntry', {
                      clientId: entry.item.client_id,
                      externalId: entry.item.external_id,
                      blocklist: false,
                    })
                  "
                >
                  <X class="h-3 w-3" />
                  <span>Cancel</span>
                </button>
                <button
                  type="button"
                  class="btn btn-xs text-err hover:bg-err-soft"
                  title="Remove and blocklist release"
                  @click="
                    emit('removeQueueEntry', {
                      clientId: entry.item.client_id,
                      externalId: entry.item.external_id,
                      blocklist: true,
                    })
                  "
                >
                  <span>Blocklist</span>
                </button>
              </div>
            </div>

            <div
              v-for="dg in delayedGrabs"
              :key="String(dg.id)"
              class="flex flex-wrap items-center justify-between gap-2"
            >
              <div class="flex items-center gap-2 min-w-0">
                <Clock class="h-3.5 w-3.5 shrink-0 text-warn" />
                <span class="font-medium text-fg truncate">{{ dg.release_title }}</span>
                <span class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip shrink-0">
                  Delayed
                </span>
              </div>
              <div v-if="effectiveCanGrab" class="flex items-center gap-1 shrink-0">
                <button
                  type="button"
                  class="btn btn-xs btn-primary"
                  @click="emit('grabDelayedNow', String(dg.id))"
                >
                  <Zap class="h-3 w-3" />
                  <span>Grab Now</span>
                </button>
                <button
                  type="button"
                  class="btn btn-xs text-muted hover:text-err"
                  @click="emit('cancelDelayedGrab', String(dg.id))"
                >
                  <X class="h-3 w-3" />
                  <span>Cancel</span>
                </button>
              </div>
            </div>
          </div>

          <!-- Slot for OwnedFilesLedger -->
          <slot name="files" :target="activeTarget" />
        </div>
      </template>
    </div>

    <!-- Add / Edit Version Target Modal -->
    <ArchitecturalModal
      :open="modalOpen"
      :title="modalMode === 'create' ? 'Add Version Target' : 'Edit Version Target'"
      :subtitle="mediaTitle"
      size="md"
      :busy="saving"
      @close="modalOpen = false"
    >
      <form class="space-y-4" @submit.prevent="submitTarget">
        <!-- Quality Profile & Edition first so routing rules evaluate live -->
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Quality Profile</span>
            <select v-model="form.quality_profile_id" class="field text-base sm:text-sm">
              <option value="">None</option>
              <option v-for="p in profiles" :key="String(p.id)" :value="String(p.id)">
                {{ qualityProfileOptionLabel(p) }}
              </option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Edition (optional)</span>
            <input
              v-model="form.edition"
              type="text"
              class="field text-base sm:text-sm"
              placeholder="Director's Cut, IMAX..."
            />
          </label>
        </div>

        <div v-if="tags.length > 0" class="space-y-1.5">
          <span class="micro-label">Tags</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="tag in tags"
              :key="String(tag.id)"
              type="button"
              class="px-2 py-1 text-xs font-mono border rounded-chip transition-colors cursor-pointer"
              :class="
                form.tag_ids.includes(String(tag.id))
                  ? 'border-accent bg-accent text-accent-fg'
                  : 'border-border bg-bg text-fg hover:border-border-strong'
              "
              @click="toggleTag(String(tag.id))"
            >
              #{{ tag.name }}
            </button>
          </div>
        </div>

        <!-- Live Routing Rule Badge -->
        <div
          v-if="modalMode === 'create' && (evaluatingRouting || evalResult?.evaluation.matched_rule_name || destinationOverridden)"
          class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 border rounded-ui text-xs"
          :class="
            destinationOverridden
              ? 'border-border bg-obi text-muted'
              : 'border-accent/40 bg-accent-soft text-accent'
          "
        >
          <div class="flex items-center gap-1.5 min-w-0">
            <Loader2 v-if="evaluatingRouting" class="h-3.5 w-3.5 animate-spin shrink-0" />
            <Sparkles v-else class="h-3.5 w-3.5 shrink-0" />
            <span v-if="destinationOverridden">
              Manual override · Target will be <strong>Pinned</strong> to selected library
            </span>
            <span v-else-if="evalResult?.evaluation.matched_rule_name" class="truncate">
              Matched rule: <strong>{{ evalResult.evaluation.matched_rule_name }}</strong>
            </span>
            <span v-else>Evaluating routing rules…</span>
          </div>
          <button
            v-if="destinationOverridden && evalResult?.evaluation.matched_rule_id"
            type="button"
            class="underline text-xs text-accent cursor-pointer shrink-0"
            @click="destinationOverridden = false; void runLiveRoutingEval()"
          >
            Use rule
          </button>
        </div>

        <div v-if="modalMode === 'create'" class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Library</span>
            <select
              v-model="form.library_id"
              class="field text-base sm:text-sm"
              required
              @change="onManualDestinationChange"
            >
              <option v-for="lib in compatibleLibraries" :key="String(lib.id)" :value="String(lib.id)">
                {{ lib.name }}
              </option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Root Folder</span>
            <select
              v-model="form.root_folder_id"
              class="field text-base sm:text-sm"
              required
              @change="onManualDestinationChange"
            >
              <option v-for="rf in availableRootFolders" :key="String(rf.id)" :value="String(rf.id)">
                {{ rf.path }}
              </option>
            </select>
          </label>
        </div>

        <label v-else-if="availableRootFolders.length > 0" class="block space-y-1">
          <span class="micro-label">Root Folder</span>
          <select
            v-model="form.root_folder_id"
            class="field text-base sm:text-sm"
            required
          >
            <option v-for="rf in availableRootFolders" :key="String(rf.id)" :value="String(rf.id)">
              {{ rf.path }}
            </option>
          </select>
        </label>

        <!-- Inline Sibling Collision Notice -->
        <div
          v-if="destLibrarySiblings.length > 0"
          class="flex items-start gap-2 border border-warn/40 bg-warn-soft px-3 py-2 rounded-ui text-xs text-warn"
        >
          <AlertTriangle class="h-3.5 w-3.5 shrink-0 mt-0.5" />
          <span>
            This library already has {{ destLibrarySiblings.length }} version target(s)
            ({{ destLibrarySiblings.map((s) => s.summary.label).join(', ') }}).
            Adding another will create a coexisting version.
          </span>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Version Label</span>
            <input
              v-model="form.label"
              type="text"
              class="field text-base sm:text-sm"
              placeholder="e.g. 4K Remux, 1080p"
              required
              @input="labelTouched = true"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Routing Mode</span>
            <select v-model="form.routing_mode" class="field text-base sm:text-sm">
              <option value="auto">Auto (follow rules)</option>
              <option value="pinned">Pinned (stay in library)</option>
            </select>
          </label>
        </div>

        <label class="block space-y-1">
          <span class="micro-label">Folder Path</span>
          <input
            v-model="form.folder_path"
            type="text"
            class="field font-mono text-base sm:text-sm"
            required
          />
        </label>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label v-if="mediaType === 'movie'" class="block space-y-1">
            <span class="micro-label">Minimum Availability</span>
            <select v-model="form.minimum_availability" class="field text-base sm:text-sm">
              <option value="announced">Announced</option>
              <option value="in_cinemas">In Cinemas</option>
              <option value="released">Released</option>
            </select>
          </label>

          <label v-else class="block space-y-1">
            <span class="micro-label">Monitor Preset</span>
            <select v-model="form.monitor_preset" class="field text-base sm:text-sm">
              <option value="all">All Episodes</option>
              <option value="future">Future Episodes</option>
              <option value="missing">Missing Episodes</option>
              <option value="existing">Existing Episodes</option>
              <option value="first_season">First Season</option>
              <option value="latest_season">Latest Season</option>
              <option value="pilot">Pilot Episode</option>
              <option value="none">None</option>
            </select>
          </label>
        </div>

        <div class="flex flex-wrap items-center gap-4 pt-1">
          <label class="inline-flex items-center gap-2 text-sm text-fg cursor-pointer">
            <input v-model="form.monitored" type="checkbox" class="accent-[var(--accent)]" />
            <span>Monitored</span>
          </label>
          <label v-if="mediaType !== 'movie'" class="inline-flex items-center gap-2 text-sm text-fg cursor-pointer">
            <input v-model="form.use_season_folders" type="checkbox" class="accent-[var(--accent)]" />
            <span>Use Season Folders</span>
          </label>
          <label
            v-if="modalMode === 'create'"
            class="inline-flex items-center gap-2 text-sm text-fg cursor-pointer"
          >
            <input v-model="form.search_on_add" type="checkbox" class="accent-[var(--accent)]" />
            <span>Search on Add</span>
          </label>
        </div>

        <p v-if="formError" class="alert alert-err" role="alert">{{ formError }}</p>
      </form>

      <template #footer>
        <button type="button" class="btn" :disabled="saving" @click="modalOpen = false">
          Cancel
        </button>
        <button type="button" class="btn btn-primary" :disabled="saving" @click="submitTarget">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>{{ modalMode === 'create' ? 'Create Target' : 'Save Changes' }}</span>
        </button>
      </template>
    </ArchitecturalModal>
  </section>
</template>

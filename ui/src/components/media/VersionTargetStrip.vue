<script setup lang="ts">
import { computed, ref } from 'vue';
import {
  ArrowRightLeft,
  Eye,
  EyeOff,
  FolderInput,
  FolderSync,
  Loader2,
  Pencil,
  Plus,
  Search,
  Trash2,
  Zap,
} from 'lucide-vue-next';
import SignalChainCard from '@/components/primitives/SignalChainCard.vue';
import type { PendingDelayedGrabResponse, QueueEntryResponse } from '@/api/acquisition';
import type { LibraryResponse } from '@/api/libraries';
import type { MediaType } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import type { RoutingSuggestionResponse } from '@/api/routing';
import type { TagResponse } from '@/api/tags';
import { updateTarget, type VersionTargetDetailResponse } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import {
  targetCfCutoff,
  targetCfScore,
  targetDisplayPath,
  targetReleaseGroup,
  targetSpecs,
  targetStatusLabel,
  targetTone,
} from '@/lib/targetPresentation';
import TargetQueueStrip from './target/TargetQueueStrip.vue';
import VersionTargetFormModal from './target/VersionTargetFormModal.vue';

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
    canDelete: false,
    canGrab: false,
    readOnlyMode: false,
    busyAction: null,
    queueEntries: () => [],
    delayedGrabs: () => [],
  },
);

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

const profileCutoffMap = computed<Record<string, number>>(() => {
  const m: Record<string, number> = {};
  for (const p of props.profiles) {
    if (typeof p.cutoff_format_score === 'number' && p.cutoff_format_score > 0) {
      m[String(p.id)] = p.cutoff_format_score;
    }
  }
  return m;
});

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

const activeTargetQueueEntries = computed(() => {
  const tid = activeTarget.value ? String(activeTarget.value.summary.id) : null;
  if (!tid) return [];
  return props.queueEntries.filter((entry) => {
    const entryTid = entry.tracked_download?.version_target_id;
    return !entryTid || String(entryTid) === tid;
  });
});

const activeTargetDelayedGrabs = computed(() => {
  const tid = activeTarget.value ? String(activeTarget.value.summary.id) : null;
  if (!tid) return [];
  return props.delayedGrabs.filter(
    (dg) => !dg.version_target_id || String(dg.version_target_id) === tid,
  );
});

const activeSearchDisabledReason = computed(() => {
  if (!props.canGrab) return 'Requires queue.manage permission';
  if (!activeTarget.value?.summary.quality_profile_id) {
    return 'Assign a quality profile to use Auto Search';
  }
  return undefined;
});

const modalOpen = ref(false);
const modalMode = ref<'create' | 'edit'>('create');
const editingTarget = ref<VersionTargetDetailResponse | null>(null);

function openCreateModal(): void {
  if (!props.canManage) return;
  modalMode.value = 'create';
  editingTarget.value = null;
  modalOpen.value = true;
}

function openEditModal(target: VersionTargetDetailResponse): void {
  if (!props.canManage) return;
  modalMode.value = 'edit';
  editingTarget.value = target;
  modalOpen.value = true;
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
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <SignalChainCard
            v-for="target in targets"
            :key="String(target.summary.id)"
            :label="target.summary.label"
            :library-name="libraryNameMap[String(target.summary.library_id)] ?? null"
            :folder-path="targetDisplayPath(target, rootFolderPathMap)"
            :profile-name="
              target.summary.quality_profile_id
                ? profileNameMap[String(target.summary.quality_profile_id)] ?? 'Profile'
                : 'No Profile'
            "
            :status="targetTone(target, mediaType)"
            :status-label="targetStatusLabel(target, mediaType)"
            :size-label="target.summary.total_size_bytes > 0 ? formatBytes(target.summary.total_size_bytes) : '0 B'"
            :specs="targetSpecs(target, mediaType)"
            :release-group="targetReleaseGroup(target, mediaType)"
            :cf-score="targetCfScore(target)"
            :cf-cutoff="targetCfCutoff(target, profileCutoffMap)"
            :monitored="target.summary.monitored"
            :routing-mode="target.summary.routing_mode ?? null"
            :active="String(target.summary.id) === String(activeTarget?.summary.id)"
            clickable
            @select="emit('update:activeTargetId', String(target.summary.id))"
          />
        </div>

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
                v-if="targets.length > 1 && canDelete"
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

          <TargetQueueStrip
            :queue-entries="activeTargetQueueEntries"
            :delayed-grabs="activeTargetDelayedGrabs"
            :can-grab="canGrab"
            @grab-delayed-now="emit('grabDelayedNow', $event)"
            @cancel-delayed-grab="emit('cancelDelayedGrab', $event)"
            @remove-queue-entry="emit('removeQueueEntry', $event)"
          />

          <slot name="files" :target="activeTarget" />
        </div>
      </template>
    </div>

    <VersionTargetFormModal
      :open="modalOpen"
      :mode="modalMode"
      :editing-target="editingTarget"
      :media-item-id="mediaItemId"
      :media-type="mediaType"
      :media-title="mediaTitle"
      :targets="targets"
      :libraries="libraries"
      :compatible-libraries="compatibleLibraries"
      :profiles="profiles"
      :tags="tags"
      :can-manage="canManage"
      :can-grab="canGrab"
      @close="modalOpen = false"
      @saved="emit('changed', $event)"
      @routing-suggestion="emit('routingSuggestion', $event)"
    />
  </section>
</template>

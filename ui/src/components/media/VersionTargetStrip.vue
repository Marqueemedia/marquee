<script setup lang="ts">
/**
 * Flat tabbed version-target deck for multi-version media items (e.g. 4K DV + 1080p).
 *
 * Displays quality profile, target status, file specs, and permission-gated search, monitor,
 * profile change, relocation, and target removal actions via emits.
 */
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import {
  ArrowRightLeft,
  Eye,
  EyeOff,
  FolderInput,
  FolderSync,
  Loader2,
  MoreHorizontal,
  Pencil,
  Plus,
  Search,
  SlidersHorizontal,
  Trash2,
  Zap,
} from 'lucide-vue-next';
import { toneColorVar } from '@/components/primitives/types';
import type { PendingDelayedGrabResponse, QueueEntryResponse } from '@/api/acquisition';
import type { LibraryResponse } from '@/api/libraries';
import type { MediaType, SeriesType } from '@/api/media';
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
    seriesType?: SeriesType | null;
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
    seriesType: null,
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

const menuOpen = ref(false);
const menuContainerRef = ref<HTMLElement | null>(null);

function closeMenu(): void {
  menuOpen.value = false;
}

function handleDocumentClick(ev: MouseEvent): void {
  if (!menuOpen.value) return;
  if (menuContainerRef.value && !menuContainerRef.value.contains(ev.target as Node)) {
    menuOpen.value = false;
  }
}

function handleDocumentKeydown(ev: KeyboardEvent): void {
  if (menuOpen.value && ev.key === 'Escape') {
    menuOpen.value = false;
  }
}

onMounted(() => {
  document.addEventListener('click', handleDocumentClick);
  document.addEventListener('keydown', handleDocumentKeydown);
});

onBeforeUnmount(() => {
  document.removeEventListener('click', handleDocumentClick);
  document.removeEventListener('keydown', handleDocumentKeydown);
});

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

const activeTargetTone = computed(() =>
  activeTarget.value ? targetTone(activeTarget.value, props.mediaType) : 'muted',
);

const activeTargetColor = computed(() => toneColorVar(activeTargetTone.value));

const activeTargetStatusLabel = computed(() =>
  activeTarget.value ? targetStatusLabel(activeTarget.value, props.mediaType) : '',
);

const activeTargetLibraryName = computed(() =>
  activeTarget.value ? libraryNameMap.value[String(activeTarget.value.summary.library_id)] ?? null : null,
);

const activeTargetPath = computed(() =>
  activeTarget.value ? targetDisplayPath(activeTarget.value, rootFolderPathMap.value) : null,
);

const activeTargetProfileName = computed(() => {
  if (!activeTarget.value) return null;
  const pid = activeTarget.value.summary.quality_profile_id;
  return pid ? profileNameMap.value[String(pid)] ?? 'Profile' : null;
});

const activeTargetSpecs = computed(() =>
  activeTarget.value ? targetSpecs(activeTarget.value, props.mediaType) : null,
);

const activeTargetSpecTokens = computed(() =>
  activeTargetSpecs.value
    ? activeTargetSpecs.value
        .split('·')
        .map((token) => token.trim())
        .filter(Boolean)
    : [],
);

const showActiveTargetLibrary = computed(() => {
  if (!activeTarget.value || !activeTargetLibraryName.value) return false;
  return (
    activeTargetLibraryName.value.trim().toLowerCase() !==
    activeTarget.value.summary.label.trim().toLowerCase()
  );
});

const activeTargetReleaseGroup = computed(() =>
  activeTarget.value ? targetReleaseGroup(activeTarget.value, props.mediaType) : null,
);

const activeTargetCfScore = computed(() =>
  activeTarget.value ? targetCfScore(activeTarget.value) : null,
);

const activeTargetCfCutoff = computed(() =>
  activeTarget.value ? targetCfCutoff(activeTarget.value, profileCutoffMap.value) : null,
);

const formattedActiveCf = computed(() => {
  const score = activeTargetCfScore.value;
  if (typeof score !== 'number') return null;
  const prefix = score > 0 ? '+' : '';
  const scoreStr = `${prefix}${score.toLocaleString()}`;
  const cutoff = activeTargetCfCutoff.value;
  return cutoff ? `${scoreStr} / ${cutoff.toLocaleString()}` : scoreStr;
});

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

function targetTabShortMeta(target: VersionTargetDetailResponse): string {
  const s = target.summary;
  if (props.mediaType === 'movie') {
    if (s.best_resolution) return s.best_resolution;
    return s.file_count > 0 ? `${s.file_count}f` : 'Missing';
  }
  if (s.monitored_episode_count > 0) {
    return `${s.available_episode_count}/${s.monitored_episode_count}`;
  }
  return s.best_resolution || (s.file_count > 0 ? `${s.file_count}f` : 'Missing');
}

function selectTarget(id: string): void {
  closeMenu();
  emit('update:activeTargetId', id);
}

function handleTargetTabKeydown(ev: KeyboardEvent, idx: number): void {
  const list = props.targets;
  if (list.length === 0) return;
  let nextIdx = idx;
  if (ev.key === 'ArrowRight') {
    ev.preventDefault();
    nextIdx = (idx + 1) % list.length;
  } else if (ev.key === 'ArrowLeft') {
    ev.preventDefault();
    nextIdx = (idx - 1 + list.length) % list.length;
  } else if (ev.key === 'Home') {
    ev.preventDefault();
    nextIdx = 0;
  } else if (ev.key === 'End') {
    ev.preventDefault();
    nextIdx = list.length - 1;
  } else {
    return;
  }
  const target = list[nextIdx];
  if (!target) return;
  selectTarget(String(target.summary.id));
  const tabs = (ev.currentTarget as HTMLElement)?.parentElement?.querySelectorAll<HTMLButtonElement>('[role="tab"]');
  tabs?.[nextIdx]?.focus();
}

function handleTargetMenuKeydown(ev: KeyboardEvent): void {
  if (!menuOpen.value || !menuContainerRef.value) return;
  const items = Array.from(
    menuContainerRef.value.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled)'),
  );
  if (items.length === 0) return;
  const idx = items.indexOf(document.activeElement as HTMLButtonElement);
  if (ev.key === 'ArrowDown') {
    ev.preventDefault();
    items[(idx + 1) % items.length]?.focus();
  } else if (ev.key === 'ArrowUp') {
    ev.preventDefault();
    items[(idx - 1 + items.length) % items.length]?.focus();
  } else if (ev.key === 'Home') {
    ev.preventDefault();
    items[0]?.focus();
  } else if (ev.key === 'End') {
    ev.preventDefault();
    items[items.length - 1]?.focus();
  }
}

function triggerMenuAction(action: () => void): void {
  closeMenu();
  action();
}

const modalOpen = ref(false);
const modalMode = ref<'create' | 'edit'>('create');
const editingTarget = ref<VersionTargetDetailResponse | null>(null);

function openCreateModal(): void {
  if (!props.canManage) return;
  closeMenu();
  modalMode.value = 'create';
  editingTarget.value = null;
  modalOpen.value = true;
}

function openEditModal(target: VersionTargetDetailResponse): void {
  if (!props.canManage) return;
  closeMenu();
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
  <section class="border border-border bg-card rounded-ui">
    <div
      v-if="monitorError"
      role="alert"
      class="border-b border-err/40 bg-err-soft px-4 py-2 text-xs text-err"
    >
      {{ monitorError }}
    </div>

    <!-- Header: Flat Underline Version Tab Strip + Compact '+' -->
    <header
      class="flex items-center justify-between gap-2 border-b border-border bg-bg/40 px-3 sm:px-4 rounded-t-ui"
      :class="targets.length > 0 ? 'pt-1' : 'py-2'"
    >
      <div
        v-if="targets.length > 0"
        class="flex items-center gap-1 overflow-x-auto whitespace-nowrap min-w-0 [-ms-overflow-style:none] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        role="tablist"
        aria-label="Version targets"
      >
        <button
          v-for="(target, targetIdx) in targets"
          :key="String(target.summary.id)"
          type="button"
          role="tab"
          :aria-selected="String(target.summary.id) === String(activeTarget?.summary.id)"
          :tabindex="String(target.summary.id) === String(activeTarget?.summary.id) ? 0 : -1"
          class="inline-flex items-center gap-1.5 px-2.5 py-2 border-b-2 text-xs font-medium transition-colors cursor-pointer shrink-0"
          :class="
            String(target.summary.id) === String(activeTarget?.summary.id)
              ? 'border-accent text-fg font-semibold'
              : 'border-transparent text-muted hover:text-fg'
          "
          @click="selectTarget(String(target.summary.id))"
          @keydown="handleTargetTabKeydown($event, targetIdx)"
        >
          <span
            class="h-2 w-2 rounded-full shrink-0"
            :style="{ backgroundColor: toneColorVar(targetTone(target, mediaType)) }"
            aria-hidden="true"
          />
          <span>{{ target.summary.label }}</span>
          <span class="font-mono text-[11px] text-subtle">
            {{ targetTabShortMeta(target) }}
          </span>
        </button>
      </div>
      <div v-else class="flex items-center gap-2 min-w-0">
        <span class="micro-label">VERSIONS</span>
      </div>

      <button
        v-if="canManage"
        type="button"
        class="inline-flex h-7 items-center gap-1 rounded-ui border border-border bg-card px-2 text-xs font-medium text-muted hover:text-fg hover:border-border-strong transition-colors cursor-pointer shrink-0"
        :class="targets.length > 0 ? 'mb-1' : ''"
        aria-label="Add Version"
        title="Add Version"
        @click="openCreateModal"
      >
        <Plus class="h-3.5 w-3.5" />
        <span class="hidden sm:inline">Add Version</span>
      </button>
    </header>

    <div v-if="targets.length === 0" class="p-6 text-center space-y-2">
      <p class="text-sm text-muted">No version targets configured for this title yet.</p>
      <button v-if="canManage" type="button" class="btn btn-primary" @click="openCreateModal">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Version Target</span>
      </button>
    </div>

    <!-- Unified Flat Active Version Deck -->
    <div v-else-if="activeTarget" class="min-w-0">
      <div class="p-3.5 sm:p-4 space-y-3 min-w-0">
        <!-- Row 1: Version Identity + Compact Scoped Actions -->
        <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 min-w-0">
          <div class="space-y-1 min-w-0 flex-1">
            <div class="flex flex-wrap items-center gap-x-2 gap-y-1 min-w-0">
              <h3 class="text-sm font-semibold text-fg truncate">
                {{ activeTarget.summary.label }}
              </h3>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase tracking-wider border border-border bg-bg rounded-chip shrink-0"
                :style="{ color: activeTargetColor }"
              >
                {{ activeTargetStatusLabel }}
              </span>
              <span
                v-if="showActiveTargetLibrary"
                class="font-mono text-[11px] text-muted truncate max-w-[160px]"
                :title="activeTargetLibraryName ?? undefined"
              >
                {{ activeTargetLibraryName }}
              </span>
              <span
                v-if="activeTarget.summary.routing_mode === 'pinned'"
                class="px-1.5 py-0.5 font-mono text-[10px] text-muted border border-border bg-bg rounded-chip shrink-0"
                title="Pinned to this library (routing rules skipped)"
              >
                Pinned
              </span>
            </div>

            <div
              v-if="activeTargetPath"
              class="font-mono text-[11px] text-muted truncate"
              :title="activeTargetPath"
            >
              {{ activeTargetPath }}
            </div>
          </div>

          <!-- Compact 1-Row Version Actions: Auto Search, Interactive, Monitored, ••• -->
          <div v-if="canManage" class="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              class="inline-flex h-8 items-center gap-1.5 bg-accent px-2.5 text-xs font-semibold text-accent-fg rounded-ui hover:opacity-95 transition-opacity cursor-pointer disabled:opacity-50"
              :disabled="Boolean(busyAction) || Boolean(activeSearchDisabledReason)"
              :title="activeSearchDisabledReason || 'Auto Search'"
              @click="emit('autoSearchTarget', String(activeTarget.summary.id))"
            >
              <Loader2 v-if="busyAction === 'autoSearch'" class="h-3.5 w-3.5 animate-spin" />
              <Zap v-else class="h-3.5 w-3.5" />
              <span>Auto<span class="hidden sm:inline"> Search</span></span>
            </button>

            <button
              type="button"
              class="inline-flex h-8 items-center gap-1.5 border border-border bg-bg px-2.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui transition-colors cursor-pointer disabled:opacity-50"
              :disabled="Boolean(busyAction)"
              @click="emit('interactiveSearchTarget', String(activeTarget.summary.id))"
            >
              <Search class="h-3.5 w-3.5" />
              <span>Interactive</span>
            </button>

            <button
              type="button"
              class="inline-flex h-8 items-center justify-center gap-1.5 border border-border bg-bg px-2 sm:px-2.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui transition-colors cursor-pointer disabled:opacity-50"
              :aria-label="activeTarget.summary.monitored ? 'Monitored' : 'Unmonitored'"
              :title="activeTarget.summary.monitored ? 'Monitored' : 'Unmonitored'"
              :disabled="togglingMonitor"
              @click="toggleActiveMonitor"
            >
              <Loader2 v-if="togglingMonitor" class="h-3.5 w-3.5 animate-spin" />
              <Eye v-else-if="activeTarget.summary.monitored" class="h-3.5 w-3.5 text-ok" />
              <EyeOff v-else class="h-3.5 w-3.5 text-subtle" />
              <span class="hidden sm:inline">{{ activeTarget.summary.monitored ? 'Monitored' : 'Unmonitored' }}</span>
            </button>

            <div ref="menuContainerRef" class="relative">
              <button
                type="button"
                class="inline-flex h-8 w-8 items-center justify-center border border-border bg-bg text-muted hover:text-fg hover:border-border-strong rounded-ui transition-colors cursor-pointer"
                aria-label="More version actions"
                title="More version actions"
                aria-haspopup="menu"
                :aria-expanded="menuOpen"
                @click.stop="menuOpen = !menuOpen"
              >
                <MoreHorizontal class="h-3.5 w-3.5" />
              </button>

              <div
                v-if="menuOpen"
                role="menu"
                aria-label="Version actions"
                class="absolute right-0 mt-1.5 w-52 border border-border-strong bg-card rounded-ui shadow-lg py-1 z-30 text-xs"
                @keydown="handleTargetMenuKeydown"
              >
                <button
                  type="button"
                  role="menuitem"
                  class="w-full flex items-center gap-2 px-3 py-1.5 text-left text-fg hover:bg-obi transition-colors cursor-pointer"
                  @click="triggerMenuAction(() => emit('organizeTarget', String(activeTarget!.summary.id)))"
                >
                  <FolderSync class="h-3.5 w-3.5 text-muted shrink-0" />
                  <span>Organize / Rename</span>
                </button>

                <button
                  v-if="!readOnlyMode"
                  type="button"
                  role="menuitem"
                  class="w-full flex items-center gap-2 px-3 py-1.5 text-left text-fg hover:bg-obi transition-colors cursor-pointer"
                  title="Manually import a file on disk into this version target"
                  @click="triggerMenuAction(() => emit('manualImportTarget', String(activeTarget!.summary.id)))"
                >
                  <FolderInput class="h-3.5 w-3.5 text-muted shrink-0" />
                  <span>Manual Import…</span>
                </button>

                <button
                  type="button"
                  role="menuitem"
                  class="w-full flex items-center gap-2 px-3 py-1.5 text-left text-fg hover:bg-obi transition-colors cursor-pointer"
                  @click="openEditModal(activeTarget!)"
                >
                  <Pencil class="h-3.5 w-3.5 text-muted shrink-0" />
                  <span>Edit Version…</span>
                </button>

                <button
                  v-if="canMoveTarget"
                  type="button"
                  role="menuitem"
                  class="w-full flex items-center gap-2 px-3 py-1.5 text-left text-fg hover:bg-obi transition-colors cursor-pointer"
                  :title="readOnlyMode ? 'Move version (DB-only in Read-Only Safe Mode)' : 'Move version to another library or root folder'"
                  @click="triggerMenuAction(() => emit('moveTarget', String(activeTarget!.summary.id)))"
                >
                  <ArrowRightLeft class="h-3.5 w-3.5 text-muted shrink-0" />
                  <span>Move Version…</span>
                </button>

                <template v-if="targets.length > 1 && canDelete">
                  <div class="my-1 border-t border-border" />
                  <button
                    type="button"
                    role="menuitem"
                    aria-label="Delete version"
                    class="w-full flex items-center gap-2 px-3 py-1.5 text-left text-err hover:bg-err-soft transition-colors cursor-pointer"
                    :title="readOnlyMode ? 'Remove version from Marquee (DB-only in Read-Only Safe Mode)' : 'Delete version'"
                    @click="triggerMenuAction(() => emit('removeTarget', String(activeTarget!.summary.id)))"
                  >
                    <Trash2 class="h-3.5 w-3.5 shrink-0" />
                    <span>Remove Version…</span>
                  </button>
                </template>
              </div>
            </div>
          </div>
        </div>

        <!-- Row 2: Compact Profile + Spec Chips Strip -->
        <div class="flex flex-wrap items-center gap-1.5 pt-2.5 border-t border-border text-xs">
          <span
            class="inline-flex items-center gap-1.5 rounded-chip border border-border bg-bg px-2 py-0.5 font-medium"
            :class="activeTargetProfileName ? 'text-fg' : 'text-warn'"
          >
            <SlidersHorizontal
              class="h-3 w-3 shrink-0"
              :class="activeTargetProfileName ? 'text-accent' : 'text-warn'"
              aria-hidden="true"
            />
            <span>{{ activeTargetProfileName || 'No Profile' }}</span>
          </span>

          <span
            v-for="spec in activeTargetSpecTokens"
            :key="spec"
            class="px-2 py-0.5 rounded-chip bg-bg font-mono text-[11px] text-muted"
          >
            {{ spec }}
          </span>

          <template v-if="mediaType !== 'movie'">
            <span
              v-if="activeTargetReleaseGroup"
              class="px-2 py-0.5 rounded-chip bg-bg font-mono text-[11px] text-muted"
            >
              Group: <strong class="font-medium text-fg">{{ activeTargetReleaseGroup }}</strong>
            </span>
            <span
              v-if="formattedActiveCf"
              class="px-2 py-0.5 rounded-chip bg-bg font-mono text-[11px] tabular-nums text-muted"
            >
              CF <strong class="font-medium text-fg">{{ formattedActiveCf }}</strong>
            </span>
            <span
              v-if="activeTarget.summary.total_size_bytes > 0"
              class="px-2 py-0.5 rounded-chip bg-bg font-mono text-[11px] tabular-nums text-muted"
            >
              {{ formatBytes(activeTarget.summary.total_size_bytes) }}
            </span>
          </template>

          <span
            v-if="activeTarget.summary.preferred_language"
            class="px-2 py-0.5 border border-accent/40 bg-accent-soft font-mono text-[11px] text-accent rounded-chip"
          >
            Language: {{ activeTarget.summary.preferred_language }}
          </span>
          <span
            v-if="activeTarget.summary.edition"
            class="px-2 py-0.5 bg-bg font-mono text-[11px] text-muted rounded-chip"
          >
            Edition: {{ activeTarget.summary.edition }}
          </span>
          <span
            v-for="tid in activeTarget.summary.tag_ids"
            :key="String(tid)"
            class="px-2 py-0.5 bg-bg font-mono text-[11px] text-muted rounded-chip"
          >
            #{{ tagNameMap[String(tid)] ?? tid }}
          </span>
        </div>

        <!-- Queue / Delayed Grabs -->
        <TargetQueueStrip
          :queue-entries="activeTargetQueueEntries"
          :delayed-grabs="activeTargetDelayedGrabs"
          :can-grab="canGrab"
          @grab-delayed-now="emit('grabDelayedNow', $event)"
          @cancel-delayed-grab="emit('cancelDelayedGrab', $event)"
          @remove-queue-entry="emit('removeQueueEntry', $event)"
        />
      </div>

      <!-- Flush Owned Files Slot (zero nested card borders) -->
      <slot name="files" :target="activeTarget" :cf-cutoff="activeTargetCfCutoff" />
    </div>

    <VersionTargetFormModal
      :open="modalOpen"
      :mode="modalMode"
      :editing-target="editingTarget"
      :media-item-id="mediaItemId"
      :media-type="mediaType"
      :series-type="seriesType"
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

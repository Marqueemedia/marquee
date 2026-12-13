<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import {
  Bookmark,
  BookmarkCheck,
  Calendar,
  ChevronDown,
  ChevronRight,
  Clock,
  Download,
  Link2,
  Loader2,
  Search,
  Trash2,
  Zap,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { type LifecycleTone, toneColorVar } from '@/components/primitives/types';
import type { PendingDelayedGrabResponse, QueueEntryResponse } from '@/api/acquisition';
import {
  assignFileEpisodes,
  deleteMediaFile,
  type EpisodeResponse,
  type MediaFileResponse,
  type MediaType,
  type SeasonWithEpisodesResponse,
} from '@/api/media';
import {
  applyMonitorPreset,
  setEpisodesMonitoring,
  setSeasonMonitoring,
  type MonitorPreset,
  type TargetEpisodeResponse,
  type VersionTargetDetailResponse,
} from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatDateTime } from '@/lib/format';

const MONITOR_PRESET_OPTIONS: Array<{ value: MonitorPreset; label: string }> = [
  { value: 'all', label: 'All Episodes' },
  { value: 'future', label: 'Future Episodes' },
  { value: 'missing', label: 'Missing Episodes' },
  { value: 'existing', label: 'Existing Episodes' },
  { value: 'first_season', label: 'First Season' },
  { value: 'latest_season', label: 'Latest Season' },
  { value: 'pilot', label: 'Pilot Episode' },
  { value: 'none', label: 'None' },
];

const props = withDefaults(
  defineProps<{
    mediaType: MediaType;
    seasons: SeasonWithEpisodesResponse[];
    targets: VersionTargetDetailResponse[];
    activeTarget: VersionTargetDetailResponse | null;
    canManage: boolean;
    canDelete?: boolean;
    canGrab?: boolean;
    readOnlyMode?: boolean;
    recycleBinPath?: string | null;
    busyAction?: string | null;
    queueEntries?: QueueEntryResponse[];
    delayedGrabs?: PendingDelayedGrabResponse[];
  }>(),
  {
    canDelete: false,
    canGrab: undefined,
    readOnlyMode: false,
    recycleBinPath: null,
    busyAction: null,
    queueEntries: () => [],
    delayedGrabs: () => [],
  },
);

const effectiveCanGrab = computed(() => props.canGrab ?? props.canManage);

const autoSearchDisabledReason = computed(() => {
  if (!effectiveCanGrab.value) return 'Requires queue.manage permission';
  if (!props.activeTarget?.summary.quality_profile_id) {
    return 'Assign a quality profile to use Auto Search';
  }
  return undefined;
});

const emit = defineEmits<{
  changed: [];
  autoSearchScope: [scope: { targetId: string; season?: number; episode?: number }];
  interactiveSearchScope: [scope: { targetId: string; season?: number; episode?: number; label: string }];
}>();

const expandedSeasons = ref<Record<number, boolean>>({});
const initializedForItem = ref(false);
const episodeFilter = ref<'all' | 'missing' | 'upgrade' | 'on_disk'>('all');
const busyKey = ref<string | null>(null);
const monitorError = ref('');

// Match / reassign file to episode modal state
const fileToMatch = ref<MediaFileResponse | null>(null);
const matchEpisodeIds = ref<string[]>([]);
const savingFileMatch = ref(false);
const fileMatchError = ref('');

// Delete file confirmation state
const fileToDelete = ref<MediaFileResponse | null>(null);
const deletingFile = ref(false);
const deleteFileError = ref<string | null>(null);

// Sort seasons descending (latest regular season first) with Specials (0) at the bottom.
const orderedSeasons = computed(() => {
  return [...props.seasons].sort((a, b) => {
    if (a.season_number === 0 && b.season_number !== 0) return 1;
    if (b.season_number === 0 && a.season_number !== 0) return -1;
    return b.season_number - a.season_number;
  });
});

const hasAnyEpisodes = computed(() => props.seasons.some((s) => s.episodes.length > 0));

// Fast lookup: targetId -> episodeId -> TargetEpisodeResponse
const targetEpisodeMap = computed(() => {
  const outer = new Map<string, Map<string, TargetEpisodeResponse>>();
  for (const t of props.targets) {
    const inner = new Map<string, TargetEpisodeResponse>();
    for (const ep of t.episodes) {
      inner.set(String(ep.episode_id), ep);
    }
    outer.set(String(t.summary.id), inner);
  }
  return outer;
});

// Fast lookup for active target files by episodeId
const activeFilesByEpisode = computed(() => {
  const map = new Map<string, MediaFileResponse[]>();
  const target = props.activeTarget;
  if (!target) return map;
  for (const file of target.files) {
    for (const epId of file.episode_ids) {
      const key = String(epId);
      const list = map.get(key) ?? [];
      list.push(file);
      map.set(key, list);
    }
  }
  return map;
});

function episodeStateForTarget(targetId: string, episodeId: string): TargetEpisodeResponse | null {
  return targetEpisodeMap.value.get(targetId)?.get(episodeId) ?? null;
}

function filesForEpisode(episodeId: string | number): MediaFileResponse[] {
  return activeFilesByEpisode.value.get(String(episodeId)) ?? [];
}

function episodeHasFile(ep: EpisodeResponse): boolean {
  if (filesForEpisode(ep.id).length > 0) return true;
  const activeId = props.activeTarget ? String(props.activeTarget.summary.id) : null;
  if (!activeId) return false;
  return episodeStateForTarget(activeId, String(ep.id))?.has_file ?? false;
}

function episodeMonitored(ep: EpisodeResponse): boolean {
  const activeId = props.activeTarget ? String(props.activeTarget.summary.id) : null;
  if (!activeId) return false;
  return episodeStateForTarget(activeId, String(ep.id))?.monitored ?? false;
}

function episodeCutoffMet(ep: EpisodeResponse): boolean {
  const activeId = props.activeTarget ? String(props.activeTarget.summary.id) : null;
  if (!activeId) return false;
  return episodeStateForTarget(activeId, String(ep.id))?.cutoff_met ?? false;
}

function activeEpisodeState(ep: EpisodeResponse): TargetEpisodeResponse | null {
  const activeId = props.activeTarget ? String(props.activeTarget.summary.id) : null;
  if (!activeId) return null;
  return episodeStateForTarget(activeId, String(ep.id));
}

function episodeRowBorderClass(ep: EpisodeResponse): string {
  const state = activeEpisodeState(ep);
  const hasFile = episodeHasFile(ep);
  if (hasFile) {
    if (state?.monitored && !state.cutoff_met) return 'border-l-warn';
    return 'border-l-ok';
  }
  if (!state?.monitored) return 'border-l-border';
  if (isEpisodeUpcoming(ep)) return 'border-l-info';
  return 'border-l-err';
}

function episodeQueueBadge(epId: string | number): { label: string; tone: 'accent' | 'warn' } | null {
  const key = String(epId);
  const q = props.queueEntries.find((entry) =>
    entry.tracked_download?.episode_ids?.some((id) => String(id) === key),
  );
  if (q) {
    if (q.tracked_download?.state === 'needs_manual_import') {
      return { label: 'Manual Import', tone: 'warn' };
    }
    if (q.item.is_stalled) {
      return { label: 'Stalled', tone: 'warn' };
    }
    return {
      label: `Downloading ${Math.round((q.item.progress ?? 0) * 100)}%`,
      tone: 'accent',
    };
  }
  const dg = props.delayedGrabs.find((d) => d.episode_ids.some((id) => String(id) === key));
  if (dg) {
    return { label: 'Delayed', tone: 'warn' };
  }
  return null;
}

function episodeSceneBadge(ep: EpisodeResponse): string | null {
  const hasSceneSe =
    ep.scene_season_number != null &&
    ep.scene_episode_number != null &&
    (ep.scene_season_number !== ep.season_number || ep.scene_episode_number !== ep.episode_number);
  if (hasSceneSe) {
    return `Scene S${pad2(ep.scene_season_number!)}E${pad2(ep.scene_episode_number!)}`;
  }
  if (
    ep.scene_absolute_number != null &&
    ep.scene_absolute_number !== ep.absolute_number
  ) {
    return `Scene #${ep.scene_absolute_number}`;
  }
  return null;
}

function pad2(n: number): string {
  return String(n).padStart(2, '0');
}

function parseLocalAirDate(airDate: string | null | undefined): Date | null {
  if (!airDate) return null;
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(airDate.trim());
  if (!m) {
    const parsed = new Date(airDate);
    return Number.isNaN(parsed.getTime()) ? null : parsed;
  }
  return new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]), 12, 0, 0);
}

function isEpisodeUpcoming(ep: EpisodeResponse): boolean {
  if (ep.air_timestamp) {
    const ts = Date.parse(ep.air_timestamp);
    if (!Number.isNaN(ts)) return ts > Date.now();
  }
  const d = parseLocalAirDate(ep.air_date);
  if (!d) return false;
  const now = new Date();
  const todayNoon = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 12, 0, 0);
  return d.getTime() > todayNoon.getTime();
}

function formatEpisodeAirDate(airDate: string | null | undefined): string {
  const d = parseLocalAirDate(airDate);
  if (!d) return airDate || '';
  try {
    return new Intl.DateTimeFormat(undefined, {
      month: 'short',
      day: 'numeric',
      year: 'numeric',
    }).format(d);
  } catch {
    return airDate || '';
  }
}

function formatEpisodeAirRelative(ep: EpisodeResponse): string | null {
  const d = parseLocalAirDate(ep.air_date);
  if (!d) return null;
  const now = new Date();
  const todayNoon = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 12, 0, 0);
  const diffDays = Math.round((d.getTime() - todayNoon.getTime()) / 86_400_000);
  if (diffDays === 0) return 'Today';
  if (diffDays === 1) return 'Tomorrow';
  if (diffDays === -1) return 'Yesterday';
  if (diffDays > 1 && diffDays <= 90) return `In ${diffDays}d`;
  if (diffDays < -1 && diffDays >= -30) return `${Math.abs(diffDays)}d ago`;
  if (diffDays < -30 && diffDays >= -330) return `${Math.round(Math.abs(diffDays) / 30)}mo ago`;
  return null;
}

function fileQualityLabel(f: MediaFileResponse): string | null {
  if (f.quality_source && f.resolution) return `${f.quality_source}-${f.resolution}`;
  return f.quality_tier || f.resolution || f.quality_source || null;
}

function episodeTone(state: TargetEpisodeResponse | null, ep: EpisodeResponse): LifecycleTone {
  if (!state || !state.monitored) return 'muted';
  if (state.cutoff_met) return 'ok';
  if (state.has_file) return 'warn';
  if (isEpisodeUpcoming(ep)) return 'muted';
  return 'err';
}

function seasonStats(season: SeasonWithEpisodesResponse): {
  owned: number;
  total: number;
  allMonitored: boolean;
  someMonitored: boolean;
} {
  let owned = 0;
  let monitoredCount = 0;
  for (const ep of season.episodes) {
    if (episodeHasFile(ep)) owned += 1;
    if (episodeMonitored(ep)) monitoredCount += 1;
  }
  return {
    owned,
    total: season.episodes.length,
    allMonitored: season.episodes.length > 0 && monitoredCount === season.episodes.length,
    someMonitored: monitoredCount > 0 && monitoredCount < season.episodes.length,
  };
}

function filteredEpisodesForSeason(season: SeasonWithEpisodesResponse): EpisodeResponse[] {
  if (episodeFilter.value === 'missing') {
    return season.episodes.filter(
      (e) => episodeMonitored(e) && !episodeHasFile(e) && !isEpisodeUpcoming(e),
    );
  }
  if (episodeFilter.value === 'upgrade') {
    return season.episodes.filter(
      (e) => episodeMonitored(e) && episodeHasFile(e) && !episodeCutoffMet(e),
    );
  }
  if (episodeFilter.value === 'on_disk') {
    return season.episodes.filter((e) => episodeHasFile(e));
  }
  return season.episodes;
}

const allSeasonsExpanded = computed(
  () =>
    orderedSeasons.value.length > 0 &&
    orderedSeasons.value.every((s) => Boolean(expandedSeasons.value[s.season_number])),
);

function toggleAllSeasons(): void {
  const nextVal = !allSeasonsExpanded.value;
  const next: Record<number, boolean> = {};
  for (const s of orderedSeasons.value) {
    next[s.season_number] = nextVal;
  }
  expandedSeasons.value = next;
}

function initExpandedSeasons(seasons: SeasonWithEpisodesResponse[]): void {
  const next: Record<number, boolean> = {};
  for (const s of seasons) {
    if (s.season_number === 0) {
      next[s.season_number] = false;
    } else {
      const owned = s.episodes.filter((e) => episodeHasFile(e)).length;
      next[s.season_number] = s.episodes.length > 0 && owned < s.episodes.length;
    }
  }
  expandedSeasons.value = next;
  initializedForItem.value = true;
}

watch(
  [orderedSeasons, () => props.activeTarget?.summary.id],
  ([list], [, prevTargetId]) => {
    if (list.length === 0) {
      expandedSeasons.value = {};
      initializedForItem.value = false;
      return;
    }
    const targetChanged =
      prevTargetId !== undefined && props.activeTarget?.summary.id !== prevTargetId;
    if (!initializedForItem.value || targetChanged) {
      initExpandedSeasons(list);
    }
  },
  { immediate: true },
);

function toggleSeason(seasonNumber: number): void {
  expandedSeasons.value = {
    ...expandedSeasons.value,
    [seasonNumber]: !expandedSeasons.value[seasonNumber],
  };
}

async function handlePresetChange(preset: MonitorPreset): Promise<void> {
  if (!props.activeTarget || !props.canManage) return;
  busyKey.value = 'preset';
  monitorError.value = '';
  try {
    await applyMonitorPreset(String(props.activeTarget.summary.id), { preset });
    emit('changed');
  } catch (err) {
    monitorError.value =
      err instanceof ApiClientError ? err.message : 'Failed to apply monitor preset.';
  } finally {
    busyKey.value = null;
  }
}

async function toggleSeasonMonitor(season: SeasonWithEpisodesResponse): Promise<void> {
  if (!props.activeTarget || !props.canManage) return;
  const stats = seasonStats(season);
  const key = `season-${season.season_number}`;
  busyKey.value = key;
  monitorError.value = '';
  try {
    await setSeasonMonitoring(String(props.activeTarget.summary.id), season.season_number, {
      monitored: !stats.allMonitored,
    });
    emit('changed');
  } catch (err) {
    monitorError.value = err instanceof Error ? err.message : 'Failed to update season monitoring.';
  } finally {
    busyKey.value = null;
  }
}

async function toggleEpisodeMonitor(ep: EpisodeResponse): Promise<void> {
  if (!props.activeTarget || !props.canManage) return;
  const activeId = String(props.activeTarget.summary.id);
  const current = episodeStateForTarget(activeId, String(ep.id));
  const key = `ep-${ep.id}`;
  busyKey.value = key;
  monitorError.value = '';
  try {
    await setEpisodesMonitoring({
      version_target_id: activeId,
      episode_ids: [String(ep.id)],
      monitored: !(current?.monitored ?? false),
    });
    emit('changed');
  } catch (err) {
    monitorError.value = err instanceof Error ? err.message : 'Failed to update episode monitoring.';
  } finally {
    busyKey.value = null;
  }
}

function openMatchFile(file: MediaFileResponse): void {
  if (!props.canManage) return;
  fileToMatch.value = file;
  matchEpisodeIds.value = file.episode_ids.map(String);
  fileMatchError.value = '';
}

function toggleMatchEpisode(epId: string): void {
  if (matchEpisodeIds.value.includes(epId)) {
    matchEpisodeIds.value = matchEpisodeIds.value.filter((id) => id !== epId);
  } else {
    matchEpisodeIds.value = [...matchEpisodeIds.value, epId];
  }
}

defineExpose({ openMatchFile });

async function saveFileMatch(): Promise<void> {
  if (!fileToMatch.value) return;
  savingFileMatch.value = true;
  fileMatchError.value = '';
  try {
    await assignFileEpisodes(String(fileToMatch.value.id), {
      episode_ids: matchEpisodeIds.value,
    });
    fileToMatch.value = null;
    emit('changed');
  } catch (err) {
    fileMatchError.value =
      err instanceof ApiClientError ? err.message : 'Failed to reassign file to episode.';
  } finally {
    savingFileMatch.value = false;
  }
}

function openDeleteFile(file: MediaFileResponse): void {
  if (!props.canDelete || props.readOnlyMode) return;
  deleteFileError.value = null;
  fileToDelete.value = file;
}

async function confirmDeleteFile(): Promise<void> {
  if (!fileToDelete.value) return;
  deletingFile.value = true;
  deleteFileError.value = null;
  try {
    await deleteMediaFile(String(fileToDelete.value.id));
    fileToDelete.value = null;
    emit('changed');
  } catch (err) {
    deleteFileError.value =
      err instanceof ApiClientError ? err.message : 'Failed to delete media file.';
  } finally {
    deletingFile.value = false;
  }
}

function seasonLabel(season: SeasonWithEpisodesResponse): string {
  return season.name || (season.season_number === 0 ? 'Specials' : `Season ${season.season_number}`);
}

function seasonYear(season: SeasonWithEpisodesResponse): string | null {
  if (!season.air_date) return null;
  return season.air_date.slice(0, 4);
}
</script>

<template>
  <section v-if="orderedSeasons.length > 0" class="space-y-3">
    <div
      v-if="monitorError"
      role="alert"
      class="border border-err/40 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
    >
      {{ monitorError }}
    </div>

    <!-- Section Header: Heading + Monitor Preset + Episode Filter -->
    <div class="flex flex-wrap items-center justify-between gap-2">
      <h2 class="micro-label">SEASONS &amp; EPISODES</h2>

      <div class="flex flex-wrap items-center gap-2">
        <select
          v-if="canManage && activeTarget"
          :value="activeTarget.summary.monitor_preset || 'all'"
          :disabled="busyKey === 'preset'"
          class="field h-10 sm:h-8 w-auto max-w-full px-2.5 text-base sm:text-xs"
          title="Monitor preset"
          aria-label="Monitor preset"
          @change="handlePresetChange(($event.target as HTMLSelectElement).value as MonitorPreset)"
        >
          <option v-for="opt in MONITOR_PRESET_OPTIONS" :key="opt.value" :value="opt.value">
            {{ opt.label }}
          </option>
        </select>

        <div class="flex items-center gap-1 border border-border bg-card p-0.5 rounded-ui text-xs">
          <button
            type="button"
            class="min-h-9 sm:min-h-7 px-2.5 sm:px-2 py-1 rounded-chip transition-colors cursor-pointer"
            :class="
              episodeFilter === 'all'
                ? 'bg-accent text-accent-fg font-medium'
                : 'text-muted hover:text-fg'
            "
            @click="episodeFilter = 'all'"
          >
            All
          </button>
          <button
            type="button"
            class="min-h-9 sm:min-h-7 px-2.5 sm:px-2 py-1 rounded-chip transition-colors cursor-pointer"
            :class="
              episodeFilter === 'missing'
                ? 'bg-accent text-accent-fg font-medium'
                : 'text-muted hover:text-fg'
            "
            @click="episodeFilter = 'missing'"
          >
            Missing
          </button>
          <button
            type="button"
            class="min-h-9 sm:min-h-7 px-2.5 sm:px-2 py-1 rounded-chip transition-colors cursor-pointer"
            :class="
              episodeFilter === 'upgrade'
                ? 'bg-accent text-accent-fg font-medium'
                : 'text-muted hover:text-fg'
            "
            @click="episodeFilter = 'upgrade'"
          >
            Upgrade
          </button>
          <button
            type="button"
            class="min-h-9 sm:min-h-7 px-2.5 sm:px-2 py-1 rounded-chip transition-colors cursor-pointer"
            :class="
              episodeFilter === 'on_disk'
                ? 'bg-accent text-accent-fg font-medium'
                : 'text-muted hover:text-fg'
            "
            @click="episodeFilter = 'on_disk'"
          >
            On Disk
          </button>
        </div>

        <button
          v-if="orderedSeasons.length > 1"
          type="button"
          class="btn btn-sm"
          @click="toggleAllSeasons"
        >
          {{ allSeasonsExpanded ? 'Collapse All' : 'Expand All' }}
        </button>
      </div>
    </div>

    <!-- Season Cards -->
    <div
      v-for="season in orderedSeasons"
      :key="String(season.id)"
      class="border border-border bg-card rounded-ui overflow-hidden"
    >
      <!-- Season Header -->
      <div
        class="flex flex-wrap items-center justify-between gap-2 bg-obi px-4 py-3 sm:px-5 sm:py-3"
        :class="{ 'border-b border-border': expandedSeasons[season.season_number] }"
      >
        <div class="flex min-w-0 flex-1 items-center gap-1.5">
          <button
            v-if="canManage && activeTarget"
            type="button"
            class="inline-flex h-10 w-10 sm:h-7 sm:w-7 shrink-0 -ml-2 sm:-ml-1 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40"
            :disabled="busyKey === `season-${season.season_number}`"
            :title="seasonStats(season).allMonitored ? 'Unmonitor season' : 'Monitor season'"
            :aria-label="
              seasonStats(season).allMonitored
                ? `Unmonitor ${seasonLabel(season)}`
                : `Monitor ${seasonLabel(season)}`
            "
            @click.stop="toggleSeasonMonitor(season)"
          >
            <Loader2
              v-if="busyKey === `season-${season.season_number}`"
              class="h-4 w-4 animate-spin"
            />
            <BookmarkCheck v-else-if="seasonStats(season).allMonitored" class="h-4 w-4 text-ok" />
            <BookmarkCheck
              v-else-if="seasonStats(season).someMonitored"
              class="h-4 w-4 text-warn"
              title="Partially monitored"
            />
            <Bookmark v-else class="h-4 w-4 opacity-50" />
          </button>

          <button
            type="button"
            class="flex min-w-0 flex-1 items-center gap-1.5 text-left text-base font-semibold text-fg hover:text-accent transition-colors cursor-pointer"
            @click="toggleSeason(season.season_number)"
          >
            <ChevronDown
              v-if="expandedSeasons[season.season_number]"
              class="h-4 w-4 shrink-0 text-muted"
            />
            <ChevronRight v-else class="h-4 w-4 shrink-0 text-muted" />
            <span class="truncate">{{ seasonLabel(season) }}</span>
            <span
              v-if="seasonYear(season)"
              class="font-mono text-xs font-normal tabular-nums text-muted shrink-0"
            >
              {{ seasonYear(season) }}
            </span>
          </button>
        </div>

        <div class="flex items-center gap-1.5 shrink-0">
          <span
            class="px-2 py-0.5 font-mono text-xs tabular-nums border border-border bg-card text-fg rounded-chip"
          >
            {{ seasonStats(season).owned }} / {{ seasonStats(season).total }} on disk
          </span>

          <button
            v-if="canManage && activeTarget"
            type="button"
            class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
            :disabled="Boolean(busyAction) || Boolean(autoSearchDisabledReason)"
            :title="autoSearchDisabledReason ?? `Auto search ${seasonLabel(season)}`"
            :aria-label="`Auto search ${seasonLabel(season)}`"
            @click.stop="
              emit('autoSearchScope', {
                targetId: String(activeTarget.summary.id),
                season: season.season_number,
              })
            "
          >
            <Zap class="h-3.5 w-3.5 text-warn" />
          </button>

          <button
            v-if="canManage && activeTarget"
            type="button"
            class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40"
            :disabled="Boolean(busyAction)"
            :title="`Interactive search ${seasonLabel(season)}`"
            :aria-label="`Interactive search ${seasonLabel(season)}`"
            @click.stop="
              emit('interactiveSearchScope', {
                targetId: String(activeTarget.summary.id),
                season: season.season_number,
                label: seasonLabel(season),
              })
            "
          >
            <Search class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <!-- Episode Rows -->
      <div
        v-if="expandedSeasons[season.season_number]"
        class="divide-y divide-border text-xs"
      >
        <div
          v-if="filteredEpisodesForSeason(season).length === 0"
          class="px-4 py-4 text-xs text-muted text-center"
        >
          {{
            season.episodes.length === 0
              ? 'No episodes listed for this season.'
              : episodeFilter === 'missing'
                ? 'No missing monitored episodes in this season.'
                : episodeFilter === 'upgrade'
                  ? 'No upgrade-wanted episodes in this season.'
                  : 'No on-disk episodes in this season.'
          }}
        </div>

        <div
          v-for="ep in filteredEpisodesForSeason(season)"
          :key="String(ep.id)"
          class="border-l-4 px-3.5 py-3 sm:px-5 sm:py-2.5 transition-colors hover:bg-obi/40"
          :class="episodeRowBorderClass(ep)"
        >
          <div class="flex flex-col gap-2.5 sm:flex-row sm:items-center sm:justify-between">
            <!-- Left: Bookmark + Code + Title + Spec Strip / Status -->
            <div class="flex min-w-0 flex-1 items-start gap-2">
              <button
                v-if="canManage && activeTarget"
                type="button"
                class="-ml-1.5 inline-flex h-9 w-9 sm:h-7 sm:w-7 shrink-0 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40"
                :disabled="busyKey === `ep-${ep.id}`"
                :aria-label="
                  episodeMonitored(ep)
                    ? `Unmonitor S${pad2(ep.season_number)}E${pad2(ep.episode_number)}`
                    : `Monitor S${pad2(ep.season_number)}E${pad2(ep.episode_number)}`
                "
                @click="toggleEpisodeMonitor(ep)"
              >
                <Loader2 v-if="busyKey === `ep-${ep.id}`" class="h-3.5 w-3.5 animate-spin" />
                <BookmarkCheck v-else-if="episodeMonitored(ep)" class="h-4 w-4 text-ok" />
                <Bookmark v-else class="h-4 w-4 opacity-40" />
              </button>

              <div class="min-w-0 flex-1 space-y-1">
                <div class="flex flex-wrap items-center gap-x-2 gap-y-1">
                  <span class="font-mono text-xs font-semibold text-muted tabular-nums shrink-0">
                    S{{ pad2(ep.season_number) }}E{{ pad2(ep.episode_number) }}
                  </span>
                  <span
                    v-if="mediaType === 'anime' && ep.absolute_number != null"
                    class="font-mono text-[11px] tabular-nums text-accent shrink-0"
                  >
                    #{{ ep.absolute_number }}
                  </span>
                  <span
                    v-if="episodeSceneBadge(ep)"
                    class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip shrink-0"
                    title="Scene numbering differs from canonical metadata numbering"
                  >
                    {{ episodeSceneBadge(ep) }}
                  </span>
                  <span class="font-semibold text-sm sm:text-xs text-fg break-words">
                    {{ ep.title || `Episode ${ep.episode_number}` }}
                  </span>
                  <span
                    v-if="episodeHasFile(ep) && episodeMonitored(ep) && !episodeCutoffMet(ep)"
                    class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip shrink-0"
                  >
                    Upgrade Wanted
                  </span>
                  <span
                    v-if="episodeQueueBadge(ep.id)"
                    class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] border rounded-chip shrink-0"
                    :class="
                      episodeQueueBadge(ep.id)?.tone === 'warn'
                        ? 'border-warn/40 bg-warn-soft text-warn'
                        : 'border-accent/40 bg-accent-soft text-accent'
                    "
                  >
                    <Clock v-if="episodeQueueBadge(ep.id)?.label === 'Delayed'" class="h-2.5 w-2.5" />
                    <Download v-else class="h-2.5 w-2.5" />
                    <span>{{ episodeQueueBadge(ep.id)?.label }}</span>
                  </span>
                  <span
                    v-if="filesForEpisode(ep.id).length > 1"
                    class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip"
                  >
                    {{ filesForEpisode(ep.id).length }} files
                  </span>
                </div>

                <!-- Owned episode spec line(s) -->
                <template v-if="filesForEpisode(ep.id).length > 0">
                  <div
                    v-for="f in filesForEpisode(ep.id)"
                    :key="String(f.id)"
                    :title="f.relative_path"
                    class="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 text-[11px] text-muted"
                  >
                    <div class="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-0.5">
                      <span v-if="fileQualityLabel(f)" class="font-semibold text-ok">
                        {{ fileQualityLabel(f) }}
                      </span>
                      <template v-if="f.hdr_format">
                        <span v-if="fileQualityLabel(f)" aria-hidden="true">·</span>
                        <span class="font-medium text-info">{{ f.hdr_format }}</span>
                      </template>
                      <template v-if="f.video_codec">
                        <span aria-hidden="true">·</span>
                        <span>{{ f.video_codec }}</span>
                      </template>
                      <template v-if="f.audio_codec">
                        <span aria-hidden="true">·</span>
                        <span>{{ f.audio_codec }}{{ f.audio_channels ? ` ${f.audio_channels}` : '' }}</span>
                      </template>
                      <span aria-hidden="true">·</span>
                      <span class="font-mono tabular-nums">{{ formatBytes(f.size_bytes) }}</span>
                      <template v-if="f.release_group">
                        <span aria-hidden="true">·</span>
                        <span class="font-mono">-{{ f.release_group }}</span>
                      </template>
                      <template v-if="f.custom_format_score != null && f.custom_format_score !== 0">
                        <span aria-hidden="true">·</span>
                        <span
                          class="font-medium tabular-nums"
                          :class="f.custom_format_score > 0 ? 'text-ok' : 'text-err'"
                        >
                          CF {{ f.custom_format_score > 0 ? `+${f.custom_format_score}` : f.custom_format_score }}
                        </span>
                      </template>
                    </div>

                    <div
                      v-if="filesForEpisode(ep.id).length > 1"
                      class="flex shrink-0 items-center gap-1"
                    >
                      <button
                        v-if="canManage && hasAnyEpisodes"
                        type="button"
                        class="inline-flex h-8 w-8 sm:h-6 sm:w-6 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer"
                        aria-label="Reassign file to episode"
                        title="Reassign file to episode"
                        @click="openMatchFile(f)"
                      >
                        <Link2 class="h-3 w-3" />
                      </button>
                      <button
                        v-if="canDelete && !readOnlyMode"
                        type="button"
                        class="inline-flex h-8 w-8 sm:h-6 sm:w-6 items-center justify-center rounded-ui text-err hover:bg-err-soft transition-colors cursor-pointer"
                        aria-label="Delete file"
                        title="Delete file"
                        @click="openDeleteFile(f)"
                      >
                        <Trash2 class="h-3 w-3" />
                      </button>
                    </div>
                  </div>
                </template>

                <!-- Unaired, Unmonitored, or Missing status sub-line -->
                <div
                  v-else-if="!episodeMonitored(ep)"
                  class="text-[11px] font-medium text-muted"
                >
                  {{ isEpisodeUpcoming(ep) ? 'Unaired · Unmonitored' : 'Unmonitored' }}
                </div>
                <div
                  v-else-if="isEpisodeUpcoming(ep)"
                  class="text-[11px] font-medium text-info"
                >
                  Unaired
                </div>
                <div v-else class="text-[11px] font-medium text-err">
                  Missing
                </div>

                <!-- Per-Episode Multi-Version Status Matrix (when > 1 version target) -->
                <div v-if="targets.length > 1" class="flex flex-wrap items-center gap-1 pt-0.5">
                  <span
                    v-for="t in targets"
                    :key="`${ep.id}-${t.summary.id}`"
                    class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg rounded-chip"
                  >
                    <span
                      class="h-1.5 w-1.5 rounded-full shrink-0"
                      :style="{
                        backgroundColor: toneColorVar(
                          episodeTone(episodeStateForTarget(String(t.summary.id), String(ep.id)), ep),
                        ),
                      }"
                    />
                    <span class="text-muted">{{ t.summary.label }}</span>
                  </span>
                </div>
              </div>
            </div>

            <!-- Right: Dedicated Air Date Pill + Action Icons -->
            <div class="flex flex-wrap sm:flex-nowrap items-center justify-between sm:justify-end gap-2 shrink-0 pl-7 sm:pl-0">
              <div
                v-if="ep.air_date"
                class="inline-flex items-center justify-between gap-2 border border-border bg-bg/80 px-2.5 py-1 text-[11px] tabular-nums rounded-ui sm:w-44"
                :title="ep.air_timestamp ? `Airs ${formatDateTime(ep.air_timestamp)}` : undefined"
              >
                <span class="inline-flex items-center gap-1.5 text-fg">
                  <Calendar class="h-3 w-3 shrink-0 text-muted" />
                  <span>{{ formatEpisodeAirDate(ep.air_date) }}</span>
                </span>
                <span
                  v-if="formatEpisodeAirRelative(ep)"
                  class="text-[10px] font-medium"
                  :class="isEpisodeUpcoming(ep) ? 'text-info' : 'text-muted'"
                >
                  {{ formatEpisodeAirRelative(ep) }}
                </span>
              </div>

              <div class="flex items-center gap-1 shrink-0">
                <button
                  v-if="canManage && activeTarget"
                  type="button"
                  class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                  :disabled="Boolean(busyAction) || Boolean(autoSearchDisabledReason)"
                  :title="autoSearchDisabledReason ?? 'Auto search episode'"
                  :aria-label="`Auto search S${pad2(ep.season_number)}E${pad2(ep.episode_number)}`"
                  @click="
                    emit('autoSearchScope', {
                      targetId: String(activeTarget.summary.id),
                      season: season.season_number,
                      episode: ep.episode_number,
                    })
                  "
                >
                  <Zap class="h-3.5 w-3.5 text-warn" />
                </button>
                <button
                  v-if="canManage && activeTarget"
                  type="button"
                  class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40"
                  :disabled="Boolean(busyAction)"
                  title="Interactive search episode"
                  :aria-label="`Interactive search S${pad2(ep.season_number)}E${pad2(ep.episode_number)}`"
                  @click="
                    emit('interactiveSearchScope', {
                      targetId: String(activeTarget.summary.id),
                      season: season.season_number,
                      episode: ep.episode_number,
                      label: `S${pad2(ep.season_number)}E${pad2(ep.episode_number)}`,
                    })
                  "
                >
                  <Search class="h-3.5 w-3.5" />
                </button>
                <button
                  v-if="filesForEpisode(ep.id).length === 1 && canManage && hasAnyEpisodes"
                  type="button"
                  class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer"
                  aria-label="Reassign file to episode"
                  title="Reassign file to episode"
                  @click="openMatchFile(filesForEpisode(ep.id)[0]!)"
                >
                  <Link2 class="h-3.5 w-3.5" />
                </button>
                <button
                  v-if="filesForEpisode(ep.id).length === 1 && canDelete && !readOnlyMode"
                  type="button"
                  class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-err hover:bg-err-soft transition-colors cursor-pointer"
                  aria-label="Delete file"
                  title="Delete file"
                  @click="openDeleteFile(filesForEpisode(ep.id)[0]!)"
                >
                  <Trash2 class="h-3.5 w-3.5" />
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>

    <!-- Match / Reassign File to Episode Modal -->
    <ArchitecturalModal
      :open="Boolean(fileToMatch)"
      title="Match File to Episode"
      :subtitle="fileToMatch?.relative_path ?? null"
      size="sm"
      @close="fileToMatch = null"
    >
      <div class="space-y-4">
        <div
          v-if="fileMatchError"
          role="alert"
          class="border border-err/40 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
        >
          {{ fileMatchError }}
        </div>

        <div class="space-y-2">
          <div class="flex items-center justify-between gap-2">
            <span class="micro-label">
              ASSIGN TO EPISODE(S)
              <span class="text-subtle">({{ matchEpisodeIds.length }} selected)</span>
            </span>
            <button
              v-if="matchEpisodeIds.length > 0"
              type="button"
              class="text-xs font-mono text-muted hover:text-fg underline"
              @click="matchEpisodeIds = []"
            >
              Unmatch (clear all)
            </button>
          </div>
          <p v-if="matchEpisodeIds.length === 0" class="text-xs text-muted font-mono">
            Saving with no episodes selected will mark this file as unmatched.
          </p>
          <div class="max-h-72 overflow-y-auto border border-border rounded-ui divide-y divide-border bg-bg">
            <div v-for="s in orderedSeasons" :key="String(s.id)">
              <div class="px-3 py-1.5 bg-obi font-mono text-[11px] font-semibold text-muted sticky top-0">
                {{ seasonLabel(s) }}
              </div>
              <div class="divide-y divide-border/50">
                <label
                  v-for="ep in s.episodes"
                  :key="String(ep.id)"
                  class="flex items-center gap-2.5 px-3 py-2 text-xs cursor-pointer hover:bg-obi/50"
                >
                  <input
                    type="checkbox"
                    class="h-4 w-4 accent-[var(--accent)]"
                    :checked="matchEpisodeIds.includes(String(ep.id))"
                    @change="toggleMatchEpisode(String(ep.id))"
                  />
                  <span class="font-mono text-muted shrink-0">
                    S{{ pad2(ep.season_number) }}E{{ pad2(ep.episode_number) }}
                  </span>
                  <span class="text-fg truncate">
                    {{ ep.title || `Episode ${ep.episode_number}` }}
                  </span>
                </label>
              </div>
            </div>
          </div>
        </div>
      </div>

      <template #footer>
        <div class="flex justify-end gap-2">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="savingFileMatch"
            @click="fileToMatch = null"
          >
            Cancel
          </button>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="savingFileMatch"
            @click="saveFileMatch"
          >
            {{ savingFileMatch ? 'Saving…' : 'Save Match' }}
          </button>
        </div>
      </template>
    </ArchitecturalModal>

    <!-- Delete File Confirmation Modal -->
    <ConfirmModal
      :open="Boolean(fileToDelete)"
      title="Delete Media File"
      :message="
        fileToDelete
          ? recycleBinPath
            ? `Move ${fileToDelete.relative_path} to the recycle bin (${recycleBinPath})?`
            : `Permanently delete ${fileToDelete.relative_path} from disk?`
          : ''
      "
      confirm-label="Delete File"
      :danger="true"
      :busy="deletingFile"
      :error="deleteFileError"
      @close="fileToDelete = null"
      @confirm="confirmDeleteFile"
    />
  </section>
</template>


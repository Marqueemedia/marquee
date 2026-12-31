<script setup lang="ts">
/**
 * Expandable TV season and episode list for Media Detail.
 *
 * Renders per-season progress, episode status/air-date badges, technical spec strips, and
 * permission-gated monitoring/search actions delegated upward via emits.
 */
import { computed, ref, watch } from 'vue';
import {
  Bookmark,
  BookmarkCheck,
  ChevronDown,
  ChevronRight,
  Loader2,
  Search,
  Zap,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import type { PendingDelayedGrabResponse, QueueEntryResponse } from '@/api/acquisition';
import {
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
import {
  MONITOR_PRESET_OPTIONS,
  episodeQueueBadge,
  isEpisodeUpcoming,
  pad2,
  seasonLabel,
  seasonYear,
} from '@/lib/episodeStatus';
import EpisodeRow from './episodes/EpisodeRow.vue';
import MatchFileEpisodesModal from './episodes/MatchFileEpisodesModal.vue';

const props = withDefaults(
  defineProps<{
    mediaType: MediaType;
    seasons: SeasonWithEpisodesResponse[];
    targets: VersionTargetDetailResponse[];
    activeTarget: VersionTargetDetailResponse | null;
    canManage: boolean;
    canDelete?: boolean;
    canGrab?: boolean;
    canRequest?: boolean;
    readOnlyMode?: boolean;
    recycleBinPath?: string | null;
    busyAction?: string | null;
    queueEntries?: QueueEntryResponse[];
    delayedGrabs?: PendingDelayedGrabResponse[];
  }>(),
  {
    canDelete: false,
    canGrab: false,
    canRequest: false,
    readOnlyMode: false,
    recycleBinPath: null,
    busyAction: null,
    queueEntries: () => [],
    delayedGrabs: () => [],
  },
);

const emit = defineEmits<{
  changed: [];
  autoSearchScope: [scope: { targetId: string; season?: number; episode?: number }];
  interactiveSearchScope: [scope: { targetId: string; season?: number; episode?: number; label: string }];
  requestSeason: [seasonNumber: number];
  subtitlesFile: [file: MediaFileResponse];
}>();

const autoSearchDisabledReason = computed(() => {
  if (!props.canGrab) return 'Requires queue.manage permission';
  if (!props.activeTarget?.summary.quality_profile_id) {
    return 'Assign a quality profile to use Auto Search';
  }
  return undefined;
});

const expandedSeasons = ref<Record<number, boolean>>({});
const initializedForItem = ref(false);
const episodeFilter = ref<'all' | 'missing' | 'upgrade' | 'on_disk'>('all');
const busyKeys = ref<Set<string>>(new Set());
const monitorError = ref('');

function setKeyBusy(key: string, busy: boolean): void {
  const next = new Set(busyKeys.value);
  if (busy) next.add(key);
  else next.delete(key);
  busyKeys.value = next;
}

const fileToMatch = ref<MediaFileResponse | null>(null);
const fileToDelete = ref<MediaFileResponse | null>(null);
const deletingFile = ref(false);
const deleteFileError = ref<string | null>(null);

const orderedSeasons = computed(() => {
  return [...props.seasons].sort((a, b) => {
    if (a.season_number === 0 && b.season_number !== 0) return 1;
    if (b.season_number === 0 && a.season_number !== 0) return -1;
    return b.season_number - a.season_number;
  });
});

const hasAnyEpisodes = computed(() => props.seasons.some((s) => s.episodes.length > 0));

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

const activeTargetId = computed(() =>
  props.activeTarget ? String(props.activeTarget.summary.id) : null,
);

function episodeStateForTarget(targetId: string, episodeId: string): TargetEpisodeResponse | null {
  return targetEpisodeMap.value.get(targetId)?.get(episodeId) ?? null;
}

function activeEpisodeState(ep: EpisodeResponse): TargetEpisodeResponse | null {
  return activeTargetId.value ? episodeStateForTarget(activeTargetId.value, String(ep.id)) : null;
}

function filesForEpisode(episodeId: string | number): MediaFileResponse[] {
  return activeFilesByEpisode.value.get(String(episodeId)) ?? [];
}

function episodeHasFile(ep: EpisodeResponse): boolean {
  if (filesForEpisode(ep.id).length > 0) return true;
  return activeEpisodeState(ep)?.has_file ?? false;
}

function episodeMonitored(ep: EpisodeResponse): boolean {
  return activeEpisodeState(ep)?.monitored ?? false;
}

function episodeCutoffMet(ep: EpisodeResponse): boolean {
  return activeEpisodeState(ep)?.cutoff_met ?? false;
}

function seasonStats(season: SeasonWithEpisodesResponse) {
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
    next[s.season_number] = false;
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
    if (targetChanged) {
      fileToMatch.value = null;
      fileToDelete.value = null;
    }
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
  setKeyBusy('preset', true);
  monitorError.value = '';
  try {
    await applyMonitorPreset(String(props.activeTarget.summary.id), { preset });
    emit('changed');
  } catch (err) {
    monitorError.value =
      err instanceof ApiClientError ? err.message : 'Failed to apply monitor preset.';
  } finally {
    setKeyBusy('preset', false);
  }
}

async function toggleSeasonMonitor(season: SeasonWithEpisodesResponse): Promise<void> {
  if (!props.activeTarget || !props.canManage) return;
  const stats = seasonStats(season);
  const key = `season-${season.season_number}`;
  setKeyBusy(key, true);
  monitorError.value = '';
  try {
    await setSeasonMonitoring(String(props.activeTarget.summary.id), season.season_number, {
      monitored: !stats.allMonitored,
    });
    emit('changed');
  } catch (err) {
    monitorError.value = err instanceof Error ? err.message : 'Failed to update season monitoring.';
  } finally {
    setKeyBusy(key, false);
  }
}

async function toggleEpisodeMonitor(ep: EpisodeResponse): Promise<void> {
  if (!props.activeTarget || !props.canManage) return;
  const activeId = String(props.activeTarget.summary.id);
  const current = episodeStateForTarget(activeId, String(ep.id));
  const key = `ep-${ep.id}`;
  setKeyBusy(key, true);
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
    setKeyBusy(key, false);
  }
}

function openMatchFile(file: MediaFileResponse): void {
  if (!props.canManage) return;
  fileToMatch.value = file;
}

defineExpose({ openMatchFile });

function openDeleteFile(file: MediaFileResponse): void {
  if (!props.canDelete || props.readOnlyMode) return;
  deleteFileError.value = null;
  fileToDelete.value = file;
}

async function confirmDeleteFile(): Promise<void> {
  if (!fileToDelete.value || !props.canDelete || props.readOnlyMode) return;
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

    <!-- Section Header: Title + Monitor Preset + Expand All, with Filter Strip cleanly below -->
    <div class="space-y-2">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <h2 class="micro-label">SEASONS &amp; EPISODES</h2>

        <div class="flex items-center gap-1.5">
          <select
            v-if="canManage && activeTarget"
            :value="activeTarget.summary.monitor_preset || 'all'"
            :disabled="busyKeys.has('preset')"
            class="field h-8 w-auto max-w-full px-2 py-0 text-base sm:text-xs"
            title="Monitor preset"
            aria-label="Monitor preset"
            @change="handlePresetChange(($event.target as HTMLSelectElement).value as MonitorPreset)"
          >
            <option v-for="opt in MONITOR_PRESET_OPTIONS" :key="opt.value" :value="opt.value">
              {{ opt.label }}
            </option>
          </select>

          <button
            v-if="orderedSeasons.length > 1"
            type="button"
            class="inline-flex h-8 items-center rounded-ui border border-border bg-card px-2.5 text-xs font-medium text-muted hover:text-fg hover:border-border-strong transition-colors cursor-pointer whitespace-nowrap"
            @click="toggleAllSeasons"
          >
            {{ allSeasonsExpanded ? 'Collapse All' : 'Expand All' }}
          </button>
        </div>
      </div>

      <div class="inline-flex items-center gap-0.5 border border-border bg-card p-0.5 rounded-ui text-xs">
        <button
          v-for="tab in (
            [
              { value: 'all', label: 'All' },
              { value: 'missing', label: 'Missing' },
              { value: 'upgrade', label: 'Upgrade' },
              { value: 'on_disk', label: 'On Disk' },
            ] as const
          )"
          :key="tab.value"
          type="button"
          :aria-pressed="episodeFilter === tab.value"
          class="min-h-8 sm:min-h-7 px-2.5 py-1 rounded-chip transition-colors cursor-pointer"
          :class="
            episodeFilter === tab.value
              ? 'bg-accent text-accent-fg font-medium'
              : 'text-muted hover:text-fg'
          "
          @click="episodeFilter = tab.value"
        >
          {{ tab.label }}
        </button>
      </div>
    </div>

    <!-- Season Cards -->
    <div
      v-for="season in orderedSeasons"
      :key="String(season.id)"
      class="border border-border bg-card rounded-ui overflow-hidden"
    >
      <div
        class="flex items-center justify-between gap-2 bg-obi/70 px-3.5 py-2.5 sm:px-4 sm:py-3"
        :class="{ 'border-b border-border': expandedSeasons[season.season_number] }"
      >
        <div class="flex min-w-0 flex-1 items-center gap-1.5">
          <button
            type="button"
            :aria-expanded="Boolean(expandedSeasons[season.season_number])"
            class="flex min-w-0 flex-1 items-center gap-1.5 py-1 text-left text-sm sm:text-base font-semibold text-fg hover:text-accent transition-colors cursor-pointer"
            @click="toggleSeason(season.season_number)"
          >
            <ChevronDown
              v-if="expandedSeasons[season.season_number]"
              class="h-4 w-4 shrink-0 text-muted"
            />
            <ChevronRight v-else class="h-4 w-4 shrink-0 text-muted" />
            <span class="whitespace-nowrap truncate">{{ seasonLabel(season) }}</span>
            <span
              v-if="seasonYear(season)"
              class="font-mono text-xs font-normal tabular-nums text-muted shrink-0"
            >
              {{ seasonYear(season) }}
            </span>
          </button>
        </div>

        <div class="flex items-center gap-1 sm:gap-1.5 shrink-0">
          <span
            class="px-2 py-0.5 font-mono text-[11px] sm:text-xs tabular-nums border border-border bg-bg rounded-full whitespace-nowrap"
            :class="
              seasonStats(season).total > 0 && seasonStats(season).owned === seasonStats(season).total
                ? 'text-ok'
                : 'text-fg'
            "
          >
            {{ seasonStats(season).owned }}/{{ seasonStats(season).total }}<span class="hidden sm:inline">{{ canManage ? ' on disk' : ' available' }}</span>
          </span>

          <button
            v-if="canManage && activeTarget"
            type="button"
            class="inline-flex h-8 w-8 sm:h-7 sm:w-7 shrink-0 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40"
            :disabled="busyKeys.has(`season-${season.season_number}`)"
            :title="seasonStats(season).allMonitored ? 'Unmonitor season' : 'Monitor season'"
            :aria-label="
              seasonStats(season).allMonitored
                ? `Unmonitor ${seasonLabel(season)}`
                : `Monitor ${seasonLabel(season)}`
            "
            @click.stop="toggleSeasonMonitor(season)"
          >
            <Loader2
              v-if="busyKeys.has(`season-${season.season_number}`)"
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
            v-if="canRequest && !canManage && seasonStats(season).owned < seasonStats(season).total"
            type="button"
            class="inline-flex h-7 items-center gap-1 rounded-md bg-accent px-2.5 text-[11px] font-medium text-accent-fg hover:opacity-90 transition-opacity cursor-pointer"
            @click.stop="emit('requestSeason', season.season_number)"
          >
            Request Season
          </button>

          <button
            v-if="canManage && activeTarget"
            type="button"
            class="inline-flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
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
            class="inline-flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40"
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

        <EpisodeRow
          v-for="ep in filteredEpisodesForSeason(season)"
          :key="String(ep.id)"
          :episode="ep"
          :season-number="season.season_number"
          :media-type="mediaType"
          :targets="targets"
          :active-target="activeTarget"
          :active-state="activeEpisodeState(ep)"
          :files="filesForEpisode(ep.id)"
          :queue-badge="episodeQueueBadge(ep.id, activeTargetId, queueEntries, delayedGrabs)"
          :target-episode-map="targetEpisodeMap"
          :can-manage="canManage"
          :can-delete="canDelete"
          :read-only-mode="readOnlyMode"
          :has-any-episodes="hasAnyEpisodes"
          :busy-monitor="busyKeys.has(`ep-${ep.id}`)"
          :busy-action="busyAction"
          :auto-search-disabled-reason="autoSearchDisabledReason"
          @toggle-monitor="toggleEpisodeMonitor(ep)"
          @auto-search="
            activeTarget &&
              emit('autoSearchScope', {
                targetId: String(activeTarget.summary.id),
                season: season.season_number,
                episode: ep.episode_number,
              })
          "
          @interactive-search="
            activeTarget &&
              emit('interactiveSearchScope', {
                targetId: String(activeTarget.summary.id),
                season: season.season_number,
                episode: ep.episode_number,
                label: `S${pad2(ep.season_number)}E${pad2(ep.episode_number)}`,
              })
          "
          @match-file="openMatchFile($event)"
          @subtitles-file="emit('subtitlesFile', $event)"
          @delete-file="openDeleteFile($event)"
        />
      </div>
    </div>

    <MatchFileEpisodesModal
      :file="fileToMatch"
      :ordered-seasons="orderedSeasons"
      :can-manage="canManage"
      @close="fileToMatch = null"
      @saved="emit('changed')"
    />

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

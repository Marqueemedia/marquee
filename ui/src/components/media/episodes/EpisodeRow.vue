<script setup lang="ts">
/**
 * Single episode row displaying air date, status, file info, and search/monitor actions.
 */
import { computed } from 'vue';
import {
  Bookmark,
  BookmarkCheck,
  Calendar,
  Captions,
  Clock,
  Download,
  Link2,
  Loader2,
  Search,
  Trash2,
  Zap,
} from 'lucide-vue-next';
import { toneColorVar } from '@/components/primitives/types';
import type { EpisodeResponse, MediaFileResponse, MediaType } from '@/api/media';
import type { TargetEpisodeResponse, VersionTargetDetailResponse } from '@/api/targets';
import { formatBytes, formatDateTime } from '@/lib/format';
import {
  episodeRowBorderClass,
  episodeSceneBadge,
  episodeTone,
  fileQualityLabel,
  formatEpisodeAirDate,
  formatEpisodeAirRelative,
  isEpisodeUpcoming,
  pad2,
} from '@/lib/episodeStatus';

const props = defineProps<{
  episode: EpisodeResponse;
  seasonNumber: number;
  mediaType: MediaType;
  targets: VersionTargetDetailResponse[];
  activeTarget: VersionTargetDetailResponse | null;
  activeState: TargetEpisodeResponse | null;
  files: MediaFileResponse[];
  queueBadge: { label: string; tone: 'accent' | 'warn' } | null;
  targetEpisodeMap: Map<string, Map<string, TargetEpisodeResponse>>;
  canManage: boolean;
  canDelete: boolean;
  readOnlyMode: boolean;
  hasAnyEpisodes: boolean;
  busyMonitor: boolean;
  busyAction: string | null;
  autoSearchDisabledReason?: string;
}>();

const emit = defineEmits<{
  toggleMonitor: [];
  autoSearch: [];
  interactiveSearch: [];
  matchFile: [file: MediaFileResponse];
  subtitlesFile: [file: MediaFileResponse];
  deleteFile: [file: MediaFileResponse];
}>();

const hasFile = computed(() => props.files.length > 0 || (props.activeState?.has_file ?? false));
const monitored = computed(() => props.activeState?.monitored ?? false);
const cutoffMet = computed(() => props.activeState?.cutoff_met ?? false);
const upcoming = computed(() => isEpisodeUpcoming(props.episode));
const sceneBadge = computed(() => episodeSceneBadge(props.episode));
const airRelative = computed(() => formatEpisodeAirRelative(props.episode));
const borderClass = computed(() =>
  episodeRowBorderClass(props.activeState, hasFile.value, props.episode),
);

function stateForTarget(targetId: string): TargetEpisodeResponse | null {
  return props.targetEpisodeMap.get(targetId)?.get(String(props.episode.id)) ?? null;
}
</script>

<template>
  <div
    class="border-l-4 px-3.5 py-3 sm:px-5 sm:py-2.5 transition-colors hover:bg-obi/40"
    :class="borderClass"
  >
    <div class="flex flex-col gap-2.5 sm:flex-row sm:items-center sm:justify-between">
      <!-- Left: Bookmark + Code + Title + Spec Strip / Status -->
      <div class="flex min-w-0 flex-1 items-start gap-2">
        <button
          v-if="canManage && activeTarget"
          type="button"
          class="-ml-1.5 inline-flex h-9 w-9 sm:h-7 sm:w-7 shrink-0 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40"
          :disabled="busyMonitor"
          :aria-label="
            monitored
              ? `Unmonitor S${pad2(episode.season_number)}E${pad2(episode.episode_number)}`
              : `Monitor S${pad2(episode.season_number)}E${pad2(episode.episode_number)}`
          "
          @click="emit('toggleMonitor')"
        >
          <Loader2 v-if="busyMonitor" class="h-3.5 w-3.5 animate-spin" />
          <BookmarkCheck v-else-if="monitored" class="h-4 w-4 text-ok" />
          <Bookmark v-else class="h-4 w-4 opacity-40" />
        </button>

        <div class="min-w-0 flex-1 space-y-1">
          <div class="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span class="font-mono text-xs font-semibold text-muted tabular-nums shrink-0">
              S{{ pad2(episode.season_number) }}E{{ pad2(episode.episode_number) }}
            </span>
            <span
              v-if="mediaType === 'anime' && episode.absolute_number != null"
              class="font-mono text-[11px] tabular-nums text-accent shrink-0"
            >
              #{{ episode.absolute_number }}
            </span>
            <span
              v-if="sceneBadge"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip shrink-0"
              title="Scene numbering differs from canonical metadata numbering"
            >
              {{ sceneBadge }}
            </span>
            <span class="font-semibold text-sm sm:text-xs text-fg break-words">
              {{ episode.title || `Episode ${episode.episode_number}` }}
            </span>
            <span
              v-if="hasFile && monitored && !cutoffMet"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip shrink-0"
            >
              Upgrade Wanted
            </span>
            <span
              v-if="queueBadge"
              class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] border rounded-chip shrink-0"
              :class="
                queueBadge.tone === 'warn'
                  ? 'border-warn/40 bg-warn-soft text-warn'
                  : 'border-accent/40 bg-accent-soft text-accent'
              "
            >
              <Clock v-if="queueBadge.label === 'Delayed'" class="h-2.5 w-2.5" />
              <Download v-else class="h-2.5 w-2.5" />
              <span>{{ queueBadge.label }}</span>
            </span>
            <span
              v-if="files.length > 1"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip"
            >
              {{ files.length }} files
            </span>
          </div>

          <!-- Owned episode spec line(s) -->
          <template v-if="files.length > 0">
            <div
              v-for="f in files"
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
                v-if="files.length > 1"
                class="flex shrink-0 items-center gap-1"
              >
                <button
                  v-if="canManage"
                  type="button"
                  data-episode-subtitles-btn
                  class="inline-flex h-8 w-8 sm:h-6 sm:w-6 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer"
                  aria-label="Manage subtitles"
                  title="Manage subtitles"
                  @click="emit('subtitlesFile', f)"
                >
                  <Captions class="h-3 w-3" />
                </button>
                <button
                  v-if="canManage && hasAnyEpisodes"
                  type="button"
                  class="inline-flex h-8 w-8 sm:h-6 sm:w-6 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer"
                  aria-label="Reassign file to episode"
                  title="Reassign file to episode"
                  @click="emit('matchFile', f)"
                >
                  <Link2 class="h-3 w-3" />
                </button>
                <button
                  v-if="canDelete && !readOnlyMode"
                  type="button"
                  class="inline-flex h-8 w-8 sm:h-6 sm:w-6 items-center justify-center rounded-ui text-err hover:bg-err-soft transition-colors cursor-pointer"
                  aria-label="Delete file"
                  title="Delete file"
                  @click="emit('deleteFile', f)"
                >
                  <Trash2 class="h-3 w-3" />
                </button>
              </div>
            </div>
          </template>

          <div v-else-if="!monitored" class="text-[11px] font-medium text-muted">
            {{ upcoming ? 'Unaired · Unmonitored' : 'Unmonitored' }}
          </div>
          <div v-else-if="upcoming" class="text-[11px] font-medium text-info">
            Unaired
          </div>
          <div v-else class="text-[11px] font-medium text-err">
            Missing
          </div>

          <!-- Per-Episode Multi-Version Status Matrix -->
          <div v-if="targets.length > 1" class="flex flex-wrap items-center gap-1 pt-0.5">
            <span
              v-for="t in targets"
              :key="`${episode.id}-${t.summary.id}`"
              class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg rounded-chip"
            >
              <span
                class="h-1.5 w-1.5 rounded-full shrink-0"
                :style="{
                  backgroundColor: toneColorVar(
                    episodeTone(stateForTarget(String(t.summary.id)), episode),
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
          v-if="episode.air_date"
          class="inline-flex items-center justify-between gap-2 border border-border bg-bg/80 px-2.5 py-1 text-[11px] tabular-nums rounded-ui sm:w-44"
          :title="episode.air_timestamp ? `Airs ${formatDateTime(episode.air_timestamp)}` : undefined"
        >
          <span class="inline-flex items-center gap-1.5 text-fg">
            <Calendar class="h-3 w-3 shrink-0 text-muted" />
            <span>{{ formatEpisodeAirDate(episode.air_date) }}</span>
          </span>
          <span
            v-if="airRelative"
            class="text-[10px] font-medium"
            :class="upcoming ? 'text-info' : 'text-muted'"
          >
            {{ airRelative }}
          </span>
        </div>

        <div class="flex items-center gap-1 shrink-0">
          <button
            v-if="canManage && activeTarget"
            type="button"
            class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
            :disabled="Boolean(busyAction) || Boolean(autoSearchDisabledReason)"
            :title="autoSearchDisabledReason ?? 'Auto search episode'"
            :aria-label="`Auto search S${pad2(episode.season_number)}E${pad2(episode.episode_number)}`"
            @click="emit('autoSearch')"
          >
            <Zap class="h-3.5 w-3.5 text-warn" />
          </button>
          <button
            v-if="canManage && activeTarget"
            type="button"
            class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer disabled:opacity-40"
            :disabled="Boolean(busyAction)"
            title="Interactive search episode"
            :aria-label="`Interactive search S${pad2(episode.season_number)}E${pad2(episode.episode_number)}`"
            @click="emit('interactiveSearch')"
          >
            <Search class="h-3.5 w-3.5" />
          </button>
          <button
            v-if="files.length === 1 && canManage"
            type="button"
            data-episode-subtitles-btn
            class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer"
            aria-label="Manage subtitles"
            title="Manage subtitles"
            @click="emit('subtitlesFile', files[0]!)"
          >
            <Captions class="h-3.5 w-3.5" />
          </button>
          <button
            v-if="files.length === 1 && canManage && hasAnyEpisodes"
            type="button"
            class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-muted hover:bg-chip hover:text-fg transition-colors cursor-pointer"
            aria-label="Reassign file to episode"
            title="Reassign file to episode"
            @click="emit('matchFile', files[0]!)"
          >
            <Link2 class="h-3.5 w-3.5" />
          </button>
          <button
            v-if="files.length === 1 && canDelete && !readOnlyMode"
            type="button"
            class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-ui text-err hover:bg-err-soft transition-colors cursor-pointer"
            aria-label="Delete file"
            title="Delete file"
            @click="emit('deleteFile', files[0]!)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

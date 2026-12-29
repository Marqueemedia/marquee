<script setup lang="ts">
/**
 * Operator dashboard widgets for active queue, upcoming releases, and health notices.
 */
import { computed, ref } from 'vue';
import { RouterLink } from 'vue-router';
import { AlertTriangle, ArrowRight, CheckCircle2, Loader2, Play } from 'lucide-vue-next';
import type { QueueEntryResponse } from '@/api/acquisition';
import type { DashboardResponse, WantedItemResponse } from '@/api/dashboard';
import type { LibraryResponse } from '@/api/libraries';
import {
  runSchedule,
  type DiskSpaceResponse,
  type JobScheduleResponse,
  type SystemHealthIssue,
} from '@/api/system';
import type { DashboardWidgetId } from '@/stores/dashboard';
import { errorMessage } from '@/lib/api';
import { episodeCode, formatBytes, formatDuration, formatRelative, formatShortDate, formatSpeed } from '@/lib/format';

const props = defineProps<{
  widgetId: DashboardWidgetId;
  dashboard: DashboardResponse | null;
  queue: QueueEntryResponse[];
  missingItems: WantedItemResponse[];
  missingTotal?: number | null;
  cutoffItems: WantedItemResponse[];
  cutoffTotal?: number | null;
  libraries: LibraryResponse[];
  diskSpaces: DiskSpaceResponse[];
  healthIssues: SystemHealthIssue[];
  schedules: JobScheduleResponse[];
  canManageSystem: boolean;
}>();

const emit = defineEmits<{
  refresh: [];
}>();

const triageTab = ref<'missing' | 'upgrades'>('missing');
const runningTask = ref<string | null>(null);
const scheduleError = ref('');

const activeQueueItems = computed(() =>
  props.queue
    .filter((e) => {
      const st = e.tracked_download?.state;
      return st !== 'imported' && st !== 'imported_seeding' && st !== 'removed';
    })
    .slice(0, 6),
);

function eventToneClass(type: string): string {
  if (type === 'imported' || type === 'upgraded') return 'text-ok';
  if (type === 'failed' || type === 'deleted') return 'text-err';
  return 'text-accent';
}

async function triggerSchedule(taskKey: string): Promise<void> {
  if (!props.canManageSystem || runningTask.value) return;
  runningTask.value = taskKey;
  scheduleError.value = '';
  try {
    await runSchedule(taskKey);
    emit('refresh');
  } catch (err) {
    scheduleError.value = errorMessage(err, `Failed to start "${taskKey}".`);
  } finally {
    runningTask.value = null;
  }
}
</script>

<template>
  <!-- Overnight Activity -->
  <div v-if="widgetId === 'overnight'" class="space-y-2">
    <div
      v-if="!dashboard || dashboard.recent_activity.length === 0"
      class="py-6 text-center text-xs text-muted font-mono"
    >
      No recent acquisition activity.
    </div>
    <ul v-else class="divide-y divide-border border border-border rounded-ui bg-bg">
      <li
        v-for="ev in dashboard.recent_activity.slice(0, 8)"
        :key="String(ev.id)"
        class="px-3 py-2 flex items-center justify-between gap-2 text-xs min-w-0"
      >
        <div class="min-w-0 flex-1 space-y-0.5">
          <div class="flex items-center gap-1.5 min-w-0">
            <span class="font-mono text-[10px] uppercase font-semibold shrink-0" :class="eventToneClass(ev.event_type)">
              {{ ev.event_type }}
            </span>
            <RouterLink
              v-if="ev.media_item_id"
              :to="`/media/${ev.media_item_id}`"
              class="text-fg hover:text-accent truncate font-medium"
            >
              {{ ev.title || 'Media item' }}
            </RouterLink>
            <span v-else class="text-fg truncate font-medium">{{ ev.title || 'Activity' }}</span>
          </div>
          <div v-if="ev.quality_tier" class="font-mono text-[10px] text-muted truncate">
            {{ ev.quality_tier }}
          </div>
        </div>
        <span class="font-mono text-[10px] tabular-nums text-subtle shrink-0">
          {{ formatRelative(ev.created_at) }}
        </span>
      </li>
    </ul>
  </div>

  <!-- Upcoming Releases (14d) -->
  <div v-else-if="widgetId === 'upcoming'" class="space-y-2">
    <div
      v-if="!dashboard || dashboard.upcoming.length === 0"
      class="py-6 text-center text-xs text-muted font-mono"
    >
      No monitored releases in the next 14 days.
    </div>
    <ul v-else class="divide-y divide-border border border-border rounded-ui bg-bg">
      <li
        v-for="(item, idx) in dashboard.upcoming.slice(0, 8)"
        :key="`${item.media_item_id}-${item.episode_id ?? idx}`"
        class="px-3 py-2 flex items-center justify-between gap-2 text-xs min-w-0"
      >
        <div class="min-w-0 flex-1">
          <RouterLink
            :to="`/media/${item.media_item_id}`"
            class="text-fg hover:text-accent font-medium truncate block"
          >
            {{ item.title }}
          </RouterLink>
          <div class="font-mono text-[10px] text-muted truncate">
            <template v-if="item.season_number != null && item.episode_number != null">
              {{ episodeCode(item.season_number, item.episode_number) }}
              <span v-if="item.episode_title"> · {{ item.episode_title }}</span>
            </template>
            <template v-else>{{ item.event_kind }}</template>
          </div>
        </div>
        <span class="px-1.5 py-0.5 font-mono text-[10px] tabular-nums border border-border bg-card text-fg rounded-chip shrink-0">
          {{ formatShortDate(item.date) }}
        </span>
      </li>
    </ul>
  </div>

  <!-- Needs Attention (Triage) -->
  <div v-else-if="widgetId === 'triage'" class="space-y-2.5">
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="px-2 py-1 text-xs font-mono border rounded-ui cursor-pointer"
        :class="triageTab === 'missing' ? 'border-border-strong bg-obi text-fg font-semibold' : 'border-border bg-bg text-muted'"
        @click="triageTab = 'missing'"
      >
        Missing ({{ missingTotal ?? ((dashboard?.missing_monitored_movies ?? 0) + (dashboard?.missing_monitored_episodes ?? 0)) }})
      </button>
      <button
        type="button"
        class="px-2 py-1 text-xs font-mono border rounded-ui cursor-pointer"
        :class="triageTab === 'upgrades' ? 'border-border-strong bg-obi text-fg font-semibold' : 'border-border bg-bg text-muted'"
        @click="triageTab = 'upgrades'"
      >
        Upgrades ({{ cutoffTotal ?? (dashboard?.cutoff_unmet_targets ?? 0) }})
      </button>
    </div>

    <div
      v-if="(triageTab === 'missing' ? missingItems : cutoffItems).length === 0"
      class="py-5 text-center text-xs text-ok font-mono"
    >
      All caught up!
    </div>
    <ul v-else class="divide-y divide-border border border-border rounded-ui bg-bg">
      <li
        v-for="(item, idx) in (triageTab === 'missing' ? missingItems : cutoffItems).slice(0, 6)"
        :key="`${item.version_target_id}-${item.episode_id ?? idx}`"
        class="px-3 py-2 flex items-center justify-between gap-2 text-xs min-w-0"
      >
        <div class="min-w-0 flex-1">
          <div class="text-fg font-medium truncate">{{ item.title }}</div>
          <div class="font-mono text-[10px] text-muted truncate">
            <template v-if="item.season_number != null && item.episode_number != null">
              {{ episodeCode(item.season_number, item.episode_number) }}
              <span v-if="item.episode_title"> · {{ item.episode_title }}</span>
            </template>
            <template v-else>{{ item.best_resolution || item.media_type.toUpperCase() }}</template>
          </div>
        </div>
        <RouterLink
          :to="`/media/${item.media_item_id}?target=${item.version_target_id}`"
          class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline shrink-0"
        >
          <span>Inspect</span>
          <ArrowRight class="h-3 w-3" />
        </RouterLink>
      </li>
    </ul>
  </div>

  <!-- Storage & Libraries -->
  <div v-else-if="widgetId === 'storage'" class="space-y-3">
    <div v-if="diskSpaces.length > 0" class="space-y-2.5">
      <div v-for="disk in diskSpaces" :key="disk.path" class="space-y-1">
        <div class="flex items-center justify-between gap-2 font-mono text-xs min-w-0">
          <span class="text-fg truncate">{{ disk.label || disk.path }}</span>
          <span class="tabular-nums text-muted shrink-0">
            {{ formatBytes(disk.free_bytes) }} free / {{ formatBytes(disk.total_bytes) }}
          </span>
        </div>
        <div class="h-1.5 w-full bg-chip rounded-[1px] overflow-hidden">
          <div
            class="h-full bg-accent"
            :style="{
              width: `${disk.total_bytes > 0 ? Math.min(100, Math.round((disk.used_bytes / disk.total_bytes) * 100)) : 0}%`,
            }"
          />
        </div>
      </div>
    </div>

    <div v-if="libraries.length > 0" class="pt-2 border-t border-border space-y-1.5">
      <div class="micro-label text-[10px]">LIBRARIES ({{ libraries.length }})</div>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
        <RouterLink
          v-for="lib in libraries"
          :key="String(lib.id)"
          :to="`/library/${lib.id}`"
          class="flex items-center justify-between gap-2 px-2.5 py-1.5 border border-border bg-bg hover:bg-obi rounded-ui text-xs min-w-0"
        >
          <span class="text-fg truncate">{{ lib.name }}</span>
          <span class="font-mono text-[10px] uppercase text-muted shrink-0">{{ lib.media_type }}</span>
        </RouterLink>
      </div>
    </div>
  </div>

  <!-- Active Downloads & Queue -->
  <div v-else-if="widgetId === 'queue'" class="space-y-2">
    <div v-if="activeQueueItems.length === 0" class="py-6 text-center text-xs text-muted font-mono">
      Download queue is empty.
    </div>
    <div v-else class="space-y-2">
      <div
        v-for="entry in activeQueueItems"
        :key="`${entry.item.client_id}-${entry.item.external_id}`"
        class="border border-border bg-bg rounded-ui p-2.5 space-y-1.5 min-w-0"
      >
        <div class="flex items-start justify-between gap-2 min-w-0">
          <span class="font-mono text-xs text-fg break-all leading-snug">
            {{ entry.item.title }}
          </span>
          <span class="font-mono text-[11px] tabular-nums text-fg shrink-0">
            {{ Math.round(entry.item.progress_pct) }}%
          </span>
        </div>
        <div class="h-1 w-full bg-chip rounded-[1px] overflow-hidden">
          <div
            class="h-full bg-accent transition-all"
            :style="{ width: `${Math.min(100, Math.max(0, entry.item.progress_pct))}%` }"
          />
        </div>
        <div class="flex flex-wrap items-center justify-between gap-2 font-mono text-[10px] text-muted tabular-nums">
          <span>{{ entry.item.client_name }} · {{ entry.item.status }}</span>
          <span>
            {{ formatSpeed(entry.item.download_speed_bps) }}
            <template v-if="entry.item.eta_seconds != null"> · ETA {{ formatDuration(entry.item.eta_seconds) }}</template>
          </span>
        </div>
      </div>
    </div>
  </div>

  <!-- Services & Health -->
  <div v-else-if="widgetId === 'services'" class="space-y-2">
    <div
      v-if="healthIssues.length === 0"
      class="flex items-center gap-2 border border-ok/30 bg-ok-soft text-ok px-3 py-2.5 rounded-ui text-xs font-mono"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>All subsystems report healthy status.</span>
    </div>
    <ul v-else class="divide-y divide-border border border-border rounded-ui bg-bg">
      <li
        v-for="issue in healthIssues.slice(0, 6)"
        :key="issue.id"
        class="px-3 py-2 flex items-start justify-between gap-2 text-xs min-w-0"
      >
        <div class="flex items-start gap-2 min-w-0">
          <AlertTriangle
            class="h-3.5 w-3.5 shrink-0 mt-0.5"
            :class="issue.severity === 'error' ? 'text-err' : 'text-warn'"
          />
          <div class="min-w-0">
            <div class="text-fg break-words">{{ issue.message }}</div>
            <div v-if="issue.source" class="font-mono text-[10px] text-muted">{{ issue.source }}</div>
          </div>
        </div>
        <RouterLink
          v-if="issue.action_url"
          :to="issue.action_url"
          class="font-mono text-[11px] text-accent hover:underline shrink-0"
        >
          Fix →
        </RouterLink>
      </li>
    </ul>
  </div>

  <!-- Background Tasks -->
  <div v-else-if="widgetId === 'activity'" class="space-y-2">
    <div
      v-if="scheduleError"
      role="alert"
      class="border border-err/40 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
    >
      {{ scheduleError }}
    </div>
    <div v-if="schedules.length === 0" class="py-6 text-center text-xs text-muted font-mono">
      No scheduled tasks available.
    </div>
    <ul v-else class="divide-y divide-border border border-border rounded-ui bg-bg">
      <li
        v-for="task in schedules.slice(0, 8)"
        :key="task.task_key"
        class="px-3 py-2 flex items-center justify-between gap-2 text-xs min-w-0"
      >
        <div class="min-w-0 flex-1">
          <div class="font-mono text-xs text-fg truncate">{{ task.task_key }}</div>
          <div class="font-mono text-[10px] text-muted tabular-nums">
            Every {{ formatDuration(task.interval_secs) }}
            <template v-if="task.last_run_at"> · Last {{ formatRelative(task.last_run_at) }}</template>
          </div>
        </div>
        <button
          v-if="canManageSystem"
          type="button"
          class="btn btn-sm shrink-0"
          :disabled="runningTask === task.task_key"
          @click="triggerSchedule(task.task_key)"
        >
          <Loader2 v-if="runningTask === task.task_key" class="h-3 w-3 animate-spin" />
          <Play v-else class="h-3 w-3" />
          <span>Run</span>
        </button>
      </li>
    </ul>
  </div>
</template>

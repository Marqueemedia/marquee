<script setup lang="ts">
/**
 * Top-line KPI summary strip rendered on the operator dashboard.
 */
import { computed } from 'vue';
import { RouterLink } from 'vue-router';
import type { DashboardResponse } from '@/api/dashboard';
import type { DiskSpaceResponse, SystemHealthIssue } from '@/api/system';
import { formatBytes, formatNumber, formatSpeed } from '@/lib/format';

const props = withDefaults(
  defineProps<{
    dashboard: DashboardResponse | null;
    queueSpeedBps: number;
    diskSpaces: DiskSpaceResponse[];
    healthIssues: SystemHealthIssue[];
    canViewQueue?: boolean;
    canManageSystem?: boolean;
  }>(),
  {
    canViewQueue: true,
    canManageSystem: false,
  },
);

const storageSummary = computed(() => {
  const total = props.diskSpaces.reduce((a, d) => a + d.total_bytes, 0);
  const used = props.diskSpaces.reduce((a, d) => a + d.used_bytes, 0);
  const free = props.diskSpaces.reduce((a, d) => a + d.free_bytes, 0);
  const pct = total > 0 ? Math.min(100, Math.round((used / total) * 100)) : 0;
  return { total, used, free, pct };
});

const healthCounts = computed(() => {
  let errors = 0;
  let warnings = 0;
  for (const issue of props.healthIssues) {
    if (issue.severity === 'error') errors += 1;
    else warnings += 1;
  }
  return { errors, warnings };
});
</script>

<template>
  <div class="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-5 divide-y sm:divide-y-0 sm:divide-x divide-border overflow-hidden rounded-xl border border-border bg-card shadow-xs">
    <!-- Movies -->
    <div class="p-3 space-y-1 min-w-0">
      <div class="micro-label">MOVIES</div>
      <div class="font-mono text-lg font-semibold tabular-nums text-fg">
        {{ formatNumber(dashboard?.total_movies ?? 0) }}
      </div>
      <div class="font-mono text-[11px] tabular-nums text-muted">
        <span :class="(dashboard?.missing_monitored_movies ?? 0) > 0 ? 'text-warn' : 'text-ok'">
          {{ formatNumber(dashboard?.missing_monitored_movies ?? 0) }} missing
        </span>
      </div>
    </div>

    <!-- TV & Anime -->
    <div class="p-3 space-y-1 min-w-0">
      <div class="micro-label">TV &amp; ANIME</div>
      <div class="font-mono text-lg font-semibold tabular-nums text-fg">
        {{ formatNumber((dashboard?.total_series ?? 0) + (dashboard?.total_anime ?? 0)) }}
      </div>
      <div class="font-mono text-[11px] tabular-nums text-muted">
        <span :class="(dashboard?.missing_monitored_episodes ?? 0) > 0 ? 'text-warn' : 'text-ok'">
          {{ formatNumber(dashboard?.missing_monitored_episodes ?? 0) }} eps missing
        </span>
      </div>
    </div>

    <!-- Active Queue -->
    <component
      :is="canViewQueue ? RouterLink : 'div'"
      :to="canViewQueue ? '/queue' : undefined"
      class="p-3 space-y-1 min-w-0 block"
      :class="canViewQueue ? 'hover:bg-obi/50 transition-colors' : ''"
    >
      <div class="micro-label">ACTIVE QUEUE</div>
      <div class="font-mono text-lg font-semibold tabular-nums text-fg">
        {{ formatNumber(dashboard?.active_downloads ?? 0) }}
      </div>
      <div class="font-mono text-[11px] tabular-nums text-muted">
        {{ queueSpeedBps > 0 ? formatSpeed(queueSpeedBps) : 'Idle' }}
      </div>
    </component>

    <!-- Storage -->
    <div class="p-3 space-y-1 min-w-0">
      <div class="micro-label">STORAGE</div>
      <div class="font-mono text-lg font-semibold tabular-nums text-fg">
        {{ formatBytes(dashboard?.total_size_bytes ?? 0) }}
      </div>
      <div v-if="storageSummary.total > 0" class="space-y-1">
        <div class="h-1.5 w-full bg-chip rounded-full overflow-hidden">
          <div
            class="h-full bg-accent transition-all"
            :style="{ width: `${storageSummary.pct}%` }"
          />
        </div>
        <div class="font-mono text-[10px] tabular-nums text-muted">
          {{ formatBytes(storageSummary.free) }} free
        </div>
      </div>
      <div v-else class="font-mono text-[11px] tabular-nums text-muted">
        {{ formatNumber(dashboard?.total_files ?? 0) }} files
      </div>
    </div>

    <!-- Health -->
    <component
      :is="canManageSystem ? RouterLink : 'div'"
      :to="canManageSystem ? '/settings/system' : undefined"
      class="p-3 space-y-1 min-w-0 col-span-2 sm:col-span-1 block"
      :class="canManageSystem ? 'hover:bg-obi/50 transition-colors' : ''"
    >
      <div class="micro-label">HEALTH</div>
      <div
        class="font-mono text-lg font-semibold tabular-nums"
        :class="
          healthCounts.errors > 0
            ? 'text-err'
            : healthCounts.warnings > 0
              ? 'text-warn'
              : 'text-ok'
        "
      >
        {{
          healthCounts.errors > 0
            ? `${healthCounts.errors} err`
            : healthCounts.warnings > 0
              ? `${healthCounts.warnings} warn`
              : 'Healthy'
        }}
      </div>
      <div class="font-mono text-[11px] tabular-nums text-muted">
        {{ healthCounts.errors }} errors · {{ healthCounts.warnings }} warnings
      </div>
    </component>
  </div>
</template>

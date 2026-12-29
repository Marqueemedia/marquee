<script setup lang="ts">
/**
 * Topbar background-jobs popover displaying active and recent jobs from `useJobsStore`.
 *
 * Uses `onClickOutside` and `Escape` dismissal and links to System Tasks for full job management.
 */
import { computed, nextTick, ref } from 'vue';
import { RouterLink } from 'vue-router';
import { onClickOutside } from '@vueuse/core';
import {
  Activity,
  AlertCircle,
  CheckCircle2,
  Loader2,
  Trash2,
} from 'lucide-vue-next';
import { useOverlayStack } from '@/composables/useOverlayStack';
import { useAuthStore } from '@/stores/auth';
import { formatJobKind, useJobsStore, type TrackedJob } from '@/stores/jobs';

const auth = useAuthStore();
const jobs = useJobsStore();

const open = ref(false);
const menuRef = ref<HTMLElement | null>(null);
const triggerRef = ref<HTMLButtonElement | null>(null);

const runningCount = computed(() => jobs.runningJobs.length);
const failedCount = computed(() => jobs.recentFinishedJobs.filter((j) => j.state === 'failed').length);
const canViewSystem = computed(() => auth.hasPermission('system.settings'));

const buttonLabel = computed(() => {
  if (runningCount.value > 0) {
    return `${runningCount.value} ${runningCount.value === 1 ? 'job' : 'jobs'} running`;
  }
  if (failedCount.value > 0) {
    return `${failedCount.value} failed`;
  }
  if (jobs.recentFinishedJobs.length > 0) {
    return `${jobs.recentFinishedJobs.length} recent`;
  }
  return 'Idle';
});

function progressPercent(job: TrackedJob): number {
  if (job.total > 0) {
    return Math.max(4, Math.min(100, Math.round((job.current / job.total) * 100)));
  }
  return 35;
}

function relativeTime(ts: number): string {
  const diffSec = Math.max(0, Math.round((Date.now() - ts) / 1000));
  if (diffSec < 10) return 'just now';
  if (diffSec < 60) return `${diffSec}s ago`;
  const mins = Math.round(diffSec / 60);
  return `${mins}m ago`;
}

onClickOutside(menuRef, () => {
  open.value = false;
});

useOverlayStack(open, {
  lockScroll: false,
  onEscape: () => {
    open.value = false;
    void nextTick(() => triggerRef.value?.focus());
  },
});
</script>

<template>
  <div ref="menuRef" class="relative shrink-0" data-topbar-jobs>
    <button
      ref="triggerRef"
      type="button"
      data-topbar-jobs-trigger
      class="relative flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center border rounded-md shadow-xs cursor-pointer transition-colors"
      :class="
        runningCount > 0
          ? 'border-accent/40 bg-accent-soft text-accent hover:border-accent'
          : failedCount > 0
            ? 'border-err/40 bg-err-soft text-err hover:border-err'
            : 'border-border bg-card text-muted hover:bg-obi hover:text-fg'
      "
      aria-haspopup="dialog"
      :aria-expanded="open"
      :aria-label="`Background jobs: ${buttonLabel}`"
      :title="`Background jobs: ${buttonLabel}`"
      @click="open = !open"
    >
      <Loader2 v-if="runningCount > 0" class="h-4 w-4 animate-spin shrink-0" />
      <AlertCircle v-else-if="failedCount > 0" class="h-4 w-4 shrink-0" />
      <Activity v-else class="h-4 w-4 shrink-0" />
      <span
        v-if="runningCount > 0"
        class="pointer-events-none absolute -top-1 -right-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-accent px-1 font-mono text-[10px] font-semibold leading-none text-accent-fg tabular-nums"
      >
        {{ runningCount }}
      </span>
      <span
        v-else-if="failedCount > 0"
        class="pointer-events-none absolute -top-1 -right-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-err px-1 font-mono text-[10px] font-semibold leading-none text-white tabular-nums"
      >
        {{ failedCount }}
      </span>
    </button>

    <Transition name="popover">
      <div
        v-if="open"
        data-topbar-jobs-popover
        role="dialog"
        aria-label="Background jobs"
        class="absolute right-0 z-40 mt-2 w-80 sm:w-96 max-w-[calc(100vw-1.5rem)] rounded-xl border border-border bg-card shadow-xl overflow-hidden"
      >
        <div class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2.5">
          <div class="flex items-center gap-2 min-w-0">
            <span class="micro-label">BACKGROUND JOBS</span>
            <span
              v-if="runningCount > 0"
              class="rounded-full bg-accent-soft px-1.5 py-0.5 font-mono text-[10px] font-semibold text-accent tabular-nums"
            >
              {{ runningCount }} active
            </span>
          </div>
          <button
            v-if="jobs.recentFinishedJobs.length > 0"
            type="button"
            class="inline-flex items-center gap-1 font-mono text-[11px] text-muted hover:text-fg cursor-pointer"
            @click="jobs.clearFinished()"
          >
            <Trash2 class="h-3 w-3" />
            <span>Clear</span>
          </button>
        </div>

        <div v-if="jobs.allJobs.length === 0" class="px-3.5 py-5 text-center text-xs text-muted">
          No recent background jobs.
        </div>

        <div v-else class="max-h-80 overflow-y-auto divide-y divide-border">
          <div
            v-for="job in jobs.allJobs"
            :key="job.jobId"
            class="px-3.5 py-2.5 space-y-1.5"
          >
            <div class="flex items-start justify-between gap-2">
              <div class="flex items-center gap-2 min-w-0">
                <Loader2
                  v-if="job.state === 'running'"
                  class="h-3.5 w-3.5 animate-spin text-accent shrink-0"
                />
                <CheckCircle2
                  v-else-if="job.state === 'completed'"
                  class="h-3.5 w-3.5 text-ok shrink-0"
                />
                <AlertCircle
                  v-else
                  class="h-3.5 w-3.5 text-err shrink-0"
                />
                <span class="text-xs font-semibold text-fg truncate">
                  {{ formatJobKind(job.kind) }}
                </span>
              </div>
              <span class="font-mono text-[10px] text-muted tabular-nums shrink-0">
                <template v-if="job.state === 'running' && job.total > 0">
                  {{ job.current }} / {{ job.total }}
                </template>
                <template v-else-if="job.state === 'running'">
                  Running
                </template>
                <template v-else>
                  {{ relativeTime(job.updatedAt) }}
                </template>
              </span>
            </div>

            <p
              v-if="job.state === 'failed' && job.error"
              class="text-[11px] text-err break-words leading-snug"
            >
              {{ job.error }}
            </p>
            <p
              v-else-if="job.message"
              class="text-[11px] text-muted truncate"
            >
              {{ job.message }}
            </p>

            <div
              v-if="job.state === 'running'"
              class="progress-track"
            >
              <div
                class="progress-fill"
                :style="{ width: `${progressPercent(job)}%` }"
              />
            </div>
          </div>
        </div>

        <div
          v-if="canViewSystem"
          class="flex items-center justify-between border-t border-border bg-bg px-3.5 py-2 text-[11px]"
        >
          <span class="text-muted font-mono">Live SSE telemetry</span>
          <RouterLink
            to="/settings/system"
            class="font-mono font-semibold text-accent hover:underline"
            @click="open = false"
          >
            Job History →
          </RouterLink>
        </div>
      </div>
    </Transition>
  </div>
</template>

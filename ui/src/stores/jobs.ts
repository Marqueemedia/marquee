/**
 * Pinia store for live background job telemetry and toast notifications.
 *
 * Subscribes to SSE `job.*` events from `useShellStore`, hydrates active jobs via `listJobs`,
 * and tracks bounded job progress for scan strips and async `202 Accepted` operations while
 * suppressing completion toasts for frequent scheduled housekeeping jobs.
 */
import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import type { SseEventMap } from '@/api/events';
import { listJobs } from '@/api/system';
import { isApiClientError } from '@/lib/api';
import { useAuthStore } from './auth';
import { useShellStore } from './shell';
import { useToastStore } from './toasts';

export type TrackedJobState = 'running' | 'completed' | 'failed';

export interface TrackedJob {
  jobId: string;
  kind: string;
  libraryId: string | null;
  current: number;
  total: number;
  message: string | null;
  state: TrackedJobState;
  error: string | null;
  updatedAt: number;
}

const MAX_TRACKED_JOBS = 100;
const FINISHED_RETENTION_MS = 5 * 60_000;
const STALE_RUNNING_MS = 60 * 60_000;

/** Job kinds that represent library scans (see marquee-core JOB_LIBRARY_* constants). */
export function isScanJobKind(kind: string): boolean {
  return kind.includes('scan') || kind.includes('rescan');
}

const JOB_KIND_LABELS: Record<string, string> = {
  library_scan: 'Library Scan',
  library_scan_all: 'Scan All Libraries',
  media_rescan: 'Media Rescan',
  metadata_refresh: 'Metadata Refresh',
  metadata_refresh_all: 'Refresh All Metadata',
  organize_apply: 'Organize & Rename',
  target_move: 'Move Version',
  backup_create: 'Database Backup',
  watchlist_sync: 'Watchlist Sync',
  plex_watchlist_sync: 'Plex Watchlist Sync',
  mdblist_watchlist_sync: 'MDBList Watchlist Sync',
  trakt_watchlist_sync: 'Trakt Watchlist Sync',
  import_list_sync: 'Import List Sync',
  import_list_sync_all: 'Import Lists Sweep',
  subtitle_post_import: 'Subtitle Search',
  subtitle_backlog_sweep: 'Subtitle Backlog Sweep',
  subtitle_sync_timing: 'Subtitle Timing Sync',
  subtitle_inventory_backfill: 'Subtitle Inventory Backfill',
};

export function formatJobKind(kind: string): string {
  if (JOB_KIND_LABELS[kind]) return JOB_KIND_LABELS[kind];
  return kind
    .replace(/[._-]+/g, ' ')
    .trim()
    .replace(/\b\w/g, (c) => c.toUpperCase());
}

/**
 * Interactive/manual job kinds that should raise a "completed" toast when they finish.
 * All other scheduled background/housekeeping jobs (RSS sync, CDH, delayed grabs, health checks,
 * metadata/watchlist/import-list/ratings sweeps, pruning, etc.) stay quiet on completion and
 * remain visible in the Topbar Jobs menu and System → Jobs.
 */
const INTERACTIVE_COMPLETION_JOB_KINDS = new Set<string>([
  'library_scan',
  'library_scan_all',
  'media_rescan',
  'organize_apply',
  'target_move',
  'backup_create',
  'bulk_search',
  'subtitle_sync_timing',
  'subtitle_inventory_backfill',
]);

export function isQuietCompletionJobKind(kind: string): boolean {
  return !INTERACTIVE_COMPLETION_JOB_KINDS.has(kind);
}

/**
 * Live job telemetry fed by SSE `job.*` events. Used for inline scan progress
 * strips (Library command bar, Dashboard) and for tracking `202 Accepted`
 * async jobs (organize/apply, scans, backups) to completion.
 */
export const useJobsStore = defineStore('jobs', () => {
  const jobs = ref<Record<string, TrackedJob>>({});
  let wired = false;

  function prune(): void {
    const now = Date.now();
    const finishedCutoff = now - FINISHED_RETENTION_MS;
    const runningCutoff = now - STALE_RUNNING_MS;
    const kept = Object.values(jobs.value).filter((job) => {
      if (job.state === 'running') return job.updatedAt >= runningCutoff;
      return job.updatedAt >= finishedCutoff;
    });

    if (kept.length > MAX_TRACKED_JOBS) {
      // Preserve running jobs first, then newest finished jobs.
      kept.sort((a, b) => {
        if (a.state === 'running' && b.state !== 'running') return -1;
        if (a.state !== 'running' && b.state === 'running') return 1;
        return b.updatedAt - a.updatedAt;
      });
      kept.length = MAX_TRACKED_JOBS;
    }

    const next: Record<string, TrackedJob> = {};
    for (const job of kept) {
      next[job.jobId] = job;
    }
    jobs.value = next;
  }

  function upsert(jobId: string, patch: Partial<TrackedJob> & { kind: string }): void {
    const prev = jobs.value[jobId];
    jobs.value = {
      ...jobs.value,
      [jobId]: {
        jobId,
        libraryId: prev?.libraryId ?? null,
        current: prev?.current ?? 0,
        total: prev?.total ?? 0,
        message: prev?.message ?? null,
        state: prev?.state ?? 'running',
        error: prev?.error ?? null,
        ...patch,
        updatedAt: Date.now(),
      },
    };
    if (Object.keys(jobs.value).length > MAX_TRACKED_JOBS) {
      prune();
    }
  }

  /** Registers SSE listeners once (idempotent). */
  function wire(): void {
    if (wired) return;
    wired = true;
    const shell = useShellStore();
    shell.onEvent('job.started', (e: SseEventMap['job.started']) => {
      upsert(e.job_id, { kind: e.kind, libraryId: e.library_id, state: 'running' });
    });
    shell.onEvent('job.progress', (e: SseEventMap['job.progress']) => {
      upsert(e.job_id, {
        kind: e.kind,
        current: e.current,
        total: e.total,
        message: e.message,
        state: 'running',
      });
    });
    shell.onEvent('job.completed', (e: SseEventMap['job.completed']) => {
      const wasRunning = jobs.value[e.job_id]?.state === 'running';
      upsert(e.job_id, { kind: e.kind, state: 'completed' });
      prune();
      if (wasRunning && !isQuietCompletionJobKind(e.kind)) {
        useToastStore().success(`${formatJobKind(e.kind)} completed`);
      }
    });
    shell.onEvent('job.failed', (e: SseEventMap['job.failed']) => {
      const wasRunning = jobs.value[e.job_id]?.state === 'running';
      upsert(e.job_id, { kind: e.kind, state: 'failed', error: e.error });
      prune();
      if (wasRunning) {
        const auth = useAuthStore();
        const isInteractive = !isQuietCompletionJobKind(e.kind);
        const canSeeBackgroundFailures =
          !auth.isRequesterMode && (!auth.principal || auth.hasPermission('system.settings'));
        if (isInteractive || canSeeBackgroundFailures) {
          useToastStore().error(`${formatJobKind(e.kind)} failed`, e.error || undefined);
        }
      }
    });
    shell.onEvent('system.resync', () => {
      void hydrateRunning();
    });
  }

  /** Hydrate currently running & queued jobs from the server (e.g. after page reload or SSE reconnect). */
  async function hydrateRunning(): Promise<void> {
    const auth = useAuthStore();
    if (!auth.isAuthenticated || auth.demoPreview || !auth.hasPermission('system.settings')) {
      return;
    }
    try {
      const [runningPage, queuedPage] = await Promise.all([
        listJobs({ state: 'running', page_size: 50 }),
        listJobs({ state: 'queued', page_size: 50 }),
      ]);
      const serverActiveIds = new Set<string>();
      for (const j of [...runningPage.items, ...queuedPage.items]) {
        const id = String(j.id);
        serverActiveIds.add(id);
        const payload = (j.payload ?? {}) as Record<string, unknown>;
        const libId = payload.library_id != null ? String(payload.library_id) : null;
        upsert(id, {
          kind: j.kind,
          libraryId: libId,
          current: j.progress_current ?? 0,
          total: j.progress_total ?? 0,
          message: j.progress_message ?? (j.state === 'queued' ? 'Queued…' : null),
          state: 'running',
        });
      }
      // Reconcile any locally-tracked 'running' jobs that are neither running nor queued on the server.
      let reconciled = false;
      const next = { ...jobs.value };
      for (const [id, job] of Object.entries(next)) {
        if (job.state === 'running' && !serverActiveIds.has(id)) {
          next[id] = { ...job, state: 'completed', updatedAt: Date.now() };
          reconciled = true;
        }
      }
      if (reconciled) {
        jobs.value = next;
        prune();
      }
    } catch (err) {
      if (isApiClientError(err, 403)) {
        return;
      }
      // Best-effort hydration; SSE will still stream live updates.
    }
  }

  /** Seed a job returned by a `202 Accepted` response so UIs can show it immediately. */
  function track(jobId: string, kind: string, libraryId: string | null = null): void {
    if (!jobs.value[jobId]) upsert(jobId, { kind, libraryId, state: 'running' });
  }

  function get(jobId: string | null | undefined): TrackedJob | null {
    if (!jobId) return null;
    return jobs.value[jobId] ?? null;
  }

  const runningJobs = computed(() =>
    Object.values(jobs.value)
      .filter((j) => j.state === 'running')
      .sort((a, b) => b.updatedAt - a.updatedAt),
  );

  const recentFinishedJobs = computed(() =>
    Object.values(jobs.value)
      .filter((j) => j.state !== 'running')
      .sort((a, b) => b.updatedAt - a.updatedAt),
  );

  const allJobs = computed(() => [...runningJobs.value, ...recentFinishedJobs.value]);

  const activeScans = computed(() =>
    runningJobs.value.filter((j) => isScanJobKind(j.kind)),
  );

  function activeScanForLibrary(libraryId: string | null | undefined): TrackedJob | null {
    if (!libraryId) return null;
    return activeScans.value.find((j) => j.libraryId === String(libraryId)) ?? null;
  }

  function clearFinished(): void {
    const next: Record<string, TrackedJob> = {};
    for (const [id, job] of Object.entries(jobs.value)) {
      if (job.state === 'running') next[id] = job;
    }
    jobs.value = next;
  }

  function reset(): void {
    jobs.value = {};
  }

  return {
    jobs,
    wire,
    hydrateRunning,
    track,
    get,
    runningJobs,
    recentFinishedJobs,
    allJobs,
    activeScans,
    activeScanForLibrary,
    clearFinished,
    reset,
  };
});

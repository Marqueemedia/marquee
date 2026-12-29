/**
 * System: health, status, diagnostics, filesystem browser, backups, logs, jobs, schedules.
 * Also exposes the shell-telemetry helpers consumed by `stores/shell.ts`.
 */
import { apiUrl, isApiClientError } from '@/lib/api';
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type HealthResponse = Schema<'HealthResponse'>;
export type DatabaseHealth = Schema<'DatabaseHealth'>;
export type DbEngine = Schema<'DbEngine'>;
export type HealthCheckResponse = Schema<'HealthCheckResponse'>;
export type HealthSeverityDto = Schema<'HealthSeverityDto'>;
export type SystemStatusResponse = Schema<'SystemStatusResponse'>;
export type SystemDiagnosticsResponse = Schema<'SystemDiagnosticsResponse'>;
export type ChangelogEntryDto = Schema<'ChangelogEntryDto'>;
export type ChangelogResponse = Schema<'ChangelogResponse'>;
export type UpdateCheckResponse = Schema<'UpdateCheckResponse'>;
export type UpdateBranchResponse = Schema<'UpdateBranchResponse'>;
export type DiskSpaceResponse = Schema<'DiskSpaceResponse'>;
export type FsBrowseResponse = Schema<'FsBrowseResponse'>;
export type FsEntryResponse = Schema<'FsEntryResponse'>;
export type BackupEntryResponse = Schema<'BackupEntryResponse'>;
export type BackupKindDto = Schema<'BackupKindDto'>;
export type CreateBackupBody = Schema<'CreateBackupBody'>;
export type BackupRestoreResponse = Schema<'BackupRestoreResponse'>;
export type RestoreBackupUploadBody = Schema<'RestoreBackupUploadBody'>;
export type StagedDbRestoreResponse = Schema<'StagedDbRestoreResponse'>;
export type LogFileResponse = Schema<'LogFileResponse'>;
export type LogTailResponse = Schema<'LogTailResponse'>;
export type ArtworkCacheStatsResponse = Schema<'ArtworkCacheStatsResponse'>;
export type ArtworkCacheClearResponse = Schema<'ArtworkCacheClearResponse'>;
export type JobResponse = Schema<'JobResponse'>;
export type JobPage = Schema<'Paginated_JobResponse'>;
export type JobState = Schema<'JobState'>;
export type JobScheduleResponse = Schema<'JobScheduleResponse'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;
type QueueEntryResponse = Schema<'QueueEntryResponse'>;

export type FsBrowseQuery = NonNullable<QueryParams<Operation<'/api/v1/system/fs/browse', 'get'>>>;
export type UpdateCheckQuery = NonNullable<QueryParams<Operation<'/api/v1/system/update-check', 'get'>>>;
export type LogTailQuery = NonNullable<QueryParams<Operation<'/api/v1/logs/tail', 'get'>>>;
export type JobListQuery = NonNullable<QueryParams<Operation<'/api/v1/jobs', 'get'>>>;

// ── Health & status ──────────────────────────────────────────────────────

/** Unauthenticated liveness/DB probe. */
export function getHealth(signal?: AbortSignal): Promise<HealthResponse> {
  return api.get('/api/v1/health', { signal });
}

export function getSystemStatus(): Promise<SystemStatusResponse> {
  return api.get('/api/v1/system/status');
}

/** Raw health-check results (`source` is a check name such as `IndexerCheck`). */
export function getSystemHealth(signal?: AbortSignal): Promise<HealthCheckResponse[]> {
  return api.get('/api/v1/system/health', { signal });
}

export function getDiskSpace(): Promise<DiskSpaceResponse[]> {
  return api.get('/api/v1/system/diskspace');
}

export function getDiagnostics(): Promise<SystemDiagnosticsResponse> {
  return api.get('/api/v1/system/diagnostics');
}

/** Embedded structured release changelog (`new`, `improved`, `fixed`). */
export function getChangelog(signal?: AbortSignal): Promise<ChangelogResponse> {
  return api.get('/api/v1/system/changelog', { signal });
}

/** Checks GitHub for a newer commit/version on the configured (or overridden) branch. */
export function getUpdateCheck(query?: UpdateCheckQuery, signal?: AbortSignal): Promise<UpdateCheckResponse> {
  return api.get('/api/v1/system/update-check', { query, signal });
}

/** Persists the GitHub branch tracked for System Health update checks. */
export function saveUpdateBranch(branch: string): Promise<UpdateBranchResponse> {
  return api.put('/api/v1/system/update-branch', { body: { branch } });
}

/** Server-side directory picker (root folders, import paths, backup dir…). */
export function browseFilesystem(query?: FsBrowseQuery, signal?: AbortSignal): Promise<FsBrowseResponse> {
  return api.get('/api/v1/system/fs/browse', { query, signal });
}

// ── Backups ──────────────────────────────────────────────────────────────

export function listBackups(): Promise<BackupEntryResponse[]> {
  return api.get('/api/v1/system/backups');
}

/** Enqueues a backup. 202 → `{ job_id }`. */
export function createBackup(body?: CreateBackupBody | null): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/system/backups', { body: body ?? null });
}

/** Restores a backup by filename (requires a restart to take full effect). */
export function restoreBackup(filename: string): Promise<BackupRestoreResponse> {
  return api.post('/api/v1/system/backups/{filename}/restore', { path: { filename }, timeoutMs: 120_000 });
}

/** Restores a backup from uploaded JSON file contents. */
export function restoreBackupUpload(body: RestoreBackupUploadBody): Promise<BackupRestoreResponse> {
  return api.post('/api/v1/system/backups/restore-upload', { body, timeoutMs: 120_000 });
}

/** Direct download URL for a backup JSON or SQLite snapshot file (respects PUBLIC_URL subpath). */
export function backupDownloadUrl(filename: string): string {
  return apiUrl(`/api/v1/system/backups/${encodeURIComponent(filename)}/download`);
}

export async function deleteBackup(filename: string): Promise<void> {
  await api.delete('/api/v1/system/backups/{filename}', { path: { filename } });
}

/** Returns the currently staged SQLite database restore awaiting restart, if any. */
export function getStagedDbRestore(): Promise<StagedDbRestoreResponse | null> {
  return api.get('/api/v1/system/backups/staged-db-restore');
}

/** Validates and stages a `.sqlite` database snapshot for swap on next restart. */
export function stageDbRestore(filename: string): Promise<StagedDbRestoreResponse> {
  return api.post('/api/v1/system/backups/{filename}/stage-db-restore', {
    path: { filename },
    timeoutMs: 120_000,
  });
}

/** Cancels a pending staged SQLite database restore. */
export async function cancelStagedDbRestore(): Promise<void> {
  await api.delete('/api/v1/system/backups/staged-db-restore');
}

// ── Logs ─────────────────────────────────────────────────────────────────

export function listLogFiles(): Promise<LogFileResponse[]> {
  return api.get('/api/v1/logs/files');
}

export function tailLogs(query?: LogTailQuery, signal?: AbortSignal): Promise<LogTailResponse> {
  return api.get('/api/v1/logs/tail', { query, signal });
}

/** Direct download URL for a full secret-redacted log file (respects PUBLIC_URL subpath). */
export function logFileDownloadUrl(filename: string): string {
  return apiUrl(`/api/v1/logs/files/${encodeURIComponent(filename)}/download`);
}

// ── Jobs & schedules ─────────────────────────────────────────────────────

export function listJobs(query?: JobListQuery, signal?: AbortSignal): Promise<JobPage> {
  return api.get('/api/v1/jobs', { query, signal });
}

export function getJob(id: string, signal?: AbortSignal): Promise<JobResponse> {
  return api.get('/api/v1/jobs/{id}', { path: { id }, signal });
}

/** Requests cooperative cancellation of a queued/running job. */
export function cancelJob(id: string): Promise<JobResponse> {
  return api.post('/api/v1/jobs/{id}/cancel', { path: { id } });
}

export function listSchedules(): Promise<JobScheduleResponse[]> {
  return api.get('/api/v1/schedules');
}

/** Runs a scheduled task now. 202 → `{ job_id }`. */
export function runSchedule(taskKey: string): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/schedules/{task_key}/run', { path: { task_key: taskKey } });
}

// ── Shell telemetry helpers ──────────────────────────────────────────────

export interface SystemHealthIssue {
  id: string;
  severity: 'error' | 'warning';
  message: string;
  source?: string;
  action_url?: string | null;
}

export interface QueueTelemetrySummary {
  active_count: number;
  downloading_count: number;
  failed_count: number;
}

/**
 * Maps a backend health-check `source` (see `marquee-core/src/system/mod.rs`:
 * `RootFolderCheck`, `DownloadClientCheck`, `IndexerCheck`, `MediaServerCheck`,
 * `OutboxCheck`, `MetadataCheck`, `MediaInfoCheck`, `StorageTopologyCheck`)
 * to the settings page that fixes it.
 */
export function healthSourceToSettingsRoute(source: string): string {
  const s = source.toLowerCase();
  if (s.includes('indexer')) return '/settings/indexers';
  if (s.includes('downloadclient') || s.includes('download') || s.includes('storagetopology')) {
    return '/settings/downloads';
  }
  if (s.includes('mediaserver')) return '/settings/media-servers';
  if (s.includes('notification') || s.includes('outbox')) return '/settings/notifications';
  if (s.includes('metadata') || s.includes('tmdb') || s.includes('tvdb') || s.includes('anime')) {
    return '/settings/metadata';
  }
  if (s.includes('rootfolder') || s.includes('library')) return '/settings/libraries';
  if (s.includes('auth') || s.includes('oidc')) return '/settings/auth';
  if (s.includes('mediainfo') || s.includes('ffprobe')) return '/settings/media-management';
  if (s.includes('disk') || s.includes('storage') || s.includes('backup')) return '/settings/system';
  return '/settings/system';
}

export async function getSystemHealthIssues(): Promise<{
  issues: SystemHealthIssue[];
  supported: boolean;
}> {
  try {
    const checks = await getSystemHealth();
    const issues: SystemHealthIssue[] = [];
    checks.forEach((check, idx) => {
      if (check.severity !== 'error' && check.severity !== 'warning') return;
      issues.push({
        id: `${check.source}:${idx}:${check.message}`,
        severity: check.severity,
        message: check.message,
        source: check.source,
        action_url: healthSourceToSettingsRoute(check.source),
      });
    });
    return { issues, supported: true };
  } catch (err) {
    if (isApiClientError(err, 403) || isApiClientError(err, 404) || isApiClientError(err, 405)) {
      return { issues: [], supported: false };
    }
    return { issues: [], supported: true };
  }
}

const ACTIVE_DOWNLOAD_STATES = new Set<string>(['submitting', 'queued', 'downloading', 'relocating', 'importing']);
const FAILED_DOWNLOAD_STATES = new Set<string>(['failed', 'needs_manual_import']);
const FINISHED_DOWNLOAD_STATES = new Set<string>(['imported', 'imported_seeding', 'removed']);

function summarizeQueue(entries: QueueEntryResponse[]): QueueTelemetrySummary {
  let active = 0;
  let downloading = 0;
  let failed = 0;
  for (const entry of entries) {
    const tracked = entry.tracked_download?.state;
    const clientStatus = entry.item.status;
    if (tracked && FINISHED_DOWNLOAD_STATES.has(tracked)) continue;
    active += 1;
    if ((tracked && FAILED_DOWNLOAD_STATES.has(tracked)) || (!tracked && clientStatus === 'failed')) {
      failed += 1;
    } else if (
      (tracked && ACTIVE_DOWNLOAD_STATES.has(tracked)) ||
      (!tracked && clientStatus === 'downloading')
    ) {
      downloading += 1;
    }
  }
  return { active_count: active, downloading_count: downloading, failed_count: failed };
}

/** Sidebar queue badge: counts derived client-side from `/downloads/queue`. */
export async function getQueueSummary(): Promise<{
  summary: QueueTelemetrySummary;
  supported: boolean;
}> {
  try {
    const entries = await api.get('/api/v1/downloads/queue');
    return { summary: summarizeQueue(entries), supported: true };
  } catch (err) {
    const empty = { active_count: 0, downloading_count: 0, failed_count: 0 };
    // Transient failures keep polling; only unsupported/forbidden disables it.
    if (isApiClientError(err, 404) || isApiClientError(err, 405) || isApiClientError(err, 403)) {
      return { summary: empty, supported: false };
    }
    return { summary: empty, supported: true };
  }
}

/** Sidebar unmatched badge: counts unmatched scanned titles and unlinked episode files. */
export async function getUnmatchedCount(): Promise<{ count: number; supported: boolean }> {
  try {
    const res = await api.get('/api/v1/library/unmatched/count');
    return { count: res.total_count, supported: true };
  } catch (err) {
    if (isApiClientError(err, 404) || isApiClientError(err, 405) || isApiClientError(err, 403)) {
      return { count: 0, supported: false };
    }
    return { count: 0, supported: true };
  }
}

// ── Local Artwork Cache (MediaCover) ─────────────────────────────────────

export function getArtworkCacheStats(): Promise<ArtworkCacheStatsResponse> {
  return api.get('/api/v1/system/artwork/stats');
}

/** Enqueues `artwork_sync` background job. 202 → `{ job_id }`. */
export function triggerArtworkSync(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/system/artwork/sync');
}

/** Clears local `media_cover/` files and queues re-sync (interactive Admin session only). */
export function clearArtworkCache(): Promise<ArtworkCacheClearResponse> {
  return api.delete('/api/v1/system/artwork/cache');
}

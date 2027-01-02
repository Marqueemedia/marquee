/**
 * Typed OpenAPI client for pluggable streaming activity monitors (Tracearr and Tautulli)
 * and normalized `/api/v1/activity/*` endpoints.
 *
 * Admin monitor CRUD requires `system.settings`; live reads require `queue.view`;
 * stream termination and violations require `queue.manage`.
 */
import { apiUrl } from '@/lib/api';
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type ActivityMonitorType = Schema<'ActivityMonitorType'>;
export type ActivityMonitorCapabilities = Schema<'ActivityMonitorCapabilities'>;
export type ActivityMonitorResponse = Schema<'ActivityMonitorResponse'>;
export type SaveActivityMonitorBody = Schema<'SaveActivityMonitorBody'>;
export type MonitorConnectionTestResult = Schema<'MonitorConnectionTestResult'>;
export type ActivityMonitorStatusItem = Schema<'ActivityMonitorStatusItemDto'>;
export type ActivityStatusResponse = Schema<'ActivityStatusDto'>;
export type ActivitySummaryResponse = Schema<'ActivitySummaryDto'>;
export type MonitorStreamEntry = Schema<'MonitorStreamEntryDto'>;
export type MonitorServerEntry = Schema<'MonitorServerEntryDto'>;
export type MonitorLiveError = Schema<'MonitorLiveErrorDto'>;
export type StreamsSummary = Schema<'StreamsSummary'>;
export type AggregatedStreamsResponse = Schema<'AggregatedStreamsDto'>;
export type TerminateStreamBody = Schema<'TerminateStreamBody'>;
export type TerminateStreamResult = Schema<'TerminateStreamResult'>;
export type ActivityHistoryResponse = Schema<'PlaybackHistoryResponse'>;
export type ActivityStatsResponse = Schema<'ActivityStatsResponse'>;
export type ActivityUsersResponse = Schema<'ActivityUsersResponse'>;
export type ActivityViolationsResponse = Schema<'ActivityViolationsResponse'>;

export function listActivityMonitors(): Promise<ActivityMonitorResponse[]> {
  return api.get('/api/v1/activity-monitors');
}

export function createActivityMonitor(
  body: SaveActivityMonitorBody,
): Promise<ActivityMonitorResponse> {
  return api.post('/api/v1/activity-monitors', { body });
}

export function updateActivityMonitor(
  id: string,
  body: SaveActivityMonitorBody,
): Promise<ActivityMonitorResponse> {
  return api.put('/api/v1/activity-monitors/{id}', { path: { id }, body });
}

export function deleteActivityMonitor(id: string): Promise<void> {
  return api.delete('/api/v1/activity-monitors/{id}', { path: { id } });
}

export function testActivityMonitor(id: string): Promise<MonitorConnectionTestResult> {
  return api.post('/api/v1/activity-monitors/{id}/test', { path: { id } });
}

export function testUnsavedActivityMonitor(
  body: SaveActivityMonitorBody,
): Promise<MonitorConnectionTestResult> {
  return api.post('/api/v1/activity-monitors/test', { body });
}

export function getActivityStatus(): Promise<ActivityStatusResponse> {
  return api.get('/api/v1/activity/status');
}

export function getActivitySummary(): Promise<ActivitySummaryResponse> {
  return api.get('/api/v1/activity/summary');
}

export function getActivityStreams(
  query?: QueryParams<Operation<'/api/v1/activity/streams', 'get'>>,
): Promise<AggregatedStreamsResponse> {
  return api.get('/api/v1/activity/streams', { query });
}

export function terminateActivityStream(
  body: TerminateStreamBody,
): Promise<TerminateStreamResult> {
  return api.post('/api/v1/activity/streams/terminate', { body });
}

export function getActivityHistory(
  query?: QueryParams<Operation<'/api/v1/activity/history', 'get'>>,
): Promise<ActivityHistoryResponse> {
  return api.get('/api/v1/activity/history', { query });
}

export function getActivityStats(
  query?: QueryParams<Operation<'/api/v1/activity/stats', 'get'>>,
): Promise<ActivityStatsResponse> {
  return api.get('/api/v1/activity/stats', { query });
}

export function getActivityUsers(
  query?: QueryParams<Operation<'/api/v1/activity/users', 'get'>>,
): Promise<ActivityUsersResponse> {
  return api.get('/api/v1/activity/users', { query });
}

export function getActivityViolations(
  query?: QueryParams<Operation<'/api/v1/activity/violations', 'get'>>,
): Promise<ActivityViolationsResponse> {
  return api.get('/api/v1/activity/violations', { query });
}

/**
 * Builds a subpath-safe URL for proxied raster artwork without exposing monitor API tokens.
 * Returns `null` for external/non-relative paths so UI cards fall back cleanly to placeholders.
 */
export function activityMonitorArtworkUrl(monitorId: string, path: string): string | null {
  const trimmed = path.trim();
  if (!trimmed.startsWith('/') || trimmed.startsWith('//')) {
    return null;
  }
  return apiUrl(
    `/api/v1/activity/monitors/${encodeURIComponent(monitorId)}/artwork?path=${encodeURIComponent(trimmed)}`,
  );
}

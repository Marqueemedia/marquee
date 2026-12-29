/**
 * Version targets (the monitored "edition" of a media item) and monitoring controls.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type VersionTargetSummaryResponse = Schema<'VersionTargetSummaryResponse'>;
export type VersionTargetSummaryPage = Schema<'Paginated_VersionTargetSummaryResponse'>;
export type VersionTargetDetailResponse = Schema<'VersionTargetDetailResponse'>;
export type TargetEpisodeResponse = Schema<'TargetEpisodeResponse'>;
export type CreateTargetBody = Schema<'CreateTargetBody'>;
export type UpdateTargetBody = Schema<'UpdateTargetBody'>;
export type ApplyMonitorPresetBody = Schema<'ApplyMonitorPresetBody'>;
export type MonitorPreset = Schema<'MonitorPreset'>;
export type MonitorNewItems = Schema<'MonitorNewItems'>;
export type MinimumAvailability = Schema<'MinimumAvailability'>;
export type SetSeasonMonitoringBody = Schema<'SetSeasonMonitoringBody'>;
export type SetEpisodesMonitoringBody = Schema<'SetEpisodesMonitoringBody'>;
export type BulkEditTargetsBody = Schema<'BulkEditTargetsBody'>;
export type MoveTargetBody = Schema<'MoveTargetBody'>;
export type MoveCollisionActionBody = Schema<'MoveCollisionActionBody'>;
export type RoutingSuggestionResponse = Schema<'RoutingSuggestionResponse'>;
export type RoutingMode = Schema<'RoutingMode'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;

export type TargetListQuery = NonNullable<QueryParams<Operation<'/api/v1/targets', 'get'>>>;

export function listTargets(query?: TargetListQuery, signal?: AbortSignal): Promise<VersionTargetSummaryPage> {
  return api.get('/api/v1/targets', { query, signal });
}

export function getTarget(id: string, signal?: AbortSignal): Promise<VersionTargetDetailResponse> {
  return api.get('/api/v1/targets/{id}', { path: { id }, signal });
}

/** Adds another version target (e.g. a 4K edition) to an existing media item. */
export function createTarget(mediaItemId: string, body: CreateTargetBody): Promise<VersionTargetDetailResponse> {
  return api.post('/api/v1/media/{id}/targets', { path: { id: mediaItemId }, body });
}

export function updateTarget(id: string, body: UpdateTargetBody): Promise<VersionTargetDetailResponse> {
  return api.patch('/api/v1/targets/{id}', { path: { id }, body });
}

/** Deletes a version target; optionally deletes attached files and/or adds an import exclusion. */
export async function deleteTarget(
  id: string,
  options?: { deleteFiles?: boolean; addImportExclusion?: boolean } | boolean,
): Promise<void> {
  const opts =
    typeof options === 'boolean' ? { addImportExclusion: options } : (options ?? {});
  await api.delete('/api/v1/targets/{id}', {
    path: { id },
    query: {
      delete_files: opts.deleteFiles,
      add_import_exclusion: opts.addImportExclusion,
    },
  });
}

export function applyMonitorPreset(id: string, body: ApplyMonitorPresetBody): Promise<VersionTargetDetailResponse> {
  return api.patch('/api/v1/targets/{id}/monitoring', { path: { id }, body });
}

export function setSeasonMonitoring(
  id: string,
  seasonNumber: number,
  body: SetSeasonMonitoringBody,
): Promise<VersionTargetDetailResponse> {
  return api.patch('/api/v1/targets/{id}/seasons/{season_number}/monitoring', {
    path: { id, season_number: seasonNumber },
    body,
  });
}

export function setEpisodesMonitoring(body: SetEpisodesMonitoringBody): Promise<VersionTargetDetailResponse> {
  return api.patch('/api/v1/episodes/monitoring', { body });
}

export function bulkEditTargets(body: BulkEditTargetsBody): Promise<VersionTargetSummaryResponse[]> {
  return api.post('/api/v1/targets/bulk-edit', { body, timeoutMs: 120_000 });
}

/** Moves a version target (and optionally its files/sidecars) to another library/root folder via background job. */
export function moveTarget(id: string, body: MoveTargetBody): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/targets/{id}/move', { path: { id }, body });
}

/**
 * Media management: naming/import config, hygiene, organize/rename, manual import,
 * recycle bin and import exclusions.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type MediaManagementConfig = Schema<'MediaManagementConfig'>;
export type MediaManagementRuntimeResponse = Schema<'MediaManagementRuntimeResponse'>;
export type ColonReplacement = Schema<'ColonReplacement'>;
export type MultiEpisodeStyle = Schema<'MultiEpisodeStyle'>;
export type ImportModeDto = Schema<'ImportModeDto'>;
export type HygienePolicy = Schema<'HygienePolicy'>;
export type NamingPreviewSet = Schema<'NamingPreviewSet'>;
export type TokenDoc = Schema<'TokenDoc'>;
export type NamingPresetsResponse = Schema<'NamingPresetsResponse'>;
export type NamingReferenceResponse = Schema<'NamingReferenceResponse'>;
export type OrganizePreviewItemResponse = Schema<'OrganizePreviewItemResponse'>;
export type BulkOrganizePreviewBody = Schema<'BulkOrganizePreviewBody'>;
export type BulkOrganizeTargetPreviewResponse = Schema<'BulkOrganizeTargetPreviewResponse'>;
export type BulkOrganizePreviewPageResponse = Schema<'BulkOrganizePreviewPageResponse'>;
export type BulkOrganizeApplyBody = Schema<'BulkOrganizeApplyBody'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;
export type ImportFileBody = Schema<'ImportFileBody'>;
export type ImportFileResultResponse = Schema<'ImportFileResultResponse'>;
export type ManualImportScanBody = Schema<'ManualImportScanBody'>;
export type ManualImportCandidateResponse = Schema<'ManualImportCandidateResponse'>;
export type ImportExclusionResponse = Schema<'ImportExclusionResponse'>;
export type ImportExclusionPage = Schema<'Paginated_ImportExclusionResponse'>;
export type AddImportExclusionBody = Schema<'AddImportExclusionBody'>;

export type ExclusionListQuery = NonNullable<QueryParams<Operation<'/api/v1/media-management/exclusions', 'get'>>>;

export function getMediaManagementRuntime(): Promise<MediaManagementRuntimeResponse> {
  return api.get('/api/v1/media-management/runtime');
}

export function getMediaManagementConfig(): Promise<MediaManagementConfig> {
  return api.get('/api/v1/media-management/config');
}

export function putMediaManagementConfig(body: MediaManagementConfig): Promise<MediaManagementConfig> {
  return api.put('/api/v1/media-management/config', { body });
}

export function getHygienePolicy(): Promise<HygienePolicy> {
  return api.get('/api/v1/media-management/hygiene');
}

export function putHygienePolicy(body: HygienePolicy): Promise<HygienePolicy> {
  return api.put('/api/v1/media-management/hygiene', { body });
}

/** Returns all available naming template tokens and recommended presets (TRaSH, Plex, Jellyfin). */
export function getNamingReference(): Promise<NamingReferenceResponse> {
  return api.get('/api/v1/media-management/naming/reference');
}

/** Renders sample file/folder names for an unsaved naming config. */
export function previewNaming(body: MediaManagementConfig): Promise<NamingPreviewSet> {
  return api.post('/api/v1/media-management/naming/preview', { body });
}

/** Lists the renames/moves that organizing a target would perform (read-only). */
export function previewOrganize(targetId: string): Promise<OrganizePreviewItemResponse[]> {
  return api.get('/api/v1/media-management/organize/preview/{target_id}', { path: { target_id: targetId } });
}

/** Enqueues the organize/rename for a target. 202 → `{ job_id }`; track via jobs/SSE. */
export function applyOrganize(targetId: string): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/media-management/organize/apply/{target_id}', { path: { target_id: targetId } });
}

/** Server-side paginated bulk organize preview across an entire library or target list. */
export function previewOrganizeBulk(
  body: BulkOrganizePreviewBody,
  signal?: AbortSignal,
): Promise<BulkOrganizePreviewPageResponse> {
  return api.post('/api/v1/media-management/organize/preview-bulk', {
    body,
    signal,
    timeoutMs: 120_000,
  });
}

/** Enqueues a single cancellable bulk organize job. 202 → `{ job_id }`; track via jobs/SSE. */
export function applyOrganizeBulk(body: BulkOrganizeApplyBody): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/media-management/organize/apply-bulk', { body });
}

/** Imports an arbitrary file on disk into a target (synchronous; may take a while). */
export function importFile(body: ImportFileBody): Promise<ImportFileResultResponse> {
  return api.post('/api/v1/media-management/import', { body, timeoutMs: 120_000 });
}

/** Performs a read-only scan of a folder to detect importable files and episode matches. */
export function scanManualImport(body: ManualImportScanBody): Promise<ManualImportCandidateResponse[]> {
  return api.post('/api/v1/media-management/import/scan', { body, timeoutMs: 60_000 });
}

/** Enqueues recycle-bin retention cleanup. 202 → `{ job_id }`. */
export function cleanupRecycleBin(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/media-management/recycle-bin/cleanup');
}

export function listImportExclusions(query?: ExclusionListQuery): Promise<ImportExclusionPage> {
  return api.get('/api/v1/media-management/exclusions', { query });
}

export function addImportExclusion(body: AddImportExclusionBody): Promise<ImportExclusionResponse> {
  return api.post('/api/v1/media-management/exclusions', { body });
}

export async function removeImportExclusion(id: string): Promise<void> {
  await api.delete('/api/v1/media-management/exclusions/{id}', { path: { id } });
}

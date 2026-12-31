/**
 * Typed HTTP API wrapper for Native Subtitles & Timing Sync (`/api/v1/subtitles/*`).
 *
 * Owns request/response typing derived from `ui/src/api/schema.d.ts` via `@/lib/http`.
 * Routes all mutations through CSRF-protected `api` transport respecting `PUBLIC_URL`.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type SubtitleProviderType = Schema<'SubtitleProviderType'>;
export type SubtitleFormat = Schema<'SubtitleFormat'>;
export type SubtitleSource = Schema<'SubtitleSource'>;
export type HearingImpairedPolicy = Schema<'HearingImpairedPolicy'>;
export type HiTagStyle = Schema<'HiTagStyle'>;
export type SubtitleHistoryAction = Schema<'SubtitleHistoryAction'>;
export type SubtitleAssignmentScope = Schema<'SubtitleAssignmentScope'>;

export type SubtitleProviderResponse = Schema<'SubtitleProviderResponse'>;
export type SaveSubtitleProviderBody = Schema<'SaveSubtitleProviderBody'>;
export type TestSubtitleProviderBody = Schema<'TestSubtitleProviderBody'>;
export type SubtitleProviderTestResponse = Schema<'SubtitleProviderTestResponse'>;

export type SubtitleProfileResponse = Schema<'SubtitleProfileResponse'>;
export type SubtitleProfileItemResponse = Schema<'SubtitleProfileItemResponse'>;
export type SaveSubtitleProfileBody = Schema<'SaveSubtitleProfileBody'>;
export type SaveSubtitleProfileItemBody = Schema<'SaveSubtitleProfileItemBody'>;

export type SubtitleAssignmentResponse = Schema<'SubtitleAssignmentResponse'>;
export type EffectiveSubtitleProfileResponse = Schema<'EffectiveSubtitleProfileResponse'>;
export type SetSubtitleAssignmentBody = Schema<'SetSubtitleAssignmentBody'>;
export type BulkSetSubtitleAssignmentBody = Schema<'BulkSetSubtitleAssignmentBody'>;
export type BulkSetSubtitleAssignmentResponse = Schema<'BulkSetSubtitleAssignmentResponse'>;

export type MediaSubtitleResponse = Schema<'MediaSubtitleResponse'>;
export type MediaFileSubtitlesResponse = Schema<'MediaFileSubtitlesResponse'>;
export type SubtitleWantedPageResponse = Schema<'SubtitleWantedPageResponse'>;
export type SubtitleWantedItemResponse = Schema<'SubtitleWantedItemResponse'>;
export type SubtitleSearchCandidateResponse = Schema<'SubtitleSearchCandidateResponse'>;
export type DownloadSubtitleBody = Schema<'DownloadSubtitleBody'>;
export type UploadSubtitleBody = Schema<'UploadSubtitleBody'>;
export type SubtitleHistoryResponse = Schema<'SubtitleHistoryResponse'>;
export type SubtitleBlocklistResponse = Schema<'SubtitleBlocklistResponse'>;
export type SubtitleJobQueuedResponse = Schema<'SubtitleJobQueuedResponse'>;
export type SubtitleJobsBatchQueuedResponse = Schema<'SubtitleJobsBatchQueuedResponse'>;
export type FixSubtitleIssueBody = Schema<'FixSubtitleIssueBody'>;
export type FixSubtitleIssueResponse = Schema<'FixSubtitleIssueResponse'>;

export type SubtitleAssignmentsQuery = NonNullable<
  QueryParams<Operation<'/api/v1/subtitles/assignments', 'get'>>
>;
export type SubtitleWantedParams = NonNullable<
  QueryParams<Operation<'/api/v1/subtitles/wanted', 'get'>>
>;

export function listSubtitleProviders(signal?: AbortSignal): Promise<SubtitleProviderResponse[]> {
  return api.get('/api/v1/subtitles/providers', { signal });
}

export function createSubtitleProvider(
  body: SaveSubtitleProviderBody,
): Promise<SubtitleProviderResponse> {
  return api.post('/api/v1/subtitles/providers', { body });
}

export function updateSubtitleProvider(
  id: number,
  body: SaveSubtitleProviderBody,
): Promise<SubtitleProviderResponse> {
  return api.put('/api/v1/subtitles/providers/{id}', { path: { id }, body });
}

export function deleteSubtitleProvider(id: number): Promise<void> {
  return api.delete('/api/v1/subtitles/providers/{id}', { path: { id } });
}

export function testSubtitleProvider(
  body: TestSubtitleProviderBody,
): Promise<SubtitleProviderTestResponse> {
  return api.post('/api/v1/subtitles/providers/test', { body });
}

export function listSubtitleProfiles(signal?: AbortSignal): Promise<SubtitleProfileResponse[]> {
  return api.get('/api/v1/subtitles/profiles', { signal });
}

export function createSubtitleProfile(
  body: SaveSubtitleProfileBody,
): Promise<SubtitleProfileResponse> {
  return api.post('/api/v1/subtitles/profiles', { body });
}

export function updateSubtitleProfile(
  id: number,
  body: SaveSubtitleProfileBody,
): Promise<SubtitleProfileResponse> {
  return api.put('/api/v1/subtitles/profiles/{id}', { path: { id }, body });
}

export function deleteSubtitleProfile(id: number): Promise<void> {
  return api.delete('/api/v1/subtitles/profiles/{id}', { path: { id } });
}

export function listSubtitleAssignments(
  query?: SubtitleAssignmentsQuery,
  signal?: AbortSignal,
): Promise<SubtitleAssignmentResponse[]> {
  return api.get('/api/v1/subtitles/assignments', { query, signal });
}

export function setLibrarySubtitleAssignment(
  libraryId: string,
  body: SetSubtitleAssignmentBody,
): Promise<SubtitleAssignmentResponse | null> {
  return api.put('/api/v1/subtitles/libraries/{library_id}/assignment', {
    path: { library_id: libraryId },
    body,
  });
}

export function setMediaSubtitleAssignment(
  mediaItemId: string,
  body: SetSubtitleAssignmentBody,
): Promise<SubtitleAssignmentResponse | null> {
  return api.put('/api/v1/subtitles/media/{media_item_id}/assignment', {
    path: { media_item_id: mediaItemId },
    body,
  });
}

export function setTargetSubtitleAssignment(
  versionTargetId: string,
  body: SetSubtitleAssignmentBody,
): Promise<SubtitleAssignmentResponse | null> {
  return api.put('/api/v1/subtitles/targets/{version_target_id}/assignment', {
    path: { version_target_id: versionTargetId },
    body,
  });
}

export function bulkSetSubtitleAssignments(
  body: BulkSetSubtitleAssignmentBody,
): Promise<BulkSetSubtitleAssignmentResponse> {
  return api.put('/api/v1/subtitles/targets/bulk-assignment', { body });
}

export function getMediaSubtitles(
  mediaItemId: string,
  signal?: AbortSignal,
): Promise<MediaFileSubtitlesResponse[]> {
  return api.get('/api/v1/subtitles/media/{media_item_id}', {
    path: { media_item_id: mediaItemId },
    signal,
  });
}

export function getFileSubtitles(
  mediaFileId: string,
  signal?: AbortSignal,
): Promise<MediaFileSubtitlesResponse> {
  return api.get('/api/v1/subtitles/files/{media_file_id}', {
    path: { media_file_id: mediaFileId },
    signal,
  });
}

export function getWantedSubtitles(
  query?: SubtitleWantedParams,
  signal?: AbortSignal,
): Promise<SubtitleWantedPageResponse> {
  return api.get('/api/v1/subtitles/wanted', { query, signal });
}

export function listSubtitleHistory(
  query?: { media_item_id?: string; media_file_id?: string; limit?: number },
  signal?: AbortSignal,
): Promise<SubtitleHistoryResponse[]> {
  return api.get('/api/v1/subtitles/history', { query, signal });
}

export function listSubtitleBlocklist(
  query?: { media_file_id?: string; limit?: number },
  signal?: AbortSignal,
): Promise<SubtitleBlocklistResponse[]> {
  return api.get('/api/v1/subtitles/blocklist', { query, signal });
}

export function removeSubtitleBlocklist(id: number): Promise<void> {
  return api.delete('/api/v1/subtitles/blocklist/{id}', { path: { id } });
}

export function searchFileSubtitles(
  mediaFileId: string,
  body: { language?: string | null; forced?: boolean },
): Promise<SubtitleSearchCandidateResponse[]> {
  return api.post('/api/v1/subtitles/files/{media_file_id}/search', {
    path: { media_file_id: mediaFileId },
    body: { language: body.language ?? null, forced: Boolean(body.forced) },
  });
}

export function downloadSubtitle(
  mediaFileId: string,
  body: DownloadSubtitleBody,
): Promise<MediaSubtitleResponse> {
  return api.post('/api/v1/subtitles/files/{media_file_id}/download', {
    path: { media_file_id: mediaFileId },
    body,
  });
}

export function uploadSubtitle(
  mediaFileId: string,
  body: UploadSubtitleBody,
): Promise<MediaSubtitleResponse> {
  return api.post('/api/v1/subtitles/files/{media_file_id}/upload', {
    path: { media_file_id: mediaFileId },
    body,
  });
}

export function syncSubtitleTiming(id: number): Promise<SubtitleJobQueuedResponse> {
  return api.post('/api/v1/subtitles/{id}/sync', { path: { id } });
}

export function deleteSubtitle(id: number): Promise<void> {
  return api.delete('/api/v1/subtitles/{id}', { path: { id } });
}

export function blocklistReplaceSubtitle(
  id: number,
  body: { reason?: string | null; enqueue_search?: boolean },
): Promise<SubtitleJobQueuedResponse> {
  return api.post('/api/v1/subtitles/{id}/blocklist-replace', {
    path: { id },
    body: { reason: body.reason ?? null, enqueue_search: body.enqueue_search ?? true },
  });
}

export function fixSubtitleIssue(
  issueId: number,
  body: FixSubtitleIssueBody,
): Promise<FixSubtitleIssueResponse> {
  return api.post('/api/v1/subtitles/issues/{issue_id}/fix', {
    path: { issue_id: issueId },
    body,
  });
}

export function runSubtitleBacklogSweep(): Promise<SubtitleJobQueuedResponse> {
  return api.post('/api/v1/subtitles/jobs/sweep');
}

export function runSubtitleInventoryBackfill(
  libraryId?: string | null,
): Promise<SubtitleJobQueuedResponse> {
  return api.post('/api/v1/subtitles/jobs/backfill', {
    body: { library_id: libraryId ?? null },
  });
}

export function searchWantedSubtitles(
  mediaFileIds: string[],
): Promise<SubtitleJobsBatchQueuedResponse> {
  return api.post('/api/v1/subtitles/jobs/search-wanted', {
    body: { media_file_ids: mediaFileIds },
  });
}

export const COMMON_SUBTITLE_LANGUAGES: ReadonlyArray<{ code: string; label: string }> = [
  { code: 'en', label: 'English (en)' },
  { code: 'es', label: 'Spanish (es)' },
  { code: 'es-419', label: 'Spanish LATAM (es-419)' },
  { code: 'fr', label: 'French (fr)' },
  { code: 'de', label: 'German (de)' },
  { code: 'it', label: 'Italian (it)' },
  { code: 'pt-BR', label: 'Portuguese Brazil (pt-BR)' },
  { code: 'pt-PT', label: 'Portuguese (pt-PT)' },
  { code: 'ja', label: 'Japanese (ja)' },
  { code: 'ko', label: 'Korean (ko)' },
  { code: 'zh-Hans', label: 'Chinese Simplified (zh-Hans)' },
  { code: 'zh-Hant', label: 'Chinese Traditional (zh-Hant)' },
  { code: 'nl', label: 'Dutch (nl)' },
  { code: 'pl', label: 'Polish (pl)' },
  { code: 'sv', label: 'Swedish (sv)' },
  { code: 'nb', label: 'Norwegian Bokmål (nb)' },
  { code: 'da', label: 'Danish (da)' },
  { code: 'fi', label: 'Finnish (fi)' },
  { code: 'ru', label: 'Russian (ru)' },
  { code: 'uk', label: 'Ukrainian (uk)' },
  { code: 'ar', label: 'Arabic (ar)' },
  { code: 'hi', label: 'Hindi (hi)' },
];

export const SUBTITLE_PROVIDER_LABELS: Record<SubtitleProviderType, string> = {
  opensubtitles: 'OpenSubtitles.com',
  subdl: 'SubDL',
  subsource: 'SubSource',
  subvault: 'Subvault (TV)',
  animetosho: 'AnimeTosho (Anime)',
  jimaku: 'Jimaku.cc (ja only)',
};

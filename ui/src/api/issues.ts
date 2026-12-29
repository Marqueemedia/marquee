/**
 * Media issue reporting, watcher subscriptions, comments, and 1-click remediation API wrapper.
 * Owns typed calls to `/api/v1/issues*` backed by `ui/src/api/schema.d.ts`.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type MediaIssueCategory = Schema<'MediaIssueCategory'>;
export type MediaIssueStatus = Schema<'MediaIssueStatus'>;
export type MediaIssueCommentResponse = Schema<'MediaIssueCommentResponse'>;
export type MediaIssueResponse = Schema<'MediaIssueResponse'>;
export type MediaIssueCreateResponse = Schema<'MediaIssueCreateResponse'>;
export type MediaIssueReplaceResponse = Schema<'MediaIssueReplaceResponse'>;
export type MediaIssueSummaryResponse = Schema<'MediaIssueSummaryResponse'>;
export type CreateMediaIssueBody = Schema<'CreateMediaIssueBody'>;
export type WatchMediaIssueBody = Schema<'WatchMediaIssueBody'>;
export type AddIssueCommentBody = Schema<'AddIssueCommentBody'>;
export type ReplaceIssueReleaseBody = Schema<'ReplaceIssueReleaseBody'>;
export type ResolveMediaIssueBody = Schema<'ResolveMediaIssueBody'>;

export type ListIssuesQuery = NonNullable<QueryParams<Operation<'/api/v1/issues', 'get'>>>;

export function listIssues(
  query?: ListIssuesQuery,
  signal?: AbortSignal,
): Promise<MediaIssueResponse[]> {
  return api.get('/api/v1/issues', { query, signal });
}

export function getIssueSummary(signal?: AbortSignal): Promise<MediaIssueSummaryResponse> {
  return api.get('/api/v1/issues/summary', { signal });
}

export function listActiveIssuesForMedia(
  mediaItemId: string,
  signal?: AbortSignal,
): Promise<MediaIssueResponse[]> {
  return api.get('/api/v1/issues/media/{media_item_id}', {
    path: { media_item_id: mediaItemId },
    signal,
  });
}

export function reportIssue(body: CreateMediaIssueBody): Promise<MediaIssueCreateResponse> {
  return api.post('/api/v1/issues', { body });
}

export function setIssueWatch(
  id: number,
  body: WatchMediaIssueBody,
): Promise<MediaIssueResponse> {
  return api.post('/api/v1/issues/{id}/watch', { path: { id }, body });
}

export function addIssueComment(
  id: number,
  body: AddIssueCommentBody,
): Promise<MediaIssueCommentResponse> {
  return api.post('/api/v1/issues/{id}/comments', { path: { id }, body });
}

export function replaceIssueRelease(
  id: number,
  body: ReplaceIssueReleaseBody = {},
): Promise<MediaIssueReplaceResponse> {
  return api.post('/api/v1/issues/{id}/replace', { path: { id }, body });
}

export function resolveIssue(
  id: number,
  body: ResolveMediaIssueBody,
): Promise<MediaIssueResponse> {
  return api.post('/api/v1/issues/{id}/resolve', { path: { id }, body });
}

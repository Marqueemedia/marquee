/**
 * Generic Import Lists management (MDBList, Trakt, TMDB, Plex, Letterboxd, Custom JSON & RSS)
 * + list pickers & Trakt OAuth.
 */
import { api, type Schema } from '@/lib/http';

export type ImportListProviderType = Schema<'ImportListProviderType'>;
export type ImportListResponse = Schema<'ImportListResponse'>;
export type CreateImportListBody = Schema<'CreateImportListBody'>;
export type UpdateImportListBody = Schema<'UpdateImportListBody'>;
export type TestImportListBody = Schema<'TestImportListBody'>;
export type ImportListTestResponse = Schema<'ImportListTestResponse'>;
export type MdbListSummary = Schema<'MdbListSummary'>;
export type TraktListSummary = Schema<'TraktListSummary'>;
export type ImportListTraktOAuthStartResponse = Schema<'ImportListTraktOAuthStartResponse'>;
export type ImportListTraktOAuthPollResponse = Schema<'ImportListTraktOAuthPollResponse'>;
export type ImportListOAuthProvidersResponse = Schema<'ImportListOAuthProvidersResponse'>;
export type ImportListOAuthStartResponse = Schema<'ImportListOAuthStartResponse'>;
export type ImportListOAuthPollResponse = Schema<'ImportListOAuthPollResponse'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;

export function listImportLists(signal?: AbortSignal): Promise<ImportListResponse[]> {
  return api.get('/api/v1/import-lists', { signal });
}

export function createImportList(body: CreateImportListBody): Promise<ImportListResponse> {
  return api.post('/api/v1/import-lists', { body });
}

export function updateImportList(
  id: string | number,
  body: UpdateImportListBody,
): Promise<ImportListResponse> {
  return api.put('/api/v1/import-lists/{id}', { path: { id: String(id) }, body });
}

export async function deleteImportList(id: string | number): Promise<void> {
  await api.delete('/api/v1/import-lists/{id}', { path: { id: String(id) } });
}

export function testImportList(body: TestImportListBody): Promise<ImportListTestResponse> {
  return api.post('/api/v1/import-lists/test', { body, timeoutMs: 30_000 });
}

export function syncImportList(id: string | number): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/import-lists/{id}/sync', { path: { id: String(id) } });
}

export function syncAllImportLists(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/import-lists/sync-all');
}

export function browseMdbListLists(
  scope: 'user' | 'top' = 'user',
  signal?: AbortSignal,
): Promise<MdbListSummary[]> {
  return api.get('/api/v1/import-lists/providers/mdblist/browse', {
    query: { scope },
    signal,
  });
}

export function getImportListOAuthProviders(
  signal?: AbortSignal,
): Promise<ImportListOAuthProvidersResponse> {
  return api.get('/api/v1/import-lists/oauth/providers', { signal });
}

export function startProviderImportListOAuth(
  provider: ImportListProviderType,
): Promise<ImportListOAuthStartResponse> {
  return api.post('/api/v1/import-lists/providers/{provider}/oauth/start', {
    path: { provider },
  });
}

export function pollProviderImportListOAuth(
  provider: ImportListProviderType,
  pollId: string,
  savedListId?: string | number | null,
): Promise<ImportListOAuthPollResponse> {
  return api.post('/api/v1/import-lists/providers/{provider}/oauth/poll', {
    path: { provider },
    body: {
      poll_id: pollId,
      saved_list_id: savedListId != null ? String(savedListId) : null,
    },
  });
}

export function startTraktImportListOAuth(): Promise<ImportListTraktOAuthStartResponse> {
  return api.post('/api/v1/import-lists/providers/trakt/oauth/start');
}

export function pollTraktImportListOAuth(
  pollId: string,
  savedListId?: string | number | null,
): Promise<ImportListTraktOAuthPollResponse> {
  return api.post('/api/v1/import-lists/providers/trakt/oauth/poll', {
    body: {
      poll_id: pollId,
      saved_list_id: savedListId != null ? String(savedListId) : null,
    },
  });
}

export function browseTraktLists(
  scope: 'user' | 'trending' | 'popular' = 'trending',
  options?: { grantId?: string | null; savedListId?: string | number | null; signal?: AbortSignal },
): Promise<TraktListSummary[]> {
  return api.post('/api/v1/import-lists/providers/trakt/browse', {
    body: {
      scope,
      grant_id: options?.grantId || null,
      saved_list_id: options?.savedListId != null ? String(options.savedListId) : null,
    },
    signal: options?.signal,
  });
}

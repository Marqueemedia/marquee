/**
 * Self-service personal Import Lists & shared server list Show/Hide API client
 * (`/api/v1/account/lists*`).
 *
 * Strictly cookie-session authenticated on the server. Reuses the unified provider DTOs
 * (`ImportListResponse`, `MdbListSummary`, `TraktListSummary`, `ImportListOAuth*`).
 */
import { api, type Schema } from '@/lib/http';
import type {
  AsyncJobAcceptedResponse,
  ImportListOAuthPollResponse,
  ImportListOAuthProvidersResponse,
  ImportListOAuthStartResponse,
  ImportListProviderType,
  ImportListResponse,
  ImportListTestResponse,
  MdbListSummary,
  TestImportListBody,
  TraktListSummary,
} from '@/api/importLists';

export type AccountListsOverviewResponse = Schema<'AccountListsOverviewResponse'>;
export type SharedImportListPreferenceResponse = Schema<'SharedImportListPreferenceResponse'>;
export type CreateAccountListBody = Schema<'CreateAccountListBody'>;
export type UpdateAccountListBody = Schema<'UpdateAccountListBody'>;

export function listAccountLists(signal?: AbortSignal): Promise<AccountListsOverviewResponse> {
  return api.get('/api/v1/account/lists', { signal });
}

export function getAccountList(id: string | number, signal?: AbortSignal): Promise<ImportListResponse> {
  return api.get('/api/v1/account/lists/{id}', { path: { id: String(id) }, signal });
}

export function createAccountList(body: CreateAccountListBody): Promise<ImportListResponse> {
  return api.post('/api/v1/account/lists', { body });
}

export function updateAccountList(
  id: string | number,
  body: UpdateAccountListBody,
): Promise<ImportListResponse> {
  return api.put('/api/v1/account/lists/{id}', { path: { id: String(id) }, body });
}

export async function deleteAccountList(id: string | number): Promise<void> {
  await api.delete('/api/v1/account/lists/{id}', { path: { id: String(id) } });
}

export function testAccountList(body: TestImportListBody): Promise<ImportListTestResponse> {
  return api.post('/api/v1/account/lists/test', { body, timeoutMs: 30_000 });
}

export function syncAccountList(id: string | number): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/account/lists/{id}/sync', { path: { id: String(id) } });
}

export function getAccountListOAuthProviders(
  signal?: AbortSignal,
): Promise<ImportListOAuthProvidersResponse> {
  return api.get('/api/v1/account/lists/oauth/providers', { signal });
}

export function startAccountListOAuth(
  provider: ImportListProviderType,
): Promise<ImportListOAuthStartResponse> {
  return api.post('/api/v1/account/lists/providers/{provider}/oauth/start', {
    path: { provider },
  });
}

export function pollAccountListOAuth(
  provider: ImportListProviderType,
  pollId: string,
  savedListId?: string | number | null,
): Promise<ImportListOAuthPollResponse> {
  return api.post('/api/v1/account/lists/providers/{provider}/oauth/poll', {
    path: { provider },
    body: {
      poll_id: pollId,
      saved_list_id: savedListId != null ? String(savedListId) : null,
    },
  });
}

export function browseAccountMdbListLists(
  scope: 'user' | 'top' = 'user',
  options?: {
    grantId?: string | null;
    savedListId?: string | number | null;
    secretOverride?: string | null;
    signal?: AbortSignal;
  },
): Promise<MdbListSummary[]> {
  return api.post('/api/v1/account/lists/providers/mdblist/browse', {
    body: {
      scope,
      grant_id: options?.grantId || null,
      saved_list_id: options?.savedListId != null ? String(options.savedListId) : null,
      secret_override: options?.secretOverride?.trim() || null,
    },
    signal: options?.signal,
  });
}

export function browseAccountTraktLists(
  scope: 'user' | 'trending' | 'popular' = 'trending',
  options?: { grantId?: string | null; savedListId?: string | number | null; signal?: AbortSignal },
): Promise<TraktListSummary[]> {
  return api.post('/api/v1/account/lists/providers/trakt/browse', {
    body: {
      scope,
      grant_id: options?.grantId || null,
      saved_list_id: options?.savedListId != null ? String(options.savedListId) : null,
    },
    signal: options?.signal,
  });
}

export async function setSharedListVisibility(
  id: string | number,
  hidden: boolean,
): Promise<void> {
  await api.put('/api/v1/account/lists/shared/{id}/visibility', {
    path: { id: String(id) },
    body: { hidden },
  });
}

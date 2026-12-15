/**
 * Libraries, root folders, scans, browse grid and virtual libraries.
 */
import { isApiClientError } from '@/lib/api';
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type LibraryResponse = Schema<'LibraryResponse'>;
export type CreateLibraryBody = Schema<'CreateLibraryBody'>;
export type UpdateLibraryBody = Schema<'UpdateLibraryBody'>;
export type RootFolderResponse = Schema<'RootFolderResponse'>;
export type AddRootFolderBody = Schema<'AddRootFolderBody'>;
export type LibraryTagResponse = Schema<'LibraryTagResponse'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;
export type LibraryBrowsePageResponse = Schema<'LibraryBrowsePageResponse'>;
export type BrowseTargetCardResponse = Schema<'BrowseTargetCardResponse'>;
export type BrowseFacetsResponse = Schema<'BrowseFacetsResponse'>;
export type FacetBucketResponse = Schema<'FacetBucketResponse'>;
export type ScrubberBucketResponse = Schema<'ScrubberBucketResponse'>;
export type VirtualLibraryResponse = Schema<'VirtualLibraryResponse'>;
export type VirtualLibraryRulesDto = Schema<'VirtualLibraryRulesDto'>;
export type SaveVirtualLibraryBody = Schema<'SaveVirtualLibraryBody'>;
export type VirtualMediaType = Schema<'VirtualMediaType'>;
/** Kept for shell/navigation consumers; identical to the real `VirtualLibraryResponse`. */
export type VirtualLibrarySummary = VirtualLibraryResponse;

export type LibraryBrowseQuery = NonNullable<QueryParams<Operation<'/api/v1/libraries/browse', 'get'>>>;

// ── Libraries ────────────────────────────────────────────────────────────

export function listLibraries(signal?: AbortSignal): Promise<LibraryResponse[]> {
  return api.get('/api/v1/libraries', { signal });
}

export function getLibrary(id: string): Promise<LibraryResponse> {
  return api.get('/api/v1/libraries/{id}', { path: { id } });
}

export function createLibrary(body: CreateLibraryBody): Promise<LibraryResponse> {
  return api.post('/api/v1/libraries', { body });
}

export function updateLibrary(id: string, body: UpdateLibraryBody): Promise<LibraryResponse> {
  return api.patch('/api/v1/libraries/{id}', { path: { id }, body });
}

export async function deleteLibrary(id: string): Promise<void> {
  await api.delete('/api/v1/libraries/{id}', { path: { id } });
}

export function addRootFolder(libraryId: string, body: AddRootFolderBody): Promise<RootFolderResponse> {
  return api.post('/api/v1/libraries/{id}/root-folders', { path: { id: libraryId }, body });
}

export async function removeRootFolder(rootFolderId: string): Promise<void> {
  await api.delete('/api/v1/libraries/root-folders/{id}', { path: { id: rootFolderId } });
}

/** Enqueues a scan of one library. 202 → `{ job_id }`; follow progress via jobs/SSE. */
export function scanLibrary(id: string): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/libraries/{id}/scan', { path: { id } });
}

/** Enqueues a scan of every enabled library. 202 → `{ job_id }`. */
export function scanAllLibraries(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/libraries/scan-all');
}

/** Paged/filtered poster-grid query over version targets (optionally with facets & scrubber). */
export function browseLibrary(query: LibraryBrowseQuery, signal?: AbortSignal): Promise<LibraryBrowsePageResponse> {
  return api.get('/api/v1/libraries/browse', { query, signal });
}

// ── Virtual libraries ────────────────────────────────────────────────────

/** Lists virtual libraries; resolves `[]` when the endpoint is unavailable (404/405). */
export async function listVirtualLibraries(signal?: AbortSignal): Promise<VirtualLibrarySummary[]> {
  try {
    return await api.get('/api/v1/libraries/virtual', { signal });
  } catch (err) {
    if (isApiClientError(err, 404) || isApiClientError(err, 405)) return [];
    throw err;
  }
}

export function getVirtualLibrary(id: string): Promise<VirtualLibraryResponse> {
  return api.get('/api/v1/libraries/virtual/{id}', { path: { id } });
}

export function createVirtualLibrary(body: SaveVirtualLibraryBody): Promise<VirtualLibraryResponse> {
  return api.post('/api/v1/libraries/virtual', { body });
}

export function updateVirtualLibrary(id: string, body: SaveVirtualLibraryBody): Promise<VirtualLibraryResponse> {
  return api.patch('/api/v1/libraries/virtual/{id}', { path: { id }, body });
}

export async function deleteVirtualLibrary(id: string): Promise<void> {
  await api.delete('/api/v1/libraries/virtual/{id}', { path: { id } });
}

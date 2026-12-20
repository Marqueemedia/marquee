/**
 * Generic Import Lists management (MDBList first provider) + MDBList list picker.
 */
import { api, type Schema } from '@/lib/http';

export type ImportListResponse = Schema<'ImportListResponse'>;
export type CreateImportListBody = Schema<'CreateImportListBody'>;
export type UpdateImportListBody = Schema<'UpdateImportListBody'>;
export type TestImportListBody = Schema<'TestImportListBody'>;
export type ImportListTestResponse = Schema<'ImportListTestResponse'>;
export type MdbListSummary = Schema<'MdbListSummary'>;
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
  return api.post('/api/v1/import-lists/test', { body });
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

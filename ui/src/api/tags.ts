/**
 * Tags.
 */
import { api, type Schema } from '@/lib/http';

export type TagResponse = Schema<'TagResponse'>;
export type CreateTagBody = Schema<'CreateTagBody'>;
export type RenameTagBody = Schema<'RenameTagBody'>;

export function listTags(): Promise<TagResponse[]> {
  return api.get('/api/v1/tags');
}

export function createTag(body: CreateTagBody): Promise<TagResponse> {
  return api.post('/api/v1/tags', { body });
}

export function renameTag(id: string, body: RenameTagBody): Promise<TagResponse> {
  return api.patch('/api/v1/tags/{id}', { path: { id }, body });
}

export async function deleteTag(id: string): Promise<void> {
  await api.delete('/api/v1/tags/{id}', { path: { id } });
}

/**
 * Typed HTTP API wrapper for Lifecycle & Storage Retention (`/api/v1/retention/*`).
 * Owns request/response typing backed by `ui/src/api/schema.d.ts` via `@/lib/http`.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type RetentionPresetSpec = Schema<'RetentionPresetSpec'>;
export type RetentionRuleSpec = Schema<'RetentionRuleSpec'>;
export type RetentionRuleResponse = Schema<'RetentionRuleResponse'>;
export type SaveRetentionRuleBody = Schema<'SaveRetentionRuleBody'>;
export type SafetyGateStatusResponse = Schema<'SafetyGateStatusResponse'>;
export type RetentionPreviewResponse = Schema<'RetentionPreviewResponse'>;
export type RetentionHistoryResponse = Schema<'RetentionHistoryResponse'>;
export type WatchSyncCursorResponse = Schema<'WatchSyncCursorResponse'>;
export type LeavingSoonItemResponse = Schema<'LeavingSoonItemResponse'>;
export type RetentionJobEnqueuedResponse = Schema<'RetentionJobEnqueuedResponse'>;
export type RetentionTriggerMode = Schema<'RetentionTriggerMode'>;
export type RetentionActionKind = Schema<'RetentionActionKind'>;

export type RetentionHistoryQuery = NonNullable<
  QueryParams<Operation<'/api/v1/retention/history', 'get'>>
>;

export function listRetentionPresets(signal?: AbortSignal): Promise<RetentionPresetSpec[]> {
  return api.get('/api/v1/retention/presets', { signal });
}

export function listRetentionRules(signal?: AbortSignal): Promise<RetentionRuleResponse[]> {
  return api.get('/api/v1/retention/rules', { signal });
}

export function createRetentionRule(body: SaveRetentionRuleBody): Promise<RetentionRuleResponse> {
  return api.post('/api/v1/retention/rules', { body });
}

export function updateRetentionRule(
  id: number,
  body: SaveRetentionRuleBody,
): Promise<RetentionRuleResponse> {
  return api.put('/api/v1/retention/rules/{id}', { path: { id }, body });
}

export function deleteRetentionRule(id: number): Promise<void> {
  return api.delete('/api/v1/retention/rules/{id}', { path: { id } });
}

export function previewRetentionRule(
  id: number,
  signal?: AbortSignal,
): Promise<RetentionPreviewResponse> {
  return api.get('/api/v1/retention/rules/{id}/preview', { path: { id }, signal });
}

export function listRetentionHistory(
  query?: RetentionHistoryQuery,
  signal?: AbortSignal,
): Promise<RetentionHistoryResponse[]> {
  return api.get('/api/v1/retention/history', { query, signal });
}

export function getWatchSyncStatus(signal?: AbortSignal): Promise<WatchSyncCursorResponse[]> {
  return api.get('/api/v1/retention/watch-sync/status', { signal });
}

export function listLeavingSoon(signal?: AbortSignal): Promise<LeavingSoonItemResponse[]> {
  return api.get('/api/v1/retention/leaving-soon', { signal });
}

export function keepLeavingSoonItem(id: number): Promise<void> {
  return api.post('/api/v1/retention/leaving-soon/{id}/keep', { path: { id } });
}

export function triggerRetentionEvaluate(): Promise<RetentionJobEnqueuedResponse> {
  return api.post('/api/v1/retention/evaluate', {});
}

export function triggerRetentionExecute(): Promise<RetentionJobEnqueuedResponse> {
  return api.post('/api/v1/retention/execute', {});
}

/**
 * Versions & Multi-Library preferences, routing rules, live simulation, and reconciliation.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type VersionsSettingsResponse = Schema<'VersionsSettingsResponse'>;
export type UpdateVersionsSettingsBody = Schema<'UpdateVersionsSettingsBody'>;
export type VersionFolderLayout = Schema<'VersionFolderLayout'>;
export type RoutingRuleResponse = Schema<'RoutingRuleResponse'>;
export type CreateRoutingRuleBody = Schema<'CreateRoutingRuleBody'>;
export type UpdateRoutingRuleBody = Schema<'UpdateRoutingRuleBody'>;
export type ReorderRoutingRulesBody = Schema<'ReorderRoutingRulesBody'>;
export type RoutingConditions = Schema<'RoutingConditions'>;
export type HdrMatchMode = Schema<'HdrMatchMode'>;
export type ImportConflictPolicy = Schema<'ImportConflictPolicy'>;
export type RoutingStage = Schema<'RoutingStage'>;
export type RoutingMode = Schema<'RoutingMode'>;
export type CollisionLevel = Schema<'CollisionLevel'>;
export type CollisionAssessment = Schema<'CollisionAssessment'>;
export type SiblingTargetInfo = Schema<'SiblingTargetInfo'>;
export type RoutingEvaluationResult = Schema<'RoutingEvaluationResult'>;
export type RuleEvaluationTrace = Schema<'RuleEvaluationTrace'>;
export type RuleTraceEntry = RuleEvaluationTrace;
export type EvaluateRoutingBody = Schema<'EvaluateRoutingBody'>;
export type EvaluateRoutingResponse = Schema<'EvaluateRoutingResponse'>;
export type ReconcileItemPreviewResponse = Schema<'ReconcileItemPreviewResponse'>;
export type ReconcileApplyItemBody = Schema<'ReconcileApplyItemBody'>;
export type ReconcileApplyBody = Schema<'ReconcileApplyBody'>;
export type MoveCollisionActionBody = Schema<'MoveCollisionActionBody'>;
export type RoutingSuggestionResponse = Schema<'RoutingSuggestionResponse'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;

export type ReconcilePreviewQuery = NonNullable<
  QueryParams<Operation<'/api/v1/routing/reconcile/preview', 'get'>>
>;

export function getVersionsSettings(signal?: AbortSignal): Promise<VersionsSettingsResponse> {
  return api.get('/api/v1/routing/settings', { signal });
}

export function updateVersionsSettings(
  body: UpdateVersionsSettingsBody,
): Promise<VersionsSettingsResponse> {
  return api.put('/api/v1/routing/settings', { body });
}

export function listRoutingRules(signal?: AbortSignal): Promise<RoutingRuleResponse[]> {
  return api.get('/api/v1/routing/rules', { signal });
}

export function createRoutingRule(body: CreateRoutingRuleBody): Promise<RoutingRuleResponse> {
  return api.post('/api/v1/routing/rules', { body });
}

export function updateRoutingRule(
  id: string,
  body: UpdateRoutingRuleBody,
): Promise<RoutingRuleResponse> {
  return api.patch('/api/v1/routing/rules/{id}', { path: { id }, body });
}

export async function deleteRoutingRule(id: string): Promise<void> {
  await api.delete('/api/v1/routing/rules/{id}', { path: { id } });
}

export function reorderRoutingRules(ruleIds: string[]): Promise<RoutingRuleResponse[]> {
  return api.put('/api/v1/routing/rules/reorder', { body: { rule_ids: ruleIds } });
}

export function evaluateRouting(
  body: EvaluateRoutingBody,
  signal?: AbortSignal,
): Promise<EvaluateRoutingResponse> {
  return api.post('/api/v1/routing/evaluate', { body, signal });
}

export function previewRoutingReconcile(
  query?: ReconcilePreviewQuery,
  signal?: AbortSignal,
): Promise<ReconcileItemPreviewResponse[]> {
  return api.get('/api/v1/routing/reconcile/preview', { query, signal });
}

export function applyRoutingReconcile(
  body: ReconcileApplyBody,
): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/routing/reconcile/apply', { body });
}

/**
 * Live Sonarr (v3/v4) and Radarr (v3/v4/v5) Phase-1 migration API client.
 *
 * Requires an interactive Admin web-cookie session (`system.settings` + `system.users`);
 * API keys and mobile tokens are rejected by the server. Source API keys are sent once
 * per request and never stored in browser storage or the database.
 */
import { api, type Schema } from '@/lib/http';

export type ArrSourceKindDto = Schema<'ArrSourceKindDto'>;
export type ArrConflictPolicyDto = Schema<'ArrConflictPolicyDto'>;
export type ArrCutoverModeDto = Schema<'ArrCutoverModeDto'>;
export type ArrMigrationScopeDto = Schema<'ArrMigrationScopeDto'>;
export type ArrRootFolderMappingBody = Schema<'ArrRootFolderMappingBody'>;
export type ArrInspectBody = Schema<'ArrInspectBody'>;
export type ArrMigrationPlanBody = Schema<'ArrMigrationPlanBody'>;
export type ArrInspectResponseDto = Schema<'ArrInspectResponseDto'>;
export type ArrMigrationPreviewDto = Schema<'ArrMigrationPreviewDto'>;
export type ArrMigrationStartResponseDto = Schema<'ArrMigrationStartResponseDto'>;
export type ArrMigrationEntityDiffDto = Schema<'ArrMigrationEntityDiffDto'>;
export type ArrPhase2InfraCountsDto = Schema<'ArrPhase2InfraCountsDto'>;
export type ArrRootFolderDto = Schema<'ArrRootFolderDto'>;

export function inspectArrSource(body: ArrInspectBody): Promise<ArrInspectResponseDto> {
  return api.post('/api/v1/system/migrations/arr/inspect', { body });
}

export function previewArrMigration(body: ArrMigrationPlanBody): Promise<ArrMigrationPreviewDto> {
  return api.post('/api/v1/system/migrations/arr/preview', { body });
}

export function startArrMigration(body: ArrMigrationPlanBody): Promise<ArrMigrationStartResponseDto> {
  return api.post('/api/v1/system/migrations/arr/start', { body });
}

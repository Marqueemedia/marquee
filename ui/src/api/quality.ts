/**
 * Quality definitions, profiles, custom formats, release/delay profiles, sync sources.
 */
import { apiFetch } from '@/lib/api';
import { api, type Schema } from '@/lib/http';

export type QualityDefinitionResponse = Schema<'QualityDefinitionResponse'>;
export type UpdateQualityDefinitionBody = Schema<'UpdateQualityDefinitionBody'>;
export type ApplySizePresetBody = Schema<'ApplySizePresetBody'>;
export type QualityProfileResponse = Schema<'QualityProfileResponse'>;
export type SaveQualityProfileBody = Schema<'SaveQualityProfileBody'>;
export type QualityTierConfig = Schema<'QualityTierConfig'>;
export type SimpleProfileConfig = Schema<'SimpleProfileConfig'>;
export type ProfileMode = Schema<'ProfileMode'>;
export type CustomFormatResponse = Schema<'CustomFormatResponse'>;
export type SaveCustomFormatBody = Schema<'SaveCustomFormatBody'>;
export type FormatCondition = Schema<'FormatCondition'>;
export type ReleaseProfileResponse = Schema<'ReleaseProfileResponse'>;
export type SaveReleaseProfileBody = Schema<'SaveReleaseProfileBody'>;
export type DelayProfileResponse = Schema<'DelayProfileResponse'>;
export type SaveDelayProfileBody = Schema<'SaveDelayProfileBody'>;
export type ProfileSyncSourceResponse = Schema<'ProfileSyncSourceResponse'>;
export type SaveProfileSyncSourceBody = Schema<'SaveProfileSyncSourceBody'>;
export type EvaluateReleaseBody = Schema<'EvaluateReleaseBody'>;
export type ReleaseEvaluation = Schema<'ReleaseEvaluation'>;
export type ParsedRelease = Schema<'ParsedRelease'>;
export type MatchedFormat = Schema<'MatchedFormat'>;
export type AnimeSimplePreset = Schema<'AnimeSimplePreset'>;
export type SimulateProfileBody = Schema<'SimulateProfileBody'>;
export type SimulationResponse = Schema<'SimulationResponse'>;
export type ProfileOutcomeSummary = Schema<'ProfileOutcomeSummary'>;
export type SimulatedReleaseVerdict = Schema<'SimulatedReleaseVerdict'>;
export type BadGroupsFeed = Schema<'BadGroupsFeed'>;
export type UpdateBadGroupsFeedBody = Schema<'UpdateBadGroupsFeedBody'>;
export type DirectImportBody = Schema<'DirectImportBody'>;
export type CatalogQueryBody = Schema<'CatalogQueryBody'>;
export type CatalogProfileEntryResponse = Schema<'CatalogProfileEntryResponse'>;
export type CatalogImportBody = Schema<'CatalogImportBody'>;
export type CatalogImportResponse = Schema<'CatalogImportResponse'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;

export interface SimpleStageDef {
  id: string;
  label: string;
  short_label: string;
  hint: string;
  canonical: string;
  tiers: string[];
  group?: string | null;
}

export interface SimpleStarterPreset {
  id: string;
  label: string;
  desc: string;
  start_stage: string;
  target_stage: string;
}

export interface SimpleQuickFillTemplate {
  name: string;
  media: string;
  preset: string;
}

export interface SimpleAnimePresetDef {
  id: string;
  name: string;
  description: string;
  recommended_cutoff: string;
  start_stage: string;
  target_stage: string;
  config: SimpleProfileConfig;
}

export interface SimpleSizeTierDef {
  name: string;
  min_mb_per_min: number;
  max_mb_per_min: number | null;
}

export interface SimpleSizeStrategyDef {
  key: string;
  name: string;
  badge: string;
  tagline: string;
  tiers: SimpleSizeTierDef[];
}

export interface SimpleCatalog {
  version: number;
  movie_stages: SimpleStageDef[];
  tv_stages: SimpleStageDef[];
  movie_presets: SimpleStarterPreset[];
  tv_presets: SimpleStarterPreset[];
  quick_fill_templates: SimpleQuickFillTemplate[];
  anime_presets: SimpleAnimePresetDef[];
  size_strategies: SimpleSizeStrategyDef[];
}

export interface QualitySyncSettingsResponse {
  github_token_configured: boolean;
}

export interface UpdateQualitySyncSettingsBody {
  github_token?: string | null;
  clear_github_token?: boolean;
}

export type SyncSourceWithPolicy = ProfileSyncSourceResponse & {
  selected_profiles?: string[];
  last_etag?: string | null;
  sync_policy?: string;
};

export type SaveSyncSourceWithPolicy = SaveProfileSyncSourceBody & {
  selected_profiles?: string[];
  sync_policy?: 'overwrite' | 'custom_formats_only' | 'preserve_local_scores';
};

// ── Definitions ──────────────────────────────────────────────────────────

export function listQualityDefinitions(): Promise<QualityDefinitionResponse[]> {
  return api.get('/api/v1/quality/definitions');
}

export function updateQualityDefinition(
  id: string,
  body: UpdateQualityDefinitionBody,
): Promise<QualityDefinitionResponse> {
  return api.patch('/api/v1/quality/definitions/{id}', { path: { id }, body });
}

/** Applies a size preset to all definitions and returns the updated set. */
export function applyQualitySizePreset(body: ApplySizePresetBody): Promise<QualityDefinitionResponse[]> {
  return api.post('/api/v1/quality/definitions/preset', { body });
}

// ── Profiles ─────────────────────────────────────────────────────────────

export function listQualityProfiles(): Promise<QualityProfileResponse[]> {
  return api.get('/api/v1/quality/profiles');
}

export function getQualityProfile(id: string): Promise<QualityProfileResponse> {
  return api.get('/api/v1/quality/profiles/{id}', { path: { id } });
}

export function createQualityProfile(body: SaveQualityProfileBody): Promise<QualityProfileResponse> {
  return api.post('/api/v1/quality/profiles', { body });
}

export function updateQualityProfile(id: string, body: SaveQualityProfileBody): Promise<QualityProfileResponse> {
  return api.patch('/api/v1/quality/profiles/{id}', { path: { id }, body });
}

export async function deleteQualityProfile(id: string): Promise<void> {
  await api.delete('/api/v1/quality/profiles/{id}', { path: { id } });
}

export function cloneProfileToAdvanced(
  id: string,
  name?: string,
): Promise<QualityProfileResponse> {
  return apiFetch<QualityProfileResponse>(
    `/api/v1/quality/profiles/${encodeURIComponent(id)}/clone-advanced`,
    {
      method: 'POST',
      body: JSON.stringify(name ? { name } : {}),
    },
  );
}

export function getSimpleCatalog(): Promise<SimpleCatalog> {
  return apiFetch<SimpleCatalog>('/api/v1/quality/simple-catalog');
}

// ── Custom formats ───────────────────────────────────────────────────────

export function listCustomFormats(): Promise<CustomFormatResponse[]> {
  return api.get('/api/v1/quality/formats');
}

export function getCustomFormat(id: string): Promise<CustomFormatResponse> {
  return api.get('/api/v1/quality/formats/{id}', { path: { id } });
}

export function createCustomFormat(body: SaveCustomFormatBody): Promise<CustomFormatResponse> {
  return api.post('/api/v1/quality/formats', { body });
}

export function updateCustomFormat(id: string, body: SaveCustomFormatBody): Promise<CustomFormatResponse> {
  return api.patch('/api/v1/quality/formats/{id}', { path: { id }, body });
}

export async function deleteCustomFormat(id: string): Promise<void> {
  await api.delete('/api/v1/quality/formats/{id}', { path: { id } });
}

// ── Release profiles ─────────────────────────────────────────────────────

export function listReleaseProfiles(): Promise<ReleaseProfileResponse[]> {
  return api.get('/api/v1/quality/release-profiles');
}

export function getReleaseProfile(id: string): Promise<ReleaseProfileResponse> {
  return api.get('/api/v1/quality/release-profiles/{id}', { path: { id } });
}

export function createReleaseProfile(body: SaveReleaseProfileBody): Promise<ReleaseProfileResponse> {
  return api.post('/api/v1/quality/release-profiles', { body });
}

export function updateReleaseProfile(id: string, body: SaveReleaseProfileBody): Promise<ReleaseProfileResponse> {
  return api.patch('/api/v1/quality/release-profiles/{id}', { path: { id }, body });
}

export async function deleteReleaseProfile(id: string): Promise<void> {
  await api.delete('/api/v1/quality/release-profiles/{id}', { path: { id } });
}

// ── Delay profiles ───────────────────────────────────────────────────────

export function listDelayProfiles(): Promise<DelayProfileResponse[]> {
  return api.get('/api/v1/quality/delay-profiles');
}

export function getDelayProfile(id: string): Promise<DelayProfileResponse> {
  return api.get('/api/v1/quality/delay-profiles/{id}', { path: { id } });
}

export function createDelayProfile(body: SaveDelayProfileBody): Promise<DelayProfileResponse> {
  return api.post('/api/v1/quality/delay-profiles', { body });
}

export function updateDelayProfile(id: string, body: SaveDelayProfileBody): Promise<DelayProfileResponse> {
  return api.patch('/api/v1/quality/delay-profiles/{id}', { path: { id }, body });
}

export async function deleteDelayProfile(id: string): Promise<void> {
  await api.delete('/api/v1/quality/delay-profiles/{id}', { path: { id } });
}

// ── Profile sync sources (TRaSH / remote) ────────────────────────────────

export function listSyncSources(): Promise<SyncSourceWithPolicy[]> {
  return api.get('/api/v1/quality/sync-sources');
}

export function createSyncSource(body: SaveSyncSourceWithPolicy): Promise<SyncSourceWithPolicy> {
  return apiFetch<SyncSourceWithPolicy>('/api/v1/quality/sync-sources', {
    method: 'POST',
    body: JSON.stringify(body),
  });
}

export function updateSyncSource(
  id: string,
  body: SaveSyncSourceWithPolicy,
): Promise<SyncSourceWithPolicy> {
  return apiFetch<SyncSourceWithPolicy>(
    `/api/v1/quality/sync-sources/${encodeURIComponent(id)}`,
    {
      method: 'PATCH',
      body: JSON.stringify(body),
    },
  );
}

export function getQualitySyncSettings(): Promise<QualitySyncSettingsResponse> {
  return apiFetch<QualitySyncSettingsResponse>('/api/v1/quality/sync-settings');
}

export function updateQualitySyncSettings(
  body: UpdateQualitySyncSettingsBody,
): Promise<QualitySyncSettingsResponse> {
  return apiFetch<QualitySyncSettingsResponse>('/api/v1/quality/sync-settings', {
    method: 'PUT',
    body: JSON.stringify(body),
  });
}

export async function deleteSyncSource(id: string): Promise<void> {
  await api.delete('/api/v1/quality/sync-sources/{id}', { path: { id } });
}

/** Enqueues a sync from the given source. 202 → `{ job_id }`. */
export function runSyncSource(id: string): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/quality/sync-sources/{id}/run', { path: { id } });
}

// ── Evaluate, Simulate, Presets & Catalog ────────────────────────────────

/** Dry-runs the parser + scorer for a release title against a profile. */
export function evaluateRelease(body: EvaluateReleaseBody): Promise<ReleaseEvaluation> {
  return api.post('/api/v1/quality/evaluate', { body });
}

export function listCanonicalTiers(): Promise<string[]> {
  return api.get('/api/v1/quality/tiers');
}

export function listAnimePresets(): Promise<AnimeSimplePreset[]> {
  return api.get('/api/v1/quality/anime-presets');
}

export function simulateQualityProfile(body: SimulateProfileBody): Promise<SimulationResponse> {
  return api.post('/api/v1/quality/simulate', { body });
}

export function listQualityCatalog(body: CatalogQueryBody): Promise<CatalogProfileEntryResponse[]> {
  return api.post('/api/v1/quality/catalog', { body });
}

export function importQualityCatalog(body: CatalogImportBody): Promise<CatalogImportResponse> {
  return api.post('/api/v1/quality/catalog/import', { body });
}

export function importRawQualityPayload(body: DirectImportBody): Promise<CatalogImportResponse> {
  return api.post('/api/v1/quality/import', { body });
}

// ── Community Bad Release Groups Feed ────────────────────────────────────

export function getBadGroupsFeed(): Promise<BadGroupsFeed> {
  return api.get('/api/v1/quality/bad-groups');
}

export function updateBadGroupsFeed(body: UpdateBadGroupsFeedBody): Promise<BadGroupsFeed> {
  return api.put('/api/v1/quality/bad-groups', { body });
}

export function refreshBadGroupsFeed(): Promise<BadGroupsFeed> {
  return api.post('/api/v1/quality/bad-groups/refresh');
}

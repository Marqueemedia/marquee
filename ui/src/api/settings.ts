/**
 * Instance settings: general, auth, automation, outbound email (SMTP), and metadata providers.
 */
import { api, type Schema } from '@/lib/http';

export type GeneralSettingsDto = Schema<'GeneralSettingsDto'>;
export type UpdateGeneralSettingsBody = Schema<'UpdateGeneralSettingsBody'>;
export type ObservedProxyHeadersDto = Schema<'ObservedProxyHeadersDto'>;
export type ProxyDiagnosticsResponse = Schema<'ProxyDiagnosticsResponse'>;
export type AuthSettingsResponse = Schema<'AuthSettingsResponse'>;
export type UpdateAuthSettingsBody = Schema<'UpdateAuthSettingsBody'>;
export type OidcPublicConfigDto = Schema<'OidcPublicConfigDto'>;
export type PlexAuthConfigDto = Schema<'PlexAuthConfigDto'>;
export type JellyfinAuthConfigDto = Schema<'JellyfinAuthConfigDto'>;
export type ForwardAuthConfigDto = Schema<'ForwardAuthConfigDto'>;
export type TestOidcDiscoveryBody = Schema<'TestOidcDiscoveryBody'>;
export type TestOidcDiscoveryResponse = Schema<'TestOidcDiscoveryResponse'>;
export type TestJellyfinAuthBody = Schema<'TestJellyfinAuthBody'>;
export type TestJellyfinAuthResponse = Schema<'TestJellyfinAuthResponse'>;
export type AutomationSettingsDto = Schema<'AutomationSettingsDto'>;
export type UpdateAutomationSettingsBody = Schema<'UpdateAutomationSettingsBody'>;
export type SmtpEncryption = Schema<'SmtpEncryption'>;
export type EmailSettingsResponse = Schema<'EmailSettingsResponse'>;
export type UpdateEmailSettingsBody = Schema<'UpdateEmailSettingsBody'>;
export type TestEmailSettingsBody = Schema<'TestEmailSettingsBody'>;
export type TestEmailSettingsResponse = Schema<'TestEmailSettingsResponse'>;
export type MetadataSettingsResponse = Schema<'MetadataSettingsResponse'>;
export type UpdateMetadataSettingsBody = Schema<'UpdateMetadataSettingsBody'>;
export type TestTmdbBody = Schema<'TestTmdbBody'>;
export type TmdbTestOutcome = Schema<'TmdbTestOutcome'>;
export type TestTvdbBody = Schema<'TestTvdbBody'>;
export type TvdbTestOutcome = Schema<'TvdbTestOutcome'>;
export type TvMazeTestResponse = Schema<'TvMazeTestResponse'>;
export type MdbListTestOutcome = Schema<'MdbListTestOutcome'>;
export type TestTraktBody = Schema<'TestTraktBody'>;
export type TraktTestOutcome = Schema<'TraktTestOutcome'>;
export type ExternalServerUserResponse = Schema<'ExternalServerUserResponse'>;
export type ExternalLinkedUserResponse = Schema<'ExternalLinkedUserResponse'>;
export type MarqueeUserOptionResponse = Schema<'MarqueeUserOptionResponse'>;
export type ExternalAuthUsersResponse = Schema<'ExternalAuthUsersResponse'>;
export type GrantExternalUserBody = Schema<'GrantExternalUserBody'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;

export function getGeneralSettings(): Promise<GeneralSettingsDto> {
  return api.get('/api/v1/settings/general');
}

export function putGeneralSettings(body: UpdateGeneralSettingsBody): Promise<GeneralSettingsDto> {
  return api.put('/api/v1/settings/general', { body });
}

export function getProxyDiagnostics(): Promise<ProxyDiagnosticsResponse> {
  return api.get('/api/v1/settings/general/proxy-diagnostics');
}

export function getAuthSettings(): Promise<AuthSettingsResponse> {
  return api.get('/api/v1/settings/auth');
}

export function putAuthSettings(body: UpdateAuthSettingsBody): Promise<AuthSettingsResponse> {
  return api.put('/api/v1/settings/auth', { body });
}

export function testOidcDiscovery(body: TestOidcDiscoveryBody): Promise<TestOidcDiscoveryResponse> {
  return api.post('/api/v1/settings/auth/oidc/test', { body });
}

export function testJellyfinAuth(body: TestJellyfinAuthBody): Promise<TestJellyfinAuthResponse> {
  return api.post('/api/v1/settings/auth/jellyfin/test', { body });
}

export function listPlexAuthUsers(body?: {
  discovery_token?: string | null;
  machine_id?: string | null;
}): Promise<ExternalAuthUsersResponse> {
  return api.post('/api/v1/settings/auth/plex/users', { body: body ?? null });
}

export function listJellyfinAuthUsers(query?: {
  media_server_id?: string | number | null;
}): Promise<ExternalAuthUsersResponse> {
  return api.get('/api/v1/settings/auth/jellyfin/users', {
    query: query?.media_server_id != null ? { media_server_id: String(query.media_server_id) } : undefined,
  });
}

export function grantExternalAuthUser(
  provider: 'plex' | 'jellyfin' | 'emby',
  body: GrantExternalUserBody,
): Promise<ExternalLinkedUserResponse> {
  return api.post('/api/v1/settings/auth/providers/{provider}/users/grant', {
    path: { provider },
    body,
  });
}

export async function revokeExternalAuthUser(
  provider: 'plex' | 'jellyfin' | 'emby',
  externalId: string,
): Promise<void> {
  await api.delete('/api/v1/settings/auth/providers/{provider}/users/{external_id}', {
    path: { provider, external_id: externalId },
  });
}

export function getAutomationSettings(): Promise<AutomationSettingsDto> {
  return api.get('/api/v1/settings/automation');
}

export function putAutomationSettings(body: UpdateAutomationSettingsBody): Promise<AutomationSettingsDto> {
  return api.put('/api/v1/settings/automation', { body });
}

export function getEmailSettings(): Promise<EmailSettingsResponse> {
  return api.get('/api/v1/settings/email');
}

export function putEmailSettings(body: UpdateEmailSettingsBody): Promise<EmailSettingsResponse> {
  return api.put('/api/v1/settings/email', { body });
}

export function testEmailSettings(body: TestEmailSettingsBody): Promise<TestEmailSettingsResponse> {
  return api.post('/api/v1/settings/email/test', { body, timeoutMs: 30_000 });
}

export function getMetadataSettings(): Promise<MetadataSettingsResponse> {
  return api.get('/api/v1/settings/metadata');
}

export function putMetadataSettings(body: UpdateMetadataSettingsBody): Promise<MetadataSettingsResponse> {
  return api.put('/api/v1/settings/metadata', { body });
}

/** Tests TMDB credentials; omit `body` to test the saved key. */
export function testTmdb(body?: TestTmdbBody | null): Promise<TmdbTestOutcome> {
  return api.post('/api/v1/settings/metadata/tmdb/test', { body: body ?? null });
}

/** Tests TVDB credentials; omit `body` to test the saved key. */
export function testTvdb(body?: TestTvdbBody | null): Promise<TvdbTestOutcome> {
  return api.post('/api/v1/settings/metadata/tvdb/test', { body: body ?? null });
}

export function testTvMaze(): Promise<TvMazeTestResponse> {
  return api.post('/api/v1/settings/metadata/tvmaze/test');
}

/** Enqueues a refresh of the anime ID mapping database. 202 → `{ job_id }`. */
export function syncAnimeMappings(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/settings/metadata/anime/sync-mappings');
}

/** Enqueues a sync of IMDb ratings from IMDb's public non-commercial dataset. 202 → `{ job_id }`. */
export function syncImdbRatings(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/settings/metadata/imdb-ratings/sync');
}

/** Tests MDBList API key; omit `body` to test the saved key. */
export function testMdbList(body?: TestTmdbBody | null): Promise<MdbListTestOutcome> {
  return api.post('/api/v1/settings/metadata/mdblist/test', { body: body ?? null });
}

/** Enqueues a quota-safe sync of MDBList aggregated ratings. 202 → `{ job_id }`. */
export function syncMdbListRatings(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/settings/metadata/mdblist-ratings/sync');
}

/** Tests Trakt Client ID / Secret connectivity; omit `body` to test saved credentials. */
export function testTrakt(body?: TestTraktBody | null): Promise<TraktTestOutcome> {
  return api.post('/api/v1/settings/metadata/trakt/test', { body: body ?? null });
}

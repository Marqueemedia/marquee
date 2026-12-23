/**
 * Media servers (Plex/Jellyfin/Emby/Silo) and notification channels.
 */
import { api, type Schema } from '@/lib/http';

export type MediaServerResponse = Schema<'MediaServerResponse'>;
export type SaveMediaServerBody = Schema<'SaveMediaServerBody'>;
export type MediaServerType = Schema<'MediaServerType'>;
export type MediaServerEvent = Schema<'MediaServerEvent'>;
export type MediaServerTestResult = Schema<'MediaServerTestResult'>;
export type RemoteLibraryInfo = Schema<'RemoteLibraryInfo'>;
export type PathMapping = Schema<'PathMapping'>;
export type RefreshMediaServerBody = Schema<'RefreshMediaServerBody'>;
export type MediaServerRefreshOutcomeResponse = Schema<'MediaServerRefreshOutcomeResponse'>;
export type PlexPinResponse = Schema<'PlexPinResponse'>;
export type PlexDiscoveryPollResponse = Schema<'PlexDiscoveryPollResponse'>;
export type DiscoveredPlexServer = Schema<'DiscoveredPlexServer'>;
export type DiscoveredPlexConnection = Schema<'DiscoveredPlexConnection'>;

export type NotificationChannelResponse = Schema<'NotificationChannelResponse'>;
export type SaveNotificationChannelBody = Schema<'SaveNotificationChannelBody'>;
export type NotificationChannelType = Schema<'NotificationChannelType'>;
export type ChannelPublicConfig = Schema<'ChannelPublicConfig'>;
export type ChannelSecretBody = Schema<'ChannelSecretBody'>;

// ── Media servers ────────────────────────────────────────────────────────

export function listMediaServers(): Promise<MediaServerResponse[]> {
  return api.get('/api/v1/media-servers');
}

export function getMediaServer(id: string): Promise<MediaServerResponse> {
  return api.get('/api/v1/media-servers/{id}', { path: { id } });
}

export function createMediaServer(body: SaveMediaServerBody): Promise<MediaServerResponse> {
  return api.post('/api/v1/media-servers', { body });
}

export function updateMediaServer(id: string, body: SaveMediaServerBody): Promise<MediaServerResponse> {
  return api.patch('/api/v1/media-servers/{id}', { path: { id }, body });
}

export async function deleteMediaServer(id: string): Promise<void> {
  await api.delete('/api/v1/media-servers/{id}', { path: { id } });
}

export function testMediaServer(id: string): Promise<MediaServerTestResult> {
  return api.post('/api/v1/media-servers/{id}/test', { path: { id } });
}

/** Tests connection settings before saving (also discovers remote libraries). */
export function testUnsavedMediaServer(body: SaveMediaServerBody): Promise<MediaServerTestResult> {
  return api.post('/api/v1/media-servers/test', { body });
}

/** Triggers a library refresh on one server (optionally scoped to a path/section). */
export function refreshMediaServer(
  id: string,
  body?: RefreshMediaServerBody | null,
): Promise<MediaServerRefreshOutcomeResponse> {
  return api.post('/api/v1/media-servers/{id}/refresh', { path: { id }, body: body ?? null });
}

export function refreshAllMediaServers(
  body?: RefreshMediaServerBody | null,
): Promise<MediaServerRefreshOutcomeResponse[]> {
  return api.post('/api/v1/media-servers/refresh-all', { body: body ?? null });
}

/** Starts a plex.tv PIN to discover servers/tokens; open the returned auth URL, then poll. */
export function startPlexPin(): Promise<PlexPinResponse> {
  return api.post('/api/v1/media-servers/plex/pin');
}

export function pollPlexPin(pinId: number): Promise<PlexDiscoveryPollResponse> {
  return api.post('/api/v1/media-servers/plex/pin/{pin_id}', { path: { pin_id: pinId } });
}

// ── Notification channels ────────────────────────────────────────────────

export function listNotificationChannels(): Promise<NotificationChannelResponse[]> {
  return api.get('/api/v1/notifications');
}

export function getNotificationChannel(id: string): Promise<NotificationChannelResponse> {
  return api.get('/api/v1/notifications/{id}', { path: { id } });
}

export function createNotificationChannel(body: SaveNotificationChannelBody): Promise<NotificationChannelResponse> {
  return api.post('/api/v1/notifications', { body });
}

export function updateNotificationChannel(
  id: string,
  body: SaveNotificationChannelBody,
): Promise<NotificationChannelResponse> {
  return api.patch('/api/v1/notifications/{id}', { path: { id }, body });
}

export async function deleteNotificationChannel(id: string): Promise<void> {
  await api.delete('/api/v1/notifications/{id}', { path: { id } });
}

/** Sends a test notification; resolves on success (204), throws on failure. */
export async function testNotificationChannel(id: string): Promise<void> {
  await api.post('/api/v1/notifications/{id}/test', { path: { id }, timeoutMs: 130_000 });
}

/** Tests an unsaved notification channel configuration before saving. */
export async function testUnsavedNotificationChannel(body: SaveNotificationChannelBody): Promise<void> {
  await api.post('/api/v1/notifications/test', { body, timeoutMs: 130_000 });
}

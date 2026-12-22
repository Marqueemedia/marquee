/**
 * Per-user media watchlist bookmarks (local + Plex Discover, MDBList & Trakt Watchlist sync)
 * and self-service account linking for watchlist sync.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type WatchlistSource = Schema<'WatchlistSource'>;
export type WatchlistItemResponse = Schema<'WatchlistItemResponse'>;
export type PaginatedWatchlistItemResponse = Schema<'Paginated_WatchlistItemResponse'>;
export type AddWatchlistItemBody = Schema<'AddWatchlistItemBody'>;
export type MediaType = Schema<'MediaType'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;
export type PlexAccountLinkStatusResponse = Schema<'PlexAccountLinkStatusResponse'>;
export type PlexLinkPinResponse = Schema<'PlexLinkPinResponse'>;
export type PlexAccountLinkPollResponseDto = Schema<'PlexAccountLinkPollResponseDto'>;
export type MdbListAccountLinkStatusResponse = Schema<'MdbListAccountLinkStatusResponse'>;
export type UpdateAccountMdbListBody = Schema<'UpdateAccountMdbListBody'>;
export type TraktAccountLinkStatusResponse = Schema<'TraktAccountLinkStatusResponse'>;
export type TraktDeviceLinkStartResponse = Schema<'TraktDeviceLinkStartResponse'>;
export type TraktDeviceLinkPollResponse = Schema<'TraktDeviceLinkPollResponse'>;
export type UpdateAccountTraktBody = Schema<'UpdateAccountTraktBody'>;

export type ListWatchlistQuery = NonNullable<QueryParams<Operation<'/api/v1/watchlist', 'get'>>>;

export function listWatchlist(
  query?: ListWatchlistQuery,
  signal?: AbortSignal,
): Promise<PaginatedWatchlistItemResponse> {
  return api.get('/api/v1/watchlist', { query, signal });
}

export function addWatchlistItem(body: AddWatchlistItemBody): Promise<WatchlistItemResponse> {
  return api.post('/api/v1/watchlist', { body });
}

export async function removeWatchlistItem(mediaType: MediaType, tmdbId: number): Promise<void> {
  await api.delete('/api/v1/watchlist/{media_type}/{tmdb_id}', {
    path: { media_type: mediaType, tmdb_id: tmdbId },
  });
}

export function syncPlexWatchlist(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/watchlist/sync');
}

export function getAccountPlexStatus(
  signal?: AbortSignal,
): Promise<PlexAccountLinkStatusResponse> {
  return api.get('/api/v1/account/plex', { signal });
}

export function startAccountPlexLink(): Promise<PlexLinkPinResponse> {
  return api.post('/api/v1/account/plex/start');
}

export function pollAccountPlexLink(pinId: number): Promise<PlexAccountLinkPollResponseDto> {
  return api.post('/api/v1/account/plex/poll', { body: { pin_id: pinId } });
}

export async function unlinkAccountPlex(): Promise<void> {
  await api.delete('/api/v1/account/plex');
}

export function getAccountMdbListStatus(
  signal?: AbortSignal,
): Promise<MdbListAccountLinkStatusResponse> {
  return api.get('/api/v1/account/mdblist', { signal });
}

export function putAccountMdbList(
  body: UpdateAccountMdbListBody,
): Promise<MdbListAccountLinkStatusResponse> {
  return api.put('/api/v1/account/mdblist', { body });
}

export async function unlinkAccountMdbList(): Promise<void> {
  await api.delete('/api/v1/account/mdblist');
}

export function syncMdbListWatchlist(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/account/mdblist/sync');
}

export function getAccountTraktStatus(
  signal?: AbortSignal,
): Promise<TraktAccountLinkStatusResponse> {
  return api.get('/api/v1/account/trakt', { signal });
}

export function startAccountTraktLink(): Promise<TraktDeviceLinkStartResponse> {
  return api.post('/api/v1/account/trakt/start');
}

export function pollAccountTraktLink(pollId: string): Promise<TraktDeviceLinkPollResponse> {
  return api.post('/api/v1/account/trakt/poll', { body: { poll_id: pollId } });
}

export function putAccountTrakt(
  body: UpdateAccountTraktBody,
): Promise<TraktAccountLinkStatusResponse> {
  return api.put('/api/v1/account/trakt', { body });
}

export async function unlinkAccountTrakt(): Promise<void> {
  await api.delete('/api/v1/account/trakt');
}

export function syncTraktWatchlist(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/account/trakt/sync');
}

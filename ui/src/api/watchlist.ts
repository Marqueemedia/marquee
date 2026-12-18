/**
 * Per-user media watchlist bookmarks (local + future Plex sync).
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type WatchlistSource = Schema<'WatchlistSource'>;
export type WatchlistItemResponse = Schema<'WatchlistItemResponse'>;
export type PaginatedWatchlistItemResponse = Schema<'Paginated_WatchlistItemResponse'>;
export type AddWatchlistItemBody = Schema<'AddWatchlistItemBody'>;
export type MediaType = Schema<'MediaType'>;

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

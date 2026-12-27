/**
 * Media catalog: items, lookup/add, genres, anime mappings, episodes, collections, files.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type MediaType = Schema<'MediaType'>;
export type SeriesType = Schema<'SeriesType'>;
export type EpisodeOrdering = Schema<'EpisodeOrdering'>;
export type MediaItemSummaryResponse = Schema<'MediaItemSummaryResponse'>;
export type MediaItemSummaryPage = Schema<'Paginated_MediaItemSummaryResponse'>;
export type MediaItemDetailResponse = Schema<'MediaItemDetailResponse'>;
export type MovieDetailsResponse = Schema<'MovieDetailsResponse'>;
export type SeriesDetailsResponse = Schema<'SeriesDetailsResponse'>;
export type SeasonWithEpisodesResponse = Schema<'SeasonWithEpisodesResponse'>;
export type EpisodeResponse = Schema<'EpisodeResponse'>;
export type MediaFileResponse = Schema<'MediaFileResponse'>;
export type MediaAliasDto = Schema<'MediaAliasDto'>;
export type ExternalIdDto = Schema<'ExternalIdDto'>;
export type MediaLookupResult = Schema<'MediaLookupResult'>;
export type UnmatchedItemResponse = Schema<'UnmatchedItemResponse'>;
export type UnmatchedFileResponse = Schema<'UnmatchedFileResponse'>;
export type UnmatchedSummaryResponse = Schema<'UnmatchedSummaryResponse'>;
export type RematchMediaBody = Schema<'RematchMediaBody'>;
export type AssignFileEpisodesBody = Schema<'AssignFileEpisodesBody'>;
export type UpsertMovieBody = Schema<'UpsertMovieBody'>;
export type UpsertSeriesBody = Schema<'UpsertSeriesBody'>;
export type UpdateMediaItemBody = Schema<'UpdateMediaItemBody'>;
export type UpsertSeasonBody = Schema<'UpsertSeasonBody'>;
export type UpsertEpisodeBody = Schema<'UpsertEpisodeBody'>;
export type GenreResponse = Schema<'GenreResponse'>;
export type MediaCreditResponse = Schema<'MediaCreditResponse'>;
export type AnimeMappingResponse = Schema<'AnimeMappingResponse'>;
export type SyncEpisodesBody = Schema<'SyncEpisodesBody'>;
export type EpisodeSyncResponse = Schema<'EpisodeSyncResponse'>;
export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;
export type CollectionSummaryResponse = Schema<'CollectionSummaryResponse'>;
export type CollectionSummaryPage = Schema<'Paginated_CollectionSummaryResponse'>;
export type CollectionDetailResponse = Schema<'CollectionDetailResponse'>;
export type CollectionPartResponse = Schema<'CollectionPartResponse'>;
export type UpsertCollectionBody = Schema<'UpsertCollectionBody'>;
export type UpsertCollectionPartBody = Schema<'UpsertCollectionPartBody'>;
export type UpdateCollectionBody = Schema<'UpdateCollectionBody'>;

export type MediaListQuery = NonNullable<QueryParams<Operation<'/api/v1/media', 'get'>>>;
export type MediaLookupQuery = NonNullable<QueryParams<Operation<'/api/v1/media/lookup', 'get'>>>;
export type AnimeMappingQuery = NonNullable<QueryParams<Operation<'/api/v1/media/anime-mappings', 'get'>>>;
export type CollectionListQuery = NonNullable<QueryParams<Operation<'/api/v1/collections', 'get'>>>;

// ── Items ────────────────────────────────────────────────────────────────

export function listMedia(query?: MediaListQuery, signal?: AbortSignal): Promise<MediaItemSummaryPage> {
  return api.get('/api/v1/media', { query, signal });
}

export function getMedia(id: string, signal?: AbortSignal): Promise<MediaItemDetailResponse> {
  return api.get('/api/v1/media/{id}', { path: { id }, signal });
}

/** Deletes a media item and all of its version targets from the library. */
export async function deleteMedia(
  id: string,
  options?: { deleteFiles?: boolean; addImportExclusion?: boolean },
): Promise<void> {
  await api.delete('/api/v1/media/{id}', {
    path: { id },
    query: {
      delete_files: options?.deleteFiles,
      add_import_exclusion: options?.addImportExclusion,
    },
  });
}

/** Searches local catalog + TMDB/TVDB. Entries with `local_media_item_id` already exist locally. */
export function lookupMedia(query: MediaLookupQuery, signal?: AbortSignal): Promise<MediaLookupResult[]> {
  return api.get('/api/v1/media/lookup', { query, signal });
}

/** Adds (or updates) a movie in the catalog. */
export function upsertMovie(body: UpsertMovieBody): Promise<MediaItemDetailResponse> {
  return api.post('/api/v1/media/movies', { body });
}

/** Adds (or updates) a series/anime in the catalog. */
export function upsertSeries(body: UpsertSeriesBody): Promise<MediaItemDetailResponse> {
  return api.post('/api/v1/media/series', { body });
}

/** Updates an existing media item in-place by ID without altering metadata sync timestamps. */
export function updateMediaItem(
  id: string,
  body: UpdateMediaItemBody,
): Promise<MediaItemDetailResponse> {
  return api.patch('/api/v1/media/{id}', { path: { id }, body });
}

export function listGenres(): Promise<GenreResponse[]> {
  return api.get('/api/v1/media/genres');
}

export function getAnimeMappings(query: AnimeMappingQuery): Promise<AnimeMappingResponse[]> {
  return api.get('/api/v1/media/anime-mappings', { query });
}

export function syncEpisodes(id: string, body: SyncEpisodesBody): Promise<EpisodeSyncResponse> {
  return api.post('/api/v1/media/{id}/episodes/sync', { path: { id }, body });
}

/** Enqueues a disk rescan of one media item. 202 → `{ job_id }`. */
export function rescanMedia(id: string): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/media/{id}/rescan', { path: { id } });
}

/** Deletes a media file from disk (recycle-bin aware); returns the removed file row. */
export function deleteMediaFile(fileId: string): Promise<MediaFileResponse> {
  return api.delete('/api/v1/files/{id}', { path: { id: fileId } });
}

/** Lists unmatched scanned titles (no TMDB ID) and unlinked episode files. */
export function listUnmatched(query?: { library_id?: number | string }): Promise<UnmatchedSummaryResponse> {
  const parsedLibraryId =
    query?.library_id != null && query.library_id !== '' ? Number(query.library_id) : NaN;
  return api.get('/api/v1/library/unmatched', {
    query: Number.isFinite(parsedLibraryId) ? { library_id: parsedLibraryId } : undefined,
  });
}

/** Refreshes a media item's metadata (TMDB for movies; TheTVDB/TMDB for series & anime). */
export function refreshMediaMetadata(id: string): Promise<MediaItemDetailResponse> {
  return api.post('/api/v1/media/{id}/refresh-metadata', { path: { id }, timeoutMs: 120_000 });
}

/** Re-matches a media item to a different TMDB ID and immediately refreshes metadata. */
export function rematchMediaItem(id: string, body: RematchMediaBody): Promise<MediaItemDetailResponse> {
  return api.post('/api/v1/media/{id}/rematch', { path: { id }, body, timeoutMs: 120_000 });
}

/** Assigns a scanned series/anime media file to one or more episodes. */
export async function assignFileEpisodes(fileId: string, body: AssignFileEpisodesBody): Promise<void> {
  await api.post('/api/v1/files/{id}/assign-episodes', { path: { id: fileId }, body });
}

// ── Collections ──────────────────────────────────────────────────────────

export function listCollections(query?: CollectionListQuery, signal?: AbortSignal): Promise<CollectionSummaryPage> {
  return api.get('/api/v1/collections', { query, signal });
}

export function getCollection(id: string): Promise<CollectionDetailResponse> {
  return api.get('/api/v1/collections/{id}', { path: { id } });
}

export function upsertCollection(body: UpsertCollectionBody): Promise<CollectionDetailResponse> {
  return api.post('/api/v1/collections', { body });
}

export function updateCollection(id: string, body: UpdateCollectionBody): Promise<CollectionDetailResponse> {
  return api.patch('/api/v1/collections/{id}', { path: { id }, body });
}

/** Enqueues TMDB collection discovery & sync across all library movies. 202 → `{ job_id }`. */
export function syncCollections(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/collections/sync');
}

/** Refreshes a single collection and its parts directly from TMDB. */
export function syncCollection(id: string): Promise<CollectionDetailResponse> {
  return api.post('/api/v1/collections/{id}/sync', { path: { id }, timeoutMs: 60_000 });
}

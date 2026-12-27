/**
 * People, cast/crew credits, and TMDB filmographies cross-referenced with local libraries.
 */
import { api, toPositiveIntOrUndefined, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type MediaCreditResponse = Schema<'MediaCreditResponse'>;
export type PersonSearchResultResponse = Schema<'PersonSearchResultResponse'>;
export type LocalPersonSummaryResponse = Schema<'LocalPersonSummaryResponse'>;
export type PersonCreditItemResponse = Schema<'PersonCreditItemResponse'>;
export type PersonDetailResponse = Schema<'PersonDetailResponse'>;

export type PersonSearchQuery = NonNullable<QueryParams<Operation<'/api/v1/people/search', 'get'>>>;
export type LibraryPeopleQuery = NonNullable<QueryParams<Operation<'/api/v1/people/library', 'get'>>>;

/** Searches people across local catalog credits and TMDB. */
export function searchPeople(
  query: PersonSearchQuery,
  signal?: AbortSignal,
): Promise<PersonSearchResultResponse[]> {
  return api.get('/api/v1/people/search', { query, signal });
}

/** Lists people credited in local libraries (ordered by title count). */
export function listLibraryPeople(
  query?: LibraryPeopleQuery,
  signal?: AbortSignal,
): Promise<LocalPersonSummaryResponse[]> {
  return api.get('/api/v1/people/library', { query, signal });
}

/** Loads a person's biography and combined filmography cross-referenced against local libraries. */
export function getPersonDetail(
  tmdbId: number | string,
  signal?: AbortSignal,
): Promise<PersonDetailResponse> {
  const id = toPositiveIntOrUndefined(tmdbId);
  if (!id) {
    return Promise.reject(new Error('Invalid person ID'));
  }
  return api.get('/api/v1/people/{tmdb_id}', { path: { tmdb_id: id }, signal });
}

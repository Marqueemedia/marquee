/**
 * Dashboard, wanted lists, calendar and discover shelves.
 */
import { apiUrl } from '@/lib/api';
import { api, buildQuery, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type DashboardResponse = Schema<'DashboardResponse'>;
export type DashboardRecentActivityResponse = Schema<'DashboardRecentActivityResponse'>;
export type WantedListResponse = Schema<'WantedListResponse'>;
export type WantedItemResponse = Schema<'WantedItemResponse'>;
export type CalendarEntryResponse = Schema<'CalendarEntryResponse'>;
export type CalendarFeedTokenResponse = Schema<'CalendarFeedTokenResponse'>;
export type CalendarFeedTokenStatusResponse = Schema<'CalendarFeedTokenStatusResponse'>;
export type DiscoverEntryResponse = Schema<'DiscoverEntryResponse'>;
export type DiscoverShelfCatalogEntryResponse = Schema<'DiscoverShelfCatalogEntryResponse'>;
export type DiscoverDetailResponse = Schema<'DiscoverDetailResponse'>;
export type DiscoverCreditResponse = Schema<'DiscoverCreditResponse'>;
export type DiscoverSeasonSummaryResponse = Schema<'DiscoverSeasonSummaryResponse'>;
export type PersonalTasteResponse = Schema<'PersonalTasteResponse'>;
export type PersonalTasteShelfResponse = Schema<'PersonalTasteShelfResponse'>;
export type TasteShelfKindResponse = Schema<'TasteShelfKindResponse'>;
export type TmdbDiscoverEntry = Schema<'TmdbDiscoverEntry'>;

export type WantedQuery = NonNullable<QueryParams<Operation<'/api/v1/wanted/missing', 'get'>>>;
export type CalendarQuery = NonNullable<QueryParams<Operation<'/api/v1/calendar', 'get'>>>;
export type CalendarIcsQuery = NonNullable<QueryParams<Operation<'/api/v1/calendar/feed.ics', 'get'>>>;
export type DiscoverShelvesQuery = NonNullable<QueryParams<Operation<'/api/v1/discover/shelves', 'get'>>>;

export function getDashboard(signal?: AbortSignal): Promise<DashboardResponse> {
  return api.get('/api/v1/dashboard', { signal });
}

export function getWantedMissing(query?: WantedQuery, signal?: AbortSignal): Promise<WantedListResponse> {
  return api.get('/api/v1/wanted/missing', { query, signal });
}

export function getWantedCutoff(query?: WantedQuery, signal?: AbortSignal): Promise<WantedListResponse> {
  return api.get('/api/v1/wanted/cutoff', { query, signal });
}

export function getCalendar(query?: CalendarQuery, signal?: AbortSignal): Promise<CalendarEntryResponse[]> {
  return api.get('/api/v1/calendar', { query, signal });
}

export function getCalendarFeedToken(
  signal?: AbortSignal,
): Promise<CalendarFeedTokenStatusResponse> {
  return api.get('/api/v1/calendar/feed-token', { signal });
}

export function rotateCalendarFeedToken(): Promise<CalendarFeedTokenResponse> {
  return api.post('/api/v1/calendar/feed-token/rotate');
}

/** Absolute-path iCal feed URL (PUBLIC_URL-aware) for subscribing in calendar apps. */
export function calendarFeedUrl(query?: CalendarIcsQuery): string {
  return apiUrl(`/api/v1/calendar/feed.ics${buildQuery(query)}`);
}

export function getDiscoverShelvesCatalog(
  signal?: AbortSignal,
): Promise<DiscoverShelfCatalogEntryResponse[]> {
  return api.get('/api/v1/discover/shelves/catalog', { signal });
}

export function getDiscoverShelves(
  query?: DiscoverShelvesQuery,
  signal?: AbortSignal,
): Promise<DiscoverEntryResponse[]> {
  return api.get('/api/v1/discover/shelves', { query, signal });
}

export function getPersonalTasteShelves(signal?: AbortSignal): Promise<PersonalTasteResponse> {
  return api.get('/api/v1/discover/taste', { signal });
}

export function getDiscoverDetail(
  mediaType: 'movie' | 'series',
  tmdbId: number | string,
  signal?: AbortSignal,
): Promise<DiscoverDetailResponse> {
  const parsed = Number(String(tmdbId).trim());
  if (!Number.isInteger(parsed) || parsed <= 0) {
    return Promise.reject(new Error('Invalid TMDB ID'));
  }
  return api.get('/api/v1/discover/{media_type}/{tmdb_id}', {
    path: { media_type: mediaType, tmdb_id: parsed },
    signal,
  });
}

/**
 * Global (command-palette) search composed from real endpoints:
 *  - IN LIBRARY → `/libraries/browse?search=…&page_size=5`
 *  - DISCOVER   → `/media/lookup?term=…` (movie + series), excluding titles already local
 */
import { api, type Schema } from '@/lib/http';

type BrowseTargetCardResponse = Schema<'BrowseTargetCardResponse'>;
type MediaLookupResult = Schema<'MediaLookupResult'>;
type PersonSearchResultResponse = Schema<'PersonSearchResultResponse'>;

export type SearchLifecycleTone = 'ok' | 'warn' | 'err' | 'info' | 'muted';

export interface InLibrarySearchMatch {
  /** Media item id (navigates to `/media/:id`). */
  id: string;
  title: string;
  year: number | null;
  media_type: 'movie' | 'series' | 'anime';
  poster_url?: string | null;
  library_name?: string;
  quality_summary?: string;
  status: SearchLifecycleTone;
}

export interface DiscoverSearchMatch {
  tmdb_id: number;
  title: string;
  year: number | null;
  media_type: 'movie' | 'series' | 'anime';
  poster_url?: string | null;
  in_library?: boolean;
  media_item_id?: string | null;
}

export interface PersonSearchMatch {
  tmdb_id: number;
  person_id?: string | null;
  name: string;
  profile_url?: string | null;
  known_for_department?: string | null;
  known_for_titles: string[];
  library_count: number;
}

export interface GlobalSearchResponse {
  in_library: InLibrarySearchMatch[];
  people: PersonSearchMatch[];
  discover: DiscoverSearchMatch[];
  /** `false` only when every underlying request failed. */
  endpointAvailable: boolean;
}

export interface GlobalSearchOptions {
  /** Optional `library_id → name` map to label in-library matches. */
  libraryNames?: Record<string, string>;
}

const IN_LIBRARY_LIMIT = 5;
const PEOPLE_LIMIT = 4;
const DISCOVER_LIMIT = 6;

/** Maps a browse card to a lifecycle tone (unmonitored → muted, cutoff → ok, has file → warn, else err). */
export function browseCardTone(card: BrowseTargetCardResponse): SearchLifecycleTone {
  if (!card.monitored) return 'muted';
  if (card.cutoff_met) return 'ok';
  if (card.file_count > 0) return 'warn';
  return 'err';
}

function qualitySummary(card: BrowseTargetCardResponse): string | undefined {
  const parts = [card.best_resolution, card.best_hdr].filter((p): p is string => !!p);
  return parts.length ? parts.join(' ') : undefined;
}

function mapInLibrary(cards: BrowseTargetCardResponse[], options?: GlobalSearchOptions): InLibrarySearchMatch[] {
  const seen = new Set<string>();
  const out: InLibrarySearchMatch[] = [];
  for (const card of cards) {
    const id = String(card.media_item_id);
    if (seen.has(id)) continue;
    seen.add(id);
    out.push({
      id,
      title: card.title,
      year: card.year ?? null,
      media_type: card.media_type,
      poster_url: card.poster_url ?? null,
      library_name: options?.libraryNames?.[String(card.library_id)],
      quality_summary: qualitySummary(card),
      status: browseCardTone(card),
    });
    if (out.length >= IN_LIBRARY_LIMIT) break;
  }
  return out;
}

function mapDiscover(results: MediaLookupResult[]): DiscoverSearchMatch[] {
  const seen = new Set<string>();
  const out: DiscoverSearchMatch[] = [];
  for (const r of results) {
    if (r.local_media_item_id || r.tmdb_id == null) continue;
    const key = `${r.media_type}:${r.tmdb_id}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({
      tmdb_id: r.tmdb_id,
      title: r.title,
      year: r.year ?? null,
      media_type: r.media_type,
      poster_url: r.poster_url ?? null,
      in_library: false,
      media_item_id: null,
    });
    if (out.length >= DISCOVER_LIMIT) break;
  }
  return out;
}

/** Interleaves two lists (a0, b0, a1, b1, …) so movies and series share the discover slots. */
function interleave<T>(a: T[], b: T[]): T[] {
  const out: T[] = [];
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    if (i < a.length) out.push(a[i]!);
    if (i < b.length) out.push(b[i]!);
  }
  return out;
}

function mapPeople(results: PersonSearchResultResponse[]): PersonSearchMatch[] {
  return results.slice(0, PEOPLE_LIMIT).map((p) => ({
    tmdb_id: p.tmdb_id,
    person_id: p.person_id != null ? String(p.person_id) : null,
    name: p.name,
    profile_url: p.profile_url ?? null,
    known_for_department: p.known_for_department ?? null,
    known_for_titles: p.known_for_titles ?? [],
    library_count: p.library_count ?? 0,
  }));
}

export async function globalSearch(
  query: string,
  signal?: AbortSignal,
  options?: GlobalSearchOptions & { canViewLibrary?: boolean },
): Promise<GlobalSearchResponse> {
  const term = query.trim();
  if (!term) {
    return { in_library: [], people: [], discover: [], endpointAvailable: true };
  }

  const canViewLibrary = options?.canViewLibrary ?? true;
  const [browse, peopleRes, movies, series] = await Promise.allSettled([
    canViewLibrary
      ? api.get('/api/v1/libraries/browse', {
          query: { search: term, page_size: IN_LIBRARY_LIMIT * 2 },
          signal,
        })
      : Promise.resolve({ items: [] as BrowseTargetCardResponse[] }),
    canViewLibrary
      ? api.get('/api/v1/people/search', { query: { q: term, limit: PEOPLE_LIMIT }, signal })
      : Promise.resolve([] as PersonSearchResultResponse[]),
    api.get('/api/v1/media/lookup', { query: { term, media_type: 'movie' }, signal }),
    api.get('/api/v1/media/lookup', { query: { term, media_type: 'series' }, signal }),
  ]);

  if (signal?.aborted) {
    throw new DOMException('Search aborted', 'AbortError');
  }

  const inLibrary = browse.status === 'fulfilled' ? mapInLibrary(browse.value.items, options) : [];
  const people = peopleRes.status === 'fulfilled' ? mapPeople(peopleRes.value) : [];
  const discover = mapDiscover(
    interleave(
      movies.status === 'fulfilled' ? movies.value : [],
      series.status === 'fulfilled' ? series.value : [],
    ),
  );

  const allFailed =
    (!canViewLibrary || (browse.status === 'rejected' && peopleRes.status === 'rejected')) &&
    movies.status === 'rejected' &&
    series.status === 'rejected';
  return { in_library: inLibrary, people, discover, endpointAvailable: !allFailed };
}

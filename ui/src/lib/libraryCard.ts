/**
 * Pure presentation and grid helpers for library browse cards (`BrowseTargetCardResponse`).
 *
 * Defines view-mode/sort/filter types and derives lifecycle tones, availability labels, version
 * summaries, progress bars, custom-format scores, and density-responsive shelf grid classes.
 */
import type { LifecycleTone, ObiVersionChip } from '@/components/primitives/types';
import type { BrowseTargetCardResponse } from '@/api/libraries';

export type LibraryViewMode = 'shelf' | 'overview' | 'ledger' | 'compact' | 'split';
export type LibraryQuickStatus = 'all' | 'available' | 'upgrades' | 'missing' | 'unmonitored';
export type LibrarySortBy = 'sort_title' | 'year' | 'added' | 'size' | 'rating';

export function isCardMissing(c: BrowseTargetCardResponse): boolean {
  return (
    c.monitored &&
    (c.missing_monitored_count > 0 || (c.file_count === 0 && c.monitored_episode_count === 0))
  );
}

export function cardTone(c: BrowseTargetCardResponse): LifecycleTone {
  if (!c.monitored) return 'muted';
  if (c.cutoff_met) return 'ok';
  if (isCardMissing(c)) return 'err';
  if (c.file_count > 0) return 'warn';
  return 'muted';
}

export function cardStatusLabel(c: BrowseTargetCardResponse): string {
  if (!c.monitored) return 'Unmonitored';
  if (c.cutoff_met) return 'Cutoff Met';
  if (isCardMissing(c)) {
    return c.media_type !== 'movie' && c.missing_monitored_count > 0
      ? `Missing (${c.missing_monitored_count})`
      : 'Missing';
  }
  if (c.file_count > 0) return 'Upgrade';
  return 'Unaired';
}

function normalizeResolutionToken(raw: string | null | undefined): string | null {
  if (!raw) return null;
  switch (raw.trim().toLowerCase()) {
    case '2160p':
    case '4k':
    case 'uhd':
      return '2160p';
    case '1080p':
    case 'fhd':
      return '1080p';
    case '720p':
    case 'hd':
      return '720p';
    case '576p':
    case '480p':
    case 'sd':
      return 'sd';
    default:
      return null;
  }
}

export function isRedundantResolutionLabel(
  label: string | null | undefined,
  bestResolution: string | null | undefined,
): boolean {
  const labelRes = normalizeResolutionToken(label);
  const fileRes = normalizeResolutionToken(bestResolution);
  return labelRes !== null && fileRes !== null && labelRes === fileRes;
}

export function cardVersions(
  c: BrowseTargetCardResponse,
  libraryId: string | null | undefined,
  libraryNames: Record<string, string>,
): ObiVersionChip[] {
  const chips: ObiVersionChip[] = [];
  if (!libraryId) {
    const libName = libraryNames[String(c.library_id)];
    if (libName) {
      chips.push({ label: libName, status: 'accent' });
    }
  }
  if (c.best_resolution) {
    chips.push({
      label: c.best_hdr ? `${c.best_resolution} ${c.best_hdr}` : c.best_resolution,
      status: c.cutoff_met ? 'ok' : isCardMissing(c) ? 'err' : 'warn',
    });
  } else if (isCardMissing(c)) {
    chips.push({ label: 'Wanted', status: 'err' });
  }
  if (
    c.label &&
    c.label.toLowerCase() !== 'default' &&
    (!libraryNames[String(c.library_id)] ||
      c.label.toLowerCase() !== libraryNames[String(c.library_id)]?.toLowerCase()) &&
    !isRedundantResolutionLabel(c.label, c.best_resolution)
  ) {
    chips.push({ label: c.label, status: 'muted' });
  }
  return chips;
}

export function cardProgress(c: BrowseTargetCardResponse): string | null {
  if (c.media_type === 'movie' || c.monitored_episode_count <= 0) return null;
  return `${c.available_episode_count}/${c.monitored_episode_count}`;
}

/**
 * Formats the primary user score (`IMDb ?? TMDB`, matching `BrowseSortField::Rating`)
 * for compact display when sorting by Rating.
 */
export function cardScore(
  c: BrowseTargetCardResponse,
): { label: string; title: string } | null {
  if (typeof c.imdb_rating === 'number' && Number.isFinite(c.imdb_rating)) {
    const val = c.imdb_rating.toFixed(1);
    const votes =
      typeof c.imdb_votes === 'number' && c.imdb_votes > 0
        ? ` (${c.imdb_votes.toLocaleString()} votes)`
        : '';
    return { label: `★ ${val}`, title: `IMDb ${val}/10${votes}` };
  }
  if (typeof c.tmdb_rating === 'number' && Number.isFinite(c.tmdb_rating)) {
    const val = c.tmdb_rating.toFixed(1);
    const votes =
      typeof c.tmdb_votes === 'number' && c.tmdb_votes > 0
        ? ` (${c.tmdb_votes.toLocaleString()} votes)`
        : '';
    return { label: `★ ${val}`, title: `TMDB ${val}/10${votes}` };
  }
  return null;
}

export function shelfGridClassForDensity(density: 1 | 2 | 3): string {
  if (density === 1) {
    return 'grid-cols-3 gap-1.5 sm:grid-cols-5 md:grid-cols-6 lg:grid-cols-7 xl:grid-cols-8 sm:gap-2.5';
  }
  if (density === 3) {
    return 'grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6 sm:gap-4';
  }
  return 'grid-cols-3 gap-2 sm:grid-cols-4 md:grid-cols-5 lg:grid-cols-6 xl:grid-cols-7 sm:gap-3';
}

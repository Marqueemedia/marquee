/**
 * Local cached artwork URL helpers with automatic `PUBLIC_URL` subpath resolution.
 *
 * Resolves catalog media, season, and collection artwork to `/api/v1/artwork/...` whenever a
 * cached content revision (`poster_rev` / `backdrop_rev`) is available, falling back cleanly to
 * the canonical upstream HTTPS URL (`poster_url` / `backdrop_url`) for unadded items or when local
 * artwork caching is disabled.
 */
import { apiUrl } from '@/lib/api';

export type PosterSize = 250 | 500 | 'full';
export type BackdropSize = 180 | 360 | 'full';
export type BannerSize = 70 | 'full';

function positiveIdStr(raw: number | string | null | undefined): string | null {
  if (raw === null || raw === undefined) return null;
  const s = String(raw).trim();
  return /^[1-9]\d*$/.test(s) ? s : null;
}

export function resolveMediaImageUrl(url: string | null | undefined): string | null {
  const trimmed = url?.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith('/') && !trimmed.startsWith('//')) {
    return apiUrl(trimmed);
  }
  return trimmed;
}

export function mediaPosterUrl(
  item: {
    id?: number | string | null;
    media_item_id?: number | string | null;
    poster_url?: string | null;
    poster_rev?: string | null;
  },
  size: PosterSize = 250,
): string | null {
  const mediaId = positiveIdStr(item.media_item_id) ?? positiveIdStr(item.id);
  const rev = item.poster_rev?.trim();
  if (mediaId && rev) {
    const params = new URLSearchParams();
    if (size !== 'full') params.set('size', String(size));
    params.set('v', rev);
    return apiUrl(`/api/v1/artwork/media/${mediaId}/poster?${params.toString()}`);
  }
  return item.poster_url ?? null;
}

export function mediaBackdropUrl(
  item: {
    id?: number | string | null;
    media_item_id?: number | string | null;
    backdrop_url?: string | null;
    backdrop_rev?: string | null;
  },
  size: BackdropSize = 'full',
): string | null {
  const mediaId = positiveIdStr(item.media_item_id) ?? positiveIdStr(item.id);
  const rev = item.backdrop_rev?.trim();
  if (mediaId && rev) {
    const params = new URLSearchParams();
    if (size !== 'full') params.set('size', String(size));
    params.set('v', rev);
    return apiUrl(`/api/v1/artwork/media/${mediaId}/fanart?${params.toString()}`);
  }
  return item.backdrop_url ?? null;
}

export function seasonPosterUrl(
  mediaItemId: number | string,
  season: {
    season_number: number;
    poster_url?: string | null;
    poster_rev?: string | null;
  },
  size: PosterSize = 250,
): string | null {
  const mediaId = positiveIdStr(mediaItemId);
  const rev = season.poster_rev?.trim();
  if (mediaId && season.season_number >= 0 && rev) {
    const params = new URLSearchParams();
    if (size !== 'full') params.set('size', String(size));
    params.set('v', rev);
    return apiUrl(
      `/api/v1/artwork/media/${mediaId}/seasons/${season.season_number}/poster?${params.toString()}`,
    );
  }
  return season.poster_url ?? null;
}

export function collectionPosterUrl(
  col: {
    id: number | string;
    poster_url?: string | null;
    poster_rev?: string | null;
  },
  size: PosterSize = 250,
): string | null {
  const colId = positiveIdStr(col.id);
  const rev = col.poster_rev?.trim();
  if (colId && rev) {
    const params = new URLSearchParams();
    if (size !== 'full') params.set('size', String(size));
    params.set('v', rev);
    return apiUrl(`/api/v1/artwork/collections/${colId}/poster?${params.toString()}`);
  }
  return col.poster_url ?? null;
}

export function mediaBannerUrl(
  item: {
    id?: number | string | null;
    media_item_id?: number | string | null;
    banner_url?: string | null;
    banner_rev?: string | null;
  },
  size: BannerSize = 'full',
): string | null {
  const mediaId = positiveIdStr(item.media_item_id) ?? positiveIdStr(item.id);
  const rev = item.banner_rev?.trim();
  if (mediaId && rev) {
    const params = new URLSearchParams();
    if (size !== 'full') params.set('size', String(size));
    params.set('v', rev);
    return apiUrl(`/api/v1/artwork/media/${mediaId}/banner?${params.toString()}`);
  }
  return item.banner_url ?? null;
}

/** Returns a local cached PNG clearlogo URL only when `clearlogo_rev` is present (zero CDN hits). */
export function mediaClearlogoUrl(item: {
  id?: number | string | null;
  media_item_id?: number | string | null;
  clearlogo_rev?: string | null;
}): string | null {
  const mediaId = positiveIdStr(item.media_item_id) ?? positiveIdStr(item.id);
  const rev = item.clearlogo_rev?.trim();
  if (mediaId && rev) {
    const params = new URLSearchParams();
    params.set('v', rev);
    return apiUrl(`/api/v1/artwork/media/${mediaId}/clearlogo?${params.toString()}`);
  }
  return null;
}

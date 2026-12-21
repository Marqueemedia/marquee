/**
 * Pure form normalization, lookup-query parsing, and public/local origin URL helpers.
 *
 * Provides clamped finite number/integer parsers for Vue `v-model.number` inputs,
 * `tmdb:`/`tvdb:`/`imdb:` search prefix parsing, and canonical external vs. local origin
 * resolution respecting `PUBLIC_URL`.
 */
import { resolveBasePath } from '@/lib/api';

export interface IntBounds {
  min?: number;
  max?: number;
}

/**
 * Safely normalize a numeric form value (e.g. from `v-model.number`, which
 * yields `""` when cleared or `NaN` on invalid input) into a finite integer.
 */
export function toFiniteInt(value: unknown, fallback: number, bounds?: IntBounds): number {
  const n =
    typeof value === 'number'
      ? value
      : typeof value === 'string' && value.trim() !== ''
        ? Number(value)
        : Number.NaN;
  if (!Number.isFinite(n)) return fallback;
  let out = Math.trunc(n);
  if (bounds?.min !== undefined && out < bounds.min) out = bounds.min;
  if (bounds?.max !== undefined && out > bounds.max) out = bounds.max;
  return out;
}

/**
 * Safely normalize an optional numeric form value into a finite integer or `null`.
 */
export function toNullableFiniteInt(value: unknown, bounds?: IntBounds): number | null {
  if (value === null || value === undefined || value === '') return null;
  const n = typeof value === 'number' ? value : Number(String(value).trim());
  if (!Number.isFinite(n)) return null;
  let out = Math.trunc(n);
  if (bounds?.min !== undefined && out < bounds.min) out = bounds.min;
  if (bounds?.max !== undefined && out > bounds.max) out = bounds.max;
  return out;
}

/**
 * Safely normalize a numeric form value into a finite number (decimals allowed).
 */
export function toFiniteNumber(value: unknown, fallback: number, bounds?: IntBounds): number {
  const n =
    typeof value === 'number'
      ? value
      : typeof value === 'string' && value.trim() !== ''
        ? Number(value)
        : Number.NaN;
  if (!Number.isFinite(n)) return fallback;
  let out = n;
  if (bounds?.min !== undefined && out < bounds.min) out = bounds.min;
  if (bounds?.max !== undefined && out > bounds.max) out = bounds.max;
  return out;
}

/**
 * Parse a metadata lookup string supporting explicit `tmdb:12345`, `tvdb:81189`, `imdb:tt1234567`,
 * or bare `tt1234567` prefixes while keeping numeric titles like "1917" as `term`.
 */
export function parseLookupInput(raw: string): {
  term?: string;
  tmdb_id?: number;
  tvdb_id?: number;
  imdb_id?: string;
} {
  const trimmed = raw.trim();
  if (!trimmed) return {};
  const tmdbMatch = /^tmdb:\s*(\d+)$/i.exec(trimmed);
  if (tmdbMatch) {
    const id = Number(tmdbMatch[1]);
    if (Number.isSafeInteger(id) && id > 0) return { tmdb_id: id };
  }
  const tvdbMatch = /^tvdb:\s*(\d+)$/i.exec(trimmed);
  if (tvdbMatch) {
    const id = Number(tvdbMatch[1]);
    if (Number.isSafeInteger(id) && id > 0) return { tvdb_id: id };
  }
  const imdbMatch = /^(?:imdb:\s*)?(tt\d{5,})$/i.exec(trimmed);
  if (imdbMatch) {
    return { imdb_id: imdbMatch[1].toLowerCase() };
  }
  return { term: trimmed };
}

/**
 * Compute the canonical external base URL (without trailing slash) for copyable
 * webhook/callback/Arr URLs: prefers configured `public_url` when valid HTTP(S),
 * otherwise falls back to `window.location.origin + resolveBasePath()`.
 */
export function resolvePublicOrigin(publicUrl?: string | null): string {
  const trimmed = publicUrl?.trim();
  if (trimmed) {
    try {
      const parsed = new URL(trimmed);
      if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
        return trimmed.replace(/\/+$/, '');
      }
    } catch {
      // Fall back to window origin + base path below
    }
  }
  const origin = typeof window !== 'undefined' ? window.location.origin : '';
  return `${origin}${resolveBasePath()}`.replace(/\/+$/, '');
}

function isLocalOrLanHostname(hostname: string): boolean {
  const h = hostname.toLowerCase().replace(/^\[|\]$/g, '');
  if (!h) return false;
  if (h === 'localhost' || h === '::1' || h.endsWith('.local') || h.endsWith('.lan') || !h.includes('.')) {
    return true;
  }
  if (/^127\./.test(h) || /^10\./.test(h) || /^192\.168\./.test(h)) {
    return true;
  }
  const m = h.match(/^172\.(\d+)\./);
  if (m) {
    const second = Number(m[1]);
    if (second >= 16 && second <= 31) return true;
  }
  return false;
}

/**
 * Resolves the local / LAN HTTP origin for internal app-to-app connections (Seerr, Bazarr, etc.).
 * When browsing directly over HTTP on a LAN IP / localhost, uses the active browser origin.
 * When browsing over an HTTPS reverse proxy domain, falls back to `http://marquee:9898` instead
 * of echoing the public HTTPS domain.
 */
export function resolveLocalOrigin(fallback = 'http://marquee:9898'): {
  origin: string;
  isFallback: boolean;
} {
  const basePath = resolveBasePath();
  if (typeof window !== 'undefined') {
    const { protocol, hostname, origin } = window.location;
    if (protocol === 'http:' && isLocalOrLanHostname(hostname)) {
      return {
        origin: `${origin}${basePath}`.replace(/\/+$/, ''),
        isFallback: false,
      };
    }
  }
  return {
    origin: `${fallback.replace(/\/+$/, '')}${basePath}`.replace(/\/+$/, ''),
    isFallback: true,
  };
}

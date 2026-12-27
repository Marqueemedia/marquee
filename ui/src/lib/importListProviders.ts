/**
 * Declarative Import List provider registry, form state definitions, hydration, and strict
 * active-provider payload serialization.
 *
 * Centralizes provider metadata (labels, badges, descriptions, capabilities) and config
 * transforms for all 10 supported providers so `useImportListsSettings.ts` and
 * `ImportListsSettingsView.vue` stay free of provider switchboards.
 */
import type { ImportListProviderType } from '@/api/importLists';

export interface MdbListFormState {
  url: string;
  list_id: number | null;
  limit: number;
}

export interface TraktFormState {
  list_kind: 'chart' | 'custom_list' | 'user';
  chart: 'trending' | 'popular' | 'anticipated' | 'boxoffice' | 'watched' | 'collected' | 'favorited';
  period: 'weekly' | 'monthly' | 'yearly' | 'all';
  user_feed: 'watchlist' | 'watched' | 'collection' | 'recommendations';
  media_scope: 'all' | 'movie' | 'show';
  username: string;
  list_slug: string;
  url: string;
  genres: string;
  years: string;
  rating: string;
  languages: string;
  certifications: string;
  limit: number;
}

export type TmdbListKind =
  | 'list'
  | 'popular'
  | 'upcoming'
  | 'top_rated'
  | 'now_playing'
  | 'on_the_air'
  | 'airing_today'
  | 'company'
  | 'person'
  | 'keyword'
  | 'user_watchlist'
  | 'user_favorites'
  | 'user_rated'
  | 'user_list';

export interface TmdbFormState {
  list_kind: TmdbListKind;
  media_scope: 'all' | 'movie' | 'tv';
  target: string;
  account_id: string;
  person_role: 'all' | 'cast' | 'crew';
  limit: number;
}

export interface PlexFormState {
  mode: 'token' | 'rss';
  limit: number;
}

export interface LetterboxdFormState {
  username: string;
  limit: number;
}

export interface CustomFeedFormState {
  url: string;
  default_media_type: 'movie' | 'series' | 'anime';
  auth_header_name: string;
  limit: number;
}

export interface SimklFormState {
  list_kind: 'plan_to_watch' | 'watching' | 'completed' | 'hold' | 'dropped' | 'all';
  media_scope: 'all' | 'movies' | 'shows' | 'anime';
  limit: number;
}

export interface AniListFormState {
  status: 'all' | 'planning' | 'current' | 'completed' | 'paused' | 'dropped' | 'repeating';
  limit: number;
}

export interface MyAnimeListFormState {
  status: 'all' | 'plan_to_watch' | 'watching' | 'completed' | 'on_hold' | 'dropped';
  limit: number;
}

export interface ImportListProviderConfigs {
  mdblist: MdbListFormState;
  trakt: TraktFormState;
  tmdb: TmdbFormState;
  plex: PlexFormState;
  letterboxd: LetterboxdFormState;
  custom_json: CustomFeedFormState;
  custom_rss: CustomFeedFormState;
  simkl: SimklFormState;
  anilist: AniListFormState;
  myanimelist: MyAnimeListFormState;
}

export interface ImportListProviderDescriptor {
  id: ImportListProviderType;
  label: string;
  badge: string;
  description: string;
  namePlaceholder: string;
  supportsBrowsePicker: boolean;
  supportsSecretOverride: boolean;
  supportsOAuth: boolean;
  usesTraktOAuth: boolean;
  supportsPersonalLists: boolean;
}

export const IMPORT_LIST_PROVIDERS: readonly ImportListProviderDescriptor[] = [
  {
    id: 'mdblist',
    label: 'MDBList',
    badge: 'MDBList',
    description: 'Dynamic or static lists from mdblist.com using 1-click OAuth or a per-list API key.',
    namePlaceholder: 'Top Sci-Fi Movies',
    supportsBrowsePicker: true,
    supportsSecretOverride: true,
    supportsOAuth: true,
    usesTraktOAuth: false,
    supportsPersonalLists: true,
  },
  {
    id: 'trakt',
    label: 'Trakt',
    badge: 'Trakt',
    description: 'Global Trakt charts, public/private custom lists, or personal OAuth watchlists and recommendations.',
    namePlaceholder: 'Trakt Trending Movies',
    supportsBrowsePicker: true,
    supportsSecretOverride: true,
    supportsOAuth: true,
    usesTraktOAuth: true,
    supportsPersonalLists: true,
  },
  {
    id: 'tmdb',
    label: 'TMDB',
    badge: 'TMDB',
    description: 'Public TMDB lists, charts, companies, people, keywords, or personal v4 watchlists & private lists via 1-click OAuth.',
    namePlaceholder: 'TMDB Top Rated Movies',
    supportsBrowsePicker: false,
    supportsSecretOverride: true,
    supportsOAuth: true,
    usesTraktOAuth: false,
    supportsPersonalLists: true,
  },
  {
    id: 'plex',
    label: 'Plex',
    badge: 'Plex',
    description: 'System-wide Plex Watchlist via 1-click Sign in with Plex, encrypted X-Plex-Token, or official Plex Watchlist RSS URL.',
    namePlaceholder: 'Plex Watchlist',
    supportsBrowsePicker: false,
    supportsSecretOverride: true,
    supportsOAuth: true,
    usesTraktOAuth: false,
    supportsPersonalLists: true,
  },
  {
    id: 'simkl',
    label: 'Simkl',
    badge: 'Simkl',
    description: 'Personal Simkl watchlist, watching, completed, hold, or dropped lists across movies, TV, and anime via 1-click PIN OAuth.',
    namePlaceholder: 'Simkl Watchlist',
    supportsBrowsePicker: false,
    supportsSecretOverride: true,
    supportsOAuth: true,
    usesTraktOAuth: false,
    supportsPersonalLists: true,
  },
  {
    id: 'anilist',
    label: 'AniList',
    badge: 'AniList',
    description: 'Personal AniList anime lists via 1-click OAuth, resolved locally against Marquee anime ID mappings.',
    namePlaceholder: 'AniList Plan to Watch',
    supportsBrowsePicker: false,
    supportsSecretOverride: true,
    supportsOAuth: true,
    usesTraktOAuth: false,
    supportsPersonalLists: true,
  },
  {
    id: 'myanimelist',
    label: 'MyAnimeList',
    badge: 'MAL',
    description: 'Personal MyAnimeList anime lists via 1-click OAuth with automatic token refresh and local anime ID mappings.',
    namePlaceholder: 'MyAnimeList Plan to Watch',
    supportsBrowsePicker: false,
    supportsSecretOverride: true,
    supportsOAuth: true,
    usesTraktOAuth: false,
    supportsPersonalLists: true,
  },
  {
    id: 'letterboxd',
    label: 'Letterboxd',
    badge: 'Letterboxd',
    description: 'Official public Letterboxd user RSS feeds (diary/recent watches with TMDB IDs and ratings; zero HTML scraping).',
    namePlaceholder: 'Letterboxd Diary',
    supportsBrowsePicker: false,
    supportsSecretOverride: false,
    supportsOAuth: false,
    usesTraktOAuth: false,
    supportsPersonalLists: true,
  },
  {
    id: 'custom_json',
    label: 'Custom JSON',
    badge: 'JSON',
    description: 'Radarr, Sonarr, StevenLu, or custom JSON endpoints with optional encrypted auth header.',
    namePlaceholder: 'StevenLu Popular Movies',
    supportsBrowsePicker: false,
    supportsSecretOverride: true,
    supportsOAuth: false,
    usesTraktOAuth: false,
    supportsPersonalLists: false,
  },
  {
    id: 'custom_rss',
    label: 'Custom RSS',
    badge: 'RSS',
    description: 'Generic RSS 2.0 or Atom XML feeds containing IMDb, TMDB, or TVDB links/GUIDs.',
    namePlaceholder: 'Custom RSS Watchlist',
    supportsBrowsePicker: false,
    supportsSecretOverride: true,
    supportsOAuth: false,
    usesTraktOAuth: false,
    supportsPersonalLists: false,
  },
] as const;

export const PERSONAL_IMPORT_LIST_PROVIDERS: readonly ImportListProviderDescriptor[] =
  IMPORT_LIST_PROVIDERS.filter((p) => p.supportsPersonalLists);

const PROVIDER_MAP: Record<ImportListProviderType, ImportListProviderDescriptor> = Object.fromEntries(
  IMPORT_LIST_PROVIDERS.map((p) => [p.id, p]),
) as Record<ImportListProviderType, ImportListProviderDescriptor>;

export function getImportListProvider(id: ImportListProviderType): ImportListProviderDescriptor {
  return PROVIDER_MAP[id] ?? IMPORT_LIST_PROVIDERS[0]!;
}

export function createDefaultProviderConfigs(): ImportListProviderConfigs {
  return {
    mdblist: {
      url: '',
      list_id: null,
      limit: 200,
    },
    trakt: {
      list_kind: 'chart',
      chart: 'trending',
      period: 'weekly',
      user_feed: 'watchlist',
      media_scope: 'all',
      username: '',
      list_slug: '',
      url: '',
      genres: '',
      years: '',
      rating: '',
      languages: '',
      certifications: '',
      limit: 100,
    },
    tmdb: {
      list_kind: 'popular',
      media_scope: 'all',
      target: '',
      account_id: '',
      person_role: 'all',
      limit: 100,
    },
    plex: {
      mode: 'token',
      limit: 200,
    },
    letterboxd: {
      username: '',
      limit: 100,
    },
    custom_json: {
      url: '',
      default_media_type: 'movie',
      auth_header_name: '',
      limit: 200,
    },
    custom_rss: {
      url: '',
      default_media_type: 'movie',
      auth_header_name: '',
      limit: 200,
    },
    simkl: {
      list_kind: 'plan_to_watch',
      media_scope: 'all',
      limit: 200,
    },
    anilist: {
      status: 'planning',
      limit: 200,
    },
    myanimelist: {
      status: 'plan_to_watch',
      limit: 200,
    },
  };
}

/**
 * Returns true iff both strings parse as HTTP(S) URLs with the exact same scheme, normalized
 * host, and effective port (matching backend `same_url_origin`).
 */
export function sameFeedOrigin(a: string, b: string): boolean {
  try {
    const ua = new URL(a.trim());
    const ub = new URL(b.trim());
    if (
      (ua.protocol !== 'http:' && ua.protocol !== 'https:') ||
      (ub.protocol !== 'http:' && ub.protocol !== 'https:')
    ) {
      return false;
    }
    const hostA = ua.hostname.replace(/\.+$/, '').toLowerCase();
    const hostB = ub.hostname.replace(/\.+$/, '').toLowerCase();
    const portA = ua.port || (ua.protocol === 'https:' ? '443' : '80');
    const portB = ub.port || (ub.protocol === 'https:' ? '443' : '80');
    return ua.protocol === ub.protocol && hostA === hostB && portA === portB;
  } catch {
    return false;
  }
}

function clampLimit(raw: unknown, fallback: number): number {
  const n = Number(raw);
  if (!Number.isFinite(n) || n < 1) return fallback;
  return Math.min(500, Math.round(n));
}

function parsePositiveInt(raw: string): number | null {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const n = Number(trimmed);
  return Number.isSafeInteger(n) && n > 0 ? n : null;
}

const VALID_TMDB_KINDS = new Set<TmdbListKind>([
  'list',
  'popular',
  'upcoming',
  'top_rated',
  'now_playing',
  'on_the_air',
  'airing_today',
  'company',
  'person',
  'keyword',
  'user_watchlist',
  'user_favorites',
  'user_rated',
  'user_list',
]);

/** Hydrates the active provider's slice inside `target` from a saved `ImportListResponse.config`. */
export function hydrateProviderConfig(
  provider: ImportListProviderType,
  rawConfig: Record<string, unknown>,
  target: ImportListProviderConfigs,
): void {
  switch (provider) {
    case 'mdblist': {
      const m = target.mdblist;
      m.list_id = typeof rawConfig.list_id === 'number' ? rawConfig.list_id : null;
      const cfgUrl = typeof rawConfig.url === 'string' ? rawConfig.url.trim() : '';
      const cfgUser = typeof rawConfig.username === 'string' ? rawConfig.username.trim() : '';
      const cfgSlug = typeof rawConfig.slug === 'string' ? rawConfig.slug.trim() : '';
      m.url = cfgUrl
        ? cfgUrl
        : cfgUser && cfgSlug
          ? `https://mdblist.com/lists/${cfgUser}/${cfgSlug}`
          : m.list_id
            ? String(m.list_id)
            : '';
      m.limit = clampLimit(rawConfig.limit, 200);
      return;
    }
    case 'trakt': {
      const t = target.trakt;
      const lk = typeof rawConfig.list_kind === 'string' ? rawConfig.list_kind : 'chart';
      t.list_kind = lk === 'custom_list' || lk === 'user' ? lk : 'chart';
      if (typeof rawConfig.chart === 'string') t.chart = rawConfig.chart as TraktFormState['chart'];
      if (typeof rawConfig.period === 'string') {
        t.period = rawConfig.period as TraktFormState['period'];
      }
      if (typeof rawConfig.user_feed === 'string') {
        t.user_feed = rawConfig.user_feed as TraktFormState['user_feed'];
      }
      if (typeof rawConfig.media_scope === 'string') {
        t.media_scope = rawConfig.media_scope as TraktFormState['media_scope'];
      }
      const cfgUrl = typeof rawConfig.url === 'string' ? rawConfig.url.trim() : '';
      const cfgUser = typeof rawConfig.username === 'string' ? rawConfig.username.trim() : '';
      const cfgSlug = typeof rawConfig.list_slug === 'string' ? rawConfig.list_slug.trim() : '';
      t.username = t.list_kind === 'user' ? cfgUser : '';
      t.list_slug = '';
      t.url = cfgUrl
        ? cfgUrl
        : cfgUser && cfgSlug
          ? `https://trakt.tv/users/${cfgUser}/lists/${cfgSlug}`
          : '';
      t.genres = typeof rawConfig.genres === 'string' ? rawConfig.genres : '';
      t.years = typeof rawConfig.years === 'string' ? rawConfig.years : '';
      t.rating = typeof rawConfig.rating === 'string' ? rawConfig.rating : '';
      t.languages = typeof rawConfig.languages === 'string' ? rawConfig.languages : '';
      t.certifications =
        typeof rawConfig.certifications === 'string' ? rawConfig.certifications : '';
      t.limit = clampLimit(rawConfig.limit, 100);
      return;
    }
    case 'tmdb': {
      const tm = target.tmdb;
      const kind = typeof rawConfig.list_kind === 'string' ? rawConfig.list_kind : 'popular';
      tm.list_kind = VALID_TMDB_KINDS.has(kind as TmdbListKind)
        ? (kind as TmdbListKind)
        : 'popular';
      if (
        rawConfig.media_scope === 'all' ||
        rawConfig.media_scope === 'movie' ||
        rawConfig.media_scope === 'tv'
      ) {
        tm.media_scope = rawConfig.media_scope;
      }
      if (
        rawConfig.person_role === 'all' ||
        rawConfig.person_role === 'cast' ||
        rawConfig.person_role === 'crew'
      ) {
        tm.person_role = rawConfig.person_role;
      }
      const cfgUrl = typeof rawConfig.url === 'string' ? rawConfig.url.trim() : '';
      if (cfgUrl) {
        tm.target = cfgUrl;
      } else if (
        (tm.list_kind === 'list' || tm.list_kind === 'user_list') &&
        typeof rawConfig.list_id === 'number'
      ) {
        tm.target = String(rawConfig.list_id);
      } else if (tm.list_kind === 'company' && typeof rawConfig.company_id === 'number') {
        tm.target = String(rawConfig.company_id);
      } else if (tm.list_kind === 'person' && typeof rawConfig.person_id === 'number') {
        tm.target = String(rawConfig.person_id);
      } else if (tm.list_kind === 'keyword' && typeof rawConfig.keyword_id === 'number') {
        tm.target = String(rawConfig.keyword_id);
      } else {
        tm.target = '';
      }
      tm.account_id = typeof rawConfig.account_id === 'string' ? rawConfig.account_id.trim() : '';
      tm.limit = clampLimit(rawConfig.limit, 100);
      return;
    }
    case 'plex': {
      target.plex.mode = rawConfig.mode === 'rss' ? 'rss' : 'token';
      target.plex.limit = clampLimit(rawConfig.limit, 200);
      return;
    }
    case 'letterboxd': {
      const user = typeof rawConfig.username === 'string' ? rawConfig.username.trim() : '';
      const url = typeof rawConfig.url === 'string' ? rawConfig.url.trim() : '';
      target.letterboxd.username = user || url;
      target.letterboxd.limit = clampLimit(rawConfig.limit, 100);
      return;
    }
    case 'custom_json':
    case 'custom_rss': {
      const feed = target[provider];
      feed.url = typeof rawConfig.url === 'string' ? rawConfig.url.trim() : '';
      feed.default_media_type =
        rawConfig.default_media_type === 'series' || rawConfig.default_media_type === 'anime'
          ? rawConfig.default_media_type
          : 'movie';
      feed.auth_header_name =
        typeof rawConfig.auth_header_name === 'string' ? rawConfig.auth_header_name.trim() : '';
      feed.limit = clampLimit(rawConfig.limit, 200);
      return;
    }
    case 'simkl': {
      const s = target.simkl;
      const lk = typeof rawConfig.list_kind === 'string' ? rawConfig.list_kind : 'plan_to_watch';
      s.list_kind =
        lk === 'watching' ||
        lk === 'completed' ||
        lk === 'hold' ||
        lk === 'dropped' ||
        lk === 'all'
          ? lk
          : 'plan_to_watch';
      const ms = typeof rawConfig.media_scope === 'string' ? rawConfig.media_scope : 'all';
      s.media_scope = ms === 'movies' || ms === 'shows' || ms === 'anime' ? ms : 'all';
      s.limit = clampLimit(rawConfig.limit, 200);
      return;
    }
    case 'anilist': {
      const a = target.anilist;
      const st = typeof rawConfig.status === 'string' ? rawConfig.status : 'planning';
      a.status =
        st === 'all' ||
        st === 'current' ||
        st === 'completed' ||
        st === 'paused' ||
        st === 'dropped' ||
        st === 'repeating'
          ? st
          : 'planning';
      a.limit = clampLimit(rawConfig.limit, 200);
      return;
    }
    case 'myanimelist': {
      const m = target.myanimelist;
      const st = typeof rawConfig.status === 'string' ? rawConfig.status : 'plan_to_watch';
      m.status =
        st === 'all' ||
        st === 'watching' ||
        st === 'completed' ||
        st === 'on_hold' ||
        st === 'dropped'
          ? st
          : 'plan_to_watch';
      m.limit = clampLimit(rawConfig.limit, 200);
      return;
    }
  }
}

/**
 * Serializes ONLY the active provider's configuration fields into `config` JSON so switching
 * providers in the modal never leaks stale fields from another provider.
 */
export function serializeProviderConfig(
  provider: ImportListProviderType,
  configs: ImportListProviderConfigs,
): Record<string, unknown> {
  switch (provider) {
    case 'mdblist': {
      const m = configs.mdblist;
      const cfg: Record<string, unknown> = {
        limit: clampLimit(m.limit, 200),
      };
      const trimmedUrl = m.url.trim();
      if (trimmedUrl) {
        const asNum = parsePositiveInt(trimmedUrl);
        if (asNum !== null) {
          cfg.list_id = asNum;
        } else {
          cfg.url = trimmedUrl;
        }
      }
      return cfg;
    }
    case 'trakt': {
      const t = configs.trakt;
      const cfg: Record<string, unknown> = {
        list_kind: t.list_kind,
        media_scope: t.media_scope,
        limit: clampLimit(t.limit, 100),
      };
      if (t.list_kind === 'chart') {
        cfg.chart = t.chart;
        if (t.chart === 'watched' || t.chart === 'collected' || t.chart === 'favorited') {
          cfg.period = t.period;
        }
        if (t.genres.trim()) cfg.genres = t.genres.trim();
        if (t.years.trim()) cfg.years = t.years.trim();
        if (t.rating.trim()) cfg.rating = t.rating.trim();
        if (t.languages.trim()) cfg.languages = t.languages.trim();
        if (t.certifications.trim()) cfg.certifications = t.certifications.trim();
      } else if (t.list_kind === 'custom_list') {
        if (t.url.trim()) {
          cfg.url = t.url.trim();
        }
      } else {
        cfg.user_feed = t.user_feed;
        if (t.user_feed !== 'recommendations' && t.username.trim()) {
          cfg.username = t.username.trim();
        }
      }
      return cfg;
    }
    case 'tmdb': {
      const tm = configs.tmdb;
      const isMovieOnly = tm.list_kind === 'upcoming' || tm.list_kind === 'now_playing';
      const isTvOnly = tm.list_kind === 'on_the_air' || tm.list_kind === 'airing_today';
      const effectiveScope = isMovieOnly ? 'movie' : isTvOnly ? 'tv' : tm.media_scope;
      const cfg: Record<string, unknown> = {
        list_kind: tm.list_kind,
        media_scope: effectiveScope,
        limit: clampLimit(tm.limit, 100),
      };
      const trimmed = tm.target.trim();
      const numId = parsePositiveInt(trimmed);
      if (tm.list_kind === 'list' || tm.list_kind === 'user_list') {
        if (numId !== null) cfg.list_id = numId;
        else if (trimmed) cfg.url = trimmed;
      } else if (tm.list_kind === 'company') {
        if (numId !== null) cfg.company_id = numId;
        else if (trimmed) cfg.url = trimmed;
      } else if (tm.list_kind === 'person') {
        if (numId !== null) cfg.person_id = numId;
        else if (trimmed) cfg.url = trimmed;
        cfg.person_role = tm.person_role;
      } else if (tm.list_kind === 'keyword') {
        if (numId !== null) cfg.keyword_id = numId;
        else if (trimmed) cfg.url = trimmed;
      }
      if (
        (tm.list_kind === 'user_watchlist' ||
          tm.list_kind === 'user_favorites' ||
          tm.list_kind === 'user_rated' ||
          tm.list_kind === 'user_list') &&
        tm.account_id.trim()
      ) {
        cfg.account_id = tm.account_id.trim();
      }
      return cfg;
    }
    case 'plex': {
      // Secrets (`X-Plex-Token` or `https://rss.plex.tv/...` URL) are ALWAYS sent via
      // `secret_override` and encrypted in `import_lists.secret_enc` — never in `config`.
      return {
        mode: configs.plex.mode,
        limit: clampLimit(configs.plex.limit, 200),
      };
    }
    case 'letterboxd': {
      const raw = configs.letterboxd.username.trim();
      const cfg: Record<string, unknown> = {
        limit: clampLimit(configs.letterboxd.limit, 100),
      };
      if (raw.startsWith('http://') || raw.startsWith('https://')) {
        cfg.url = raw;
      } else if (raw) {
        cfg.username = raw;
      }
      return cfg;
    }
    case 'custom_json':
    case 'custom_rss': {
      const feed = configs[provider];
      const cfg: Record<string, unknown> = {
        url: feed.url.trim(),
        default_media_type: feed.default_media_type,
        limit: clampLimit(feed.limit, 200),
      };
      if (feed.auth_header_name.trim()) {
        cfg.auth_header_name = feed.auth_header_name.trim();
      }
      return cfg;
    }
    case 'simkl': {
      const s = configs.simkl;
      return {
        list_kind: s.list_kind,
        media_scope: s.media_scope,
        limit: clampLimit(s.limit, 200),
      };
    }
    case 'anilist': {
      const a = configs.anilist;
      return {
        status: a.status,
        limit: clampLimit(a.limit, 200),
      };
    }
    case 'myanimelist': {
      const m = configs.myanimelist;
      return {
        status: m.status,
        limit: clampLimit(m.limit, 200),
      };
    }
  }
}

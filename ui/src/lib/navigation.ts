/**
 * Declarative navigation registry, topbar breadcrumb resolver, and URL safety helpers.
 *
 * Defines Activity and Settings sidebar structures with per-item RBAC permissions, resolves the
 * first accessible settings path for a principal, and validates safe internal redirects and HTTP URLs.
 */
import type { LibraryResponse, VirtualLibrarySummary } from '@/api/libraries';

export type ActivityIconName =
  | 'queue'
  | 'streaming'
  | 'wanted'
  | 'unmatched'
  | 'requests'
  | 'calendar'
  | 'collections'
  | 'discover'
  | 'analytics';

export interface ActivityNavItem {
  id: string;
  to: string;
  labelKey: string;
  icon: ActivityIconName;
  permission?: string;
  /** Any-of permissions (alternative to single `permission`). */
  permissions?: string[];
  /** Hidden for non-operator Requester Mode users. */
  operatorOnly?: boolean;
  /** Shown only when at least one Tracearr or Tautulli monitor is connected and enabled. */
  requiresActivityMonitor?: boolean;
}

export interface SettingsNavItem {
  id: string;
  to: string;
  labelKey: string;
  descKey: string;
  keywords: string[];
  permissions: string[];
  actionPrefixes: string[];
}

export interface SettingsNavGroup {
  id: string;
  labelKey: string;
  items: SettingsNavItem[];
}

/**
 * Operational priority order locked in docs/MARQUEE_V2_DESIGN.md Section 2.2:
 * Queue -> Wanted -> Unmatched -> Calendar -> Collections -> Discover
 */
export const ACTIVITY_NAV_ITEMS: ActivityNavItem[] = [
  {
    id: 'queue',
    to: '/queue',
    labelKey: 'nav.items.queue',
    icon: 'queue',
    permission: 'queue.view',
  },
  {
    id: 'streaming',
    to: '/streaming',
    labelKey: 'nav.items.streaming',
    icon: 'streaming',
    permission: 'queue.view',
    operatorOnly: true,
    requiresActivityMonitor: true,
  },
  {
    id: 'wanted',
    to: '/wanted',
    labelKey: 'nav.items.wanted',
    icon: 'wanted',
    permission: 'library.view',
    operatorOnly: true,
  },
  {
    id: 'unmatched',
    to: '/unmatched',
    labelKey: 'nav.items.unmatched',
    icon: 'unmatched',
    permission: 'library.manage',
    operatorOnly: true,
  },
  {
    id: 'requests',
    to: '/requests',
    labelKey: 'nav.items.requests',
    icon: 'requests',
    permissions: ['requests.create', 'requests.manage'],
  },
  {
    id: 'calendar',
    to: '/calendar',
    labelKey: 'nav.items.calendar',
    icon: 'calendar',
    permission: 'calendar.view',
  },
  {
    id: 'collections',
    to: '/collections',
    labelKey: 'nav.items.collections',
    icon: 'collections',
    permission: 'library.view',
  },
  {
    id: 'discover',
    to: '/discover',
    labelKey: 'nav.items.discover',
    icon: 'discover',
    permissions: ['library.view', 'requests.create'],
  },
  {
    id: 'analytics',
    to: '/analytics',
    labelKey: 'nav.items.analytics',
    icon: 'analytics',
    permission: 'library.view',
    operatorOnly: true,
  },
];

/**
 * All 4 groups (18 settings pages) for Settings Mode.
 */
export const SETTINGS_NAV_GROUPS: SettingsNavGroup[] = [
  {
    id: 'media-libraries',
    labelKey: 'nav.settingsGroups.mediaLibraries',
    items: [
      {
        id: 'libraries',
        to: '/settings/libraries',
        labelKey: 'nav.settingsPages.libraries.label',
        descKey: 'nav.settingsPages.libraries.desc',
        keywords: [
          'libraries', 'root', 'folders', 'scan', 'virtual', 'paths', 'monitor', 'availability',
          'tags', 'labels', 'organize',
        ],
        permissions: ['system.settings', 'library.manage'],
        actionPrefixes: ['/settings/libraries'],
      },
      {
        id: 'versions',
        to: '/settings/versions',
        labelKey: 'nav.settingsPages.versions.label',
        descKey: 'nav.settingsPages.versions.desc',
        keywords: [
          'versions', 'routing', 'rules', 'multi-library', 'reconcile', '4k', 'kids', 'folder',
          'layout', 'simulator',
        ],
        permissions: ['system.settings', 'library.manage'],
        actionPrefixes: ['/settings/versions'],
      },
      {
        id: 'media-management',
        to: '/settings/media-management',
        labelKey: 'nav.settingsPages.mediaManagement.label',
        descKey: 'nav.settingsPages.mediaManagement.desc',
        keywords: [
          'naming', 'rename', 'hardlink', 'import', 'recycle', 'readonly', 'safe mode',
          'organize', 'bulk', 'subtitles', 'sidecar', 'nfo', 'ffprobe', 'mediainfo',
          'chmod', 'permissions', 'free space', 'empty folders',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/media-management'],
      },
      {
        id: 'retention',
        to: '/settings/retention',
        labelKey: 'nav.settingsPages.retention.label',
        descKey: 'nav.settingsPages.retention.desc',
        keywords: [
          'retention', 'cleanup', 'leaving soon', 'prune', 'downgrade', 'disk', 'watermark',
          'maintainerr', 'janitorr', 'watch sync', 'grace',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/retention'],
      },
      {
        id: 'subtitles',
        to: '/settings/subtitles',
        labelKey: 'nav.settingsPages.subtitles.label',
        descKey: 'nav.settingsPages.subtitles.desc',
        keywords: [
          'subtitles', 'bazarr', 'opensubtitles', 'subdl', 'subsource', 'subvault',
          'animetosho', 'jimaku', 'forced', 'sdh', 'sync', 'srt', 'ass',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/subtitles'],
      },
      {
        id: 'quality',
        to: '/settings/quality',
        labelKey: 'nav.settingsPages.quality.label',
        descKey: 'nav.settingsPages.quality.desc',
        keywords: [
          'quality', 'profiles', 'custom formats', 'trash', 'profilarr', '4k', 'hdr',
          'bad groups', 'seadex', 'scoring', 'size limits', 'release profiles', 'delay',
          'delay profiles', 'protocol',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/quality'],
      },
      {
        id: 'metadata',
        to: '/settings/metadata',
        labelKey: 'nav.settingsPages.metadata.label',
        descKey: 'nav.settingsPages.metadata.desc',
        keywords: [
          'tmdb', 'tvdb', 'relay', 'tvmaze', 'anime', 'fribb', 'imdb', 'ratings', 'posters',
          'metadata', 'language', 'region', 'adult', 'episode ordering', 'artwork', 'cache', 'covers',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/metadata'],
      },
    ],
  },
  {
    id: 'acquisition',
    labelKey: 'nav.settingsGroups.acquisition',
    items: [
      {
        id: 'indexers',
        to: '/settings/indexers',
        labelKey: 'nav.settingsPages.indexers.label',
        descKey: 'nav.settingsPages.indexers.desc',
        keywords: [
          'indexers', 'prowlarr', 'torznab', 'newznab', 'rss', 'sweep', 'automation',
          'tracker', 'backoff', 'search',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/indexers'],
      },
      {
        id: 'downloads',
        to: '/settings/downloads',
        labelKey: 'nav.settingsPages.downloads.label',
        descKey: 'nav.settingsPages.downloads.desc',
        keywords: [
          'download', 'clients', 'qbittorrent', 'sabnzbd', 'nzbget', 'transmission', 'deluge',
          'rtorrent', 'remote path', 'cdh', 'stalled', 'seed', 'blocklist', 'hygiene',
          'blocked extensions', 'extensions', 'no video', 'cross-seed', 'webhook',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/downloads'],
      },
      {
        id: 'import-lists',
        to: '/settings/import-lists',
        labelKey: 'nav.settingsPages.importLists.label',
        descKey: 'nav.settingsPages.importLists.desc',
        keywords: [
          'import', 'lists', 'mdblist', 'trakt', 'tmdb', 'plex', 'letterboxd', 'simkl',
          'anilist', 'myanimelist', 'json', 'rss', 'discover', 'shelves', 'auto-add', 'sync',
          'exclusions',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/import-lists'],
      },
    ],
  },
  {
    id: 'connections',
    labelKey: 'nav.settingsGroups.connections',
    items: [
      {
        id: 'media-servers',
        to: '/settings/media-servers',
        labelKey: 'nav.settingsPages.mediaServers.label',
        descKey: 'nav.settingsPages.mediaServers.desc',
        keywords: ['plex', 'jellyfin', 'emby', 'silo', 'media servers', 'refresh'],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/media-servers'],
      },
      {
        id: 'activity-monitors',
        to: '/settings/activity-monitors',
        labelKey: 'nav.settingsPages.activityMonitors.label',
        descKey: 'nav.settingsPages.activityMonitors.desc',
        keywords: [
          'tracearr', 'tautulli', 'activity', 'monitoring', 'streaming', 'now playing',
          'terminate', 'violations', 'watch history', 'streams',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/activity-monitors'],
      },
      {
        id: 'notifications',
        to: '/settings/notifications',
        labelKey: 'nav.settingsPages.notifications.label',
        descKey: 'nav.settingsPages.notifications.desc',
        keywords: [
          'notifications', 'discord', 'ntfy', 'gotify', 'pushover', 'telegram', 'webhook',
          'alerts', 'email', 'smtp', 'apprise', 'script',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/notifications'],
      },
      {
        id: 'integrations',
        to: '/settings/integrations',
        labelKey: 'nav.settingsPages.integrations.label',
        descKey: 'nav.settingsPages.integrations.desc',
        keywords: [
          'recyclarr', 'profilarr', 'arr', 'seerr', 'jellyseerr', 'bazarr', 'homepage',
          'external', 'openapi', 'radarr', 'sonarr', 'api keys', 'tokens', 'presets',
          'nzb360', 'lunasea', 'maintainerr', 'huntarr',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/integrations'],
      },
    ],
  },
  {
    id: 'access-system',
    labelKey: 'nav.settingsGroups.accessSystem',
    items: [
      {
        id: 'users',
        to: '/settings/users',
        labelKey: 'nav.settingsPages.users.label',
        descKey: 'nav.settingsPages.users.desc',
        keywords: [
          'users', 'roles', 'rbac', 'permissions', 'admin', 'iam', 'accounts', 'requests',
          'invites', 'watchlist', 'quotas', 'limits', 'profiles', 'auto-approve', 'requester',
          'plex',
        ],
        permissions: ['system.users', 'requests.manage', 'system.settings'],
        actionPrefixes: ['/settings/users'],
      },
      {
        id: 'auth',
        to: '/settings/auth',
        labelKey: 'nav.settingsPages.auth.label',
        descKey: 'nav.settingsPages.auth.desc',
        keywords: [
          'auth', 'oidc', 'sso', 'plex', 'jellyfin', 'emby', 'forward auth', 'authelia',
          'authentik', 'session lifetime', 'login',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/auth'],
      },
      {
        id: 'general',
        to: '/settings/general',
        labelKey: 'nav.settingsPages.general.label',
        descKey: 'nav.settingsPages.general.desc',
        keywords: [
          'general', 'instance', 'name', 'timezone', 'network', 'urls', 'public_url', 'proxy',
          'trusted', 'headers', 'diagnostics', 'csp', 'iframe', 'frame',
        ],
        permissions: ['system.settings'],
        actionPrefixes: ['/settings/general'],
      },
      {
        id: 'system',
        to: '/settings/system',
        labelKey: 'nav.settingsPages.system.label',
        descKey: 'nav.settingsPages.system.desc',
        keywords: [
          'system', 'health', 'logs', 'log level', 'backups', 'restore', 'tasks', 'schedules',
          'cron', 'disk', 'sse', 'ffprobe', 'version', 'database', 'audit', 'audit log', 'security',
        ],
        permissions: ['system.settings', 'system.audit'],
        actionPrefixes: ['/settings/system'],
      },
    ],
  },
];

/**
 * Personal account shortcuts indexed in GlobalSearch (accessible via the topbar user menu
 * rather than cluttering the admin Settings sidebar).
 */
export const ACCOUNT_NAV_ITEMS: SettingsNavItem[] = [
  {
    id: 'account-appearance',
    to: '/account/appearance',
    labelKey: 'nav.settingsPages.appearance.label',
    descKey: 'nav.settingsPages.appearance.desc',
    keywords: ['appearance', 'theme', 'dark', 'light', 'color', 'radius', 'language', 'locale', 'ui'],
    permissions: [],
    actionPrefixes: [],
  },
  {
    id: 'account-profile',
    to: '/account/profile',
    labelKey: 'nav.settingsPages.profile.label',
    descKey: 'nav.settingsPages.profile.desc',
    keywords: ['profile', 'account', 'password', 'change password', 'sessions', 'personal', 'api keys', 'lists'],
    permissions: [],
    actionPrefixes: [],
  },
  {
    id: 'account-rewind',
    to: '/account/rewind',
    labelKey: 'nav.items.rewind',
    descKey: 'rewind.subtitle',
    keywords: ['rewind', 'recap', 'stats', 'watch history', 'year in review', 'tastemaker'],
    permissions: [],
    actionPrefixes: [],
  },
];

export interface TopbarContext {
  section: string;
  title: string;
}

export function resolveTopbarContext(
  path: string,
  params: Record<string, string | string[] | undefined>,
  libraries: LibraryResponse[],
  virtualLibraries: VirtualLibrarySummary[],
  t: (key: string) => string,
): TopbarContext {
  if (path === '/') {
    return { section: t('nav.sections.overview'), title: t('nav.items.dashboard') };
  }

  if (path.startsWith('/library/')) {
    const libId = String(params.libraryId ?? '');
    const lib = libraries.find((l) => String(l.id) === libId);
    return {
      section: t('nav.sections.libraries'),
      title: lib?.name || `Library ${libId}`,
    };
  }

  if (path.startsWith('/virtual-library/')) {
    const vId = String(params.virtualLibraryId ?? '');
    const vlib = virtualLibraries.find((v) => String(v.id) === vId);
    return {
      section: t('nav.sections.virtual'),
      title: vlib?.name || `Virtual ${vId}`,
    };
  }

  const activityHit = ACTIVITY_NAV_ITEMS.find((item) => path === item.to || path.startsWith(`${item.to}/`));
  if (activityHit) {
    return {
      section: t('nav.sections.activity'),
      title: t(activityHit.labelKey),
    };
  }

  if (path === '/account/appearance') {
    return { section: t('nav.sections.account'), title: t('nav.items.appearance') };
  }
  if (path === '/account/profile') {
    return { section: t('nav.sections.account'), title: t('nav.items.profile') };
  }
  if (path === '/account/rewind') {
    return { section: t('nav.sections.account'), title: t('nav.items.rewind') };
  }
  if (path === '/discover/matchmaker') {
    return { section: t('nav.sections.activity'), title: t('discover.matchmaker.title') };
  }
  if (path === '/search') {
    return { section: t('nav.sections.search'), title: t('nav.items.searchPage') };
  }

  if (path.startsWith('/settings')) {
    for (const group of SETTINGS_NAV_GROUPS) {
      const hit = group.items.find((item) => path === item.to || path.startsWith(`${item.to}/`));
      if (hit) {
        return {
          section: `${t('nav.sections.settings')} · ${t(group.labelKey)}`,
          title: t(hit.labelKey),
        };
      }
    }
    return { section: t('nav.sections.settings'), title: t('nav.items.settings') };
  }

  return { section: t('nav.sections.overview'), title: t('app.name') };
}

/**
 * Returns the target `/settings/*` path accessible to a principal:
 * prefers `preferredPath` (e.g. last visited settings page) when it matches a valid permitted
 * settings route, otherwise selects the first permitted settings route in sidebar order
 * (starting with `/settings/libraries`).
 */
export function firstAccessibleSettingsPath(
  hasAnyPermission: (perms: string[]) => boolean,
  preferredPath?: string | null,
): string | null {
  if (preferredPath && preferredPath.startsWith('/settings/')) {
    for (const group of SETTINGS_NAV_GROUPS) {
      const hit = group.items.find(
        (item) =>
          item.to.startsWith('/settings/') &&
          (preferredPath === item.to || preferredPath.startsWith(`${item.to}/`)),
      );
      if (hit && hasAnyPermission(hit.permissions)) {
        return hit.to;
      }
    }
  }
  for (const group of SETTINGS_NAV_GROUPS) {
    for (const item of group.items) {
      if (item.to.startsWith('/settings/') && hasAnyPermission(item.permissions)) {
        return item.to;
      }
    }
  }
  return null;
}

/**
 * Validates a post-login redirect target so only safe in-app relative paths are allowed.
 * Rejects protocol-relative URLs (`//evil.com`), backslashes, control characters, and auth routes.
 */
export function sanitizeRedirectPath(raw: unknown): string {
  if (typeof raw !== 'string') return '/';
  const trimmed = raw.trim();
  if (!trimmed || !trimmed.startsWith('/')) return '/';
  if (trimmed.startsWith('//') || trimmed.includes('\\')) return '/';
  if (/[\u0000-\u001f\u007f]/.test(trimmed)) return '/';
  const rawPathOnly = trimmed.split(/[?#]/, 1)[0] || '/';
  const pathOnly = rawPathOnly.toLowerCase().replace(/\/+$/, '') || '/';
  if (
    pathOnly === '/login' ||
    pathOnly === '/setup' ||
    pathOnly === '/auth/oidc/callback' ||
    pathOnly.startsWith('/auth/')
  ) {
    return '/';
  }
  return trimmed;
}

/** Validates that an external URL uses an explicit `https:` or `http:` scheme. */
export function isSafeHttpUrl(raw: string | null | undefined): boolean {
  if (!raw || typeof raw !== 'string') return false;
  try {
    const parsed = new URL(raw);
    return parsed.protocol === 'https:' || parsed.protocol === 'http:';
  } catch {
    return false;
  }
}

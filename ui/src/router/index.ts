/**
 * Vue Router configuration, RBAC route metadata, and navigation/session guards.
 *
 * Respects `PUBLIC_URL` subpath bases via `createWebHistory(resolveBasePath() || '/')` and
 * enforces `auth.hydrateSession()`, setup redirects, and any-of route permissions.
 */
import { createRouter, createWebHistory, type RouteComponent, type RouteRecordRaw } from 'vue-router';
import { i18n } from '@/i18n';
import { resolveBasePath, setUnauthorizedHandler } from '@/lib/api';
import { firstAccessibleSettingsPath, sanitizeRedirectPath } from '@/lib/navigation';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';
import { useToastStore } from '@/stores/toasts';

declare module 'vue-router' {
  interface RouteMeta {
    /** Route is reachable without a session. */
    public?: boolean;
    /** Render without the AppShell chrome (login/setup). */
    noShell?: boolean;
    /** Any-of RBAC permissions required to open the route. */
    permissions?: string[];
  }
}

const settings = (
  path: string,
  name: string,
  component: () => Promise<RouteComponent>,
  permissions: string[] = ['system.settings'],
): RouteRecordRaw => ({
  path: `/settings/${path}`,
  name: `settings-${name}`,
  component,
  meta: { permissions },
});

export const routes: RouteRecordRaw[] = [
  {
    path: '/login',
    name: 'login',
    component: () => import('@/views/auth/LoginView.vue'),
    meta: { public: true, noShell: true },
  },
  {
    path: '/setup',
    name: 'setup',
    component: () => import('@/views/auth/SetupView.vue'),
    meta: { public: true, noShell: true },
  },
  {
    path: '/auth/oidc/callback',
    name: 'oidc-callback',
    component: () => import('@/views/auth/OidcCallbackView.vue'),
    meta: { public: true, noShell: true },
  },
  {
    path: '/invite/:code',
    name: 'invite-accept',
    component: () => import('@/views/auth/InviteAcceptView.vue'),
    props: (route) => ({ code: String(route.params.code) }),
    meta: { public: true, noShell: true },
  },

  { path: '/', name: 'dashboard', component: () => import('@/views/dashboard/DashboardView.vue') },
  {
    path: '/library/:libraryId',
    name: 'library',
    component: () => import('@/views/library/LibraryView.vue'),
    props: (route) => ({ libraryId: String(route.params.libraryId), virtualLibraryId: null }),
    meta: { permissions: ['library.view'] },
  },
  {
    path: '/virtual-library/:virtualLibraryId',
    name: 'virtual-library',
    component: () => import('@/views/library/LibraryView.vue'),
    props: (route) => ({ libraryId: null, virtualLibraryId: String(route.params.virtualLibraryId) }),
    meta: { permissions: ['library.view'] },
  },
  {
    path: '/media/:id',
    name: 'media-detail',
    component: () => import('@/views/media/MediaDetailView.vue'),
    props: (route) => ({ id: String(route.params.id) }),
    meta: { permissions: ['library.view'] },
  },
  {
    path: '/person/:tmdbId',
    name: 'person-detail',
    component: () => import('@/views/people/PersonView.vue'),
    props: (route) => ({ tmdbId: String(route.params.tmdbId) }),
    meta: { permissions: ['library.view', 'requests.create'] },
  },
  {
    path: '/search',
    name: 'search',
    component: () => import('@/views/search/SearchView.vue'),
    meta: { permissions: ['library.view', 'requests.create'] },
  },

  {
    path: '/queue',
    name: 'queue',
    component: () => import('@/views/activity/QueueView.vue'),
    meta: { permissions: ['queue.view'] },
  },
  {
    path: '/streaming',
    name: 'streaming',
    component: () => import('@/views/activity/StreamingActivityView.vue'),
    meta: { permissions: ['queue.view'] },
  },
  {
    path: '/wanted',
    name: 'wanted',
    component: () => import('@/views/activity/WantedView.vue'),
    meta: { permissions: ['library.view'] },
  },
  {
    path: '/analytics',
    name: 'analytics',
    component: () => import('@/views/activity/AnalyticsView.vue'),
    meta: { permissions: ['library.view'] },
  },
  {
    path: '/unmatched',
    name: 'unmatched',
    component: () => import('@/views/activity/UnmatchedView.vue'),
    meta: { permissions: ['library.manage'] },
  },
  {
    path: '/requests',
    name: 'requests',
    component: () => import('@/views/activity/RequestsView.vue'),
    meta: { permissions: ['requests.create', 'requests.manage'] },
  },
  {
    path: '/calendar',
    name: 'calendar',
    component: () => import('@/views/calendar/CalendarView.vue'),
    meta: { permissions: ['calendar.view'] },
  },
  {
    path: '/collections',
    name: 'collections',
    component: () => import('@/views/collections/CollectionsView.vue'),
    meta: { permissions: ['library.view'] },
  },
  {
    path: '/discover',
    name: 'discover',
    component: () => import('@/views/discover/DiscoverView.vue'),
    meta: { permissions: ['library.view', 'requests.create'] },
  },
  {
    path: '/discover/matchmaker',
    name: 'discover-matchmaker',
    component: () => import('@/views/discover/MatchmakerView.vue'),
    meta: { permissions: ['library.view', 'requests.create'] },
  },
  {
    path: '/matchmaker/:code',
    redirect: (to) => ({
      path: '/discover/matchmaker',
      query: { code: String(to.params.code) },
    }),
  },
  {
    path: '/discover/:mediaType/:tmdbId',
    name: 'discover-detail',
    component: () => import('@/views/discover/DiscoverDetailView.vue'),
    props: (route) => ({
      mediaType: String(route.params.mediaType),
      tmdbId: String(route.params.tmdbId),
    }),
    meta: { permissions: ['library.view', 'requests.create'] },
  },

  {
    path: '/account/appearance',
    name: 'account-appearance',
    component: () => import('@/views/account/AppearanceSettings.vue'),
  },
  {
    path: '/account/profile',
    name: 'account-profile',
    component: () => import('@/views/account/ProfileView.vue'),
  },
  {
    path: '/account/rewind',
    name: 'account-rewind',
    component: () => import('@/views/account/RewindView.vue'),
  },

  {
    path: '/settings',
    redirect: () => {
      const auth = useAuthStore();
      const shell = useShellStore();
      return (
        firstAccessibleSettingsPath(
          (perms) => auth.hasAnyPermission(perms),
          shell.lastSettingsRoute,
        ) ?? '/'
      );
    },
  },
  settings('libraries', 'libraries', () => import('@/views/settings/LibrariesSettingsView.vue'), [
    'system.settings',
    'library.manage',
  ]),
  settings('versions', 'versions', () => import('@/views/settings/VersionsSettingsView.vue'), [
    'system.settings',
    'library.manage',
  ]),
  settings('media-management', 'media-management', () =>
    import('@/views/settings/MediaManagementSettingsView.vue'),
  ),
  settings('retention', 'retention', () =>
    import('@/views/settings/RetentionSettingsView.vue'),
  ),
  settings('subtitles', 'subtitles', () =>
    import('@/views/settings/SubtitlesSettingsView.vue'),
  ),
  settings('quality', 'quality', () => import('@/views/settings/QualitySettingsView.vue')),
  settings('metadata', 'metadata', () => import('@/views/settings/MetadataSettingsView.vue')),
  settings('indexers', 'indexers', () => import('@/views/settings/IndexersSettingsView.vue')),
  settings('downloads', 'downloads', () => import('@/views/settings/DownloadsSettingsView.vue')),
  settings('import-lists', 'import-lists', () => import('@/views/settings/ImportListsSettingsView.vue'), [
    'system.settings',
  ]),
  settings('media-servers', 'media-servers', () => import('@/views/settings/MediaServersSettingsView.vue')),
  settings('activity-monitors', 'activity-monitors', () => import('@/views/settings/ActivityMonitorsSettingsView.vue')),
  settings('notifications', 'notifications', () => import('@/views/settings/NotificationsSettingsView.vue')),
  settings('integrations', 'integrations', () => import('@/views/settings/IntegrationsSettingsView.vue')),
  settings('users', 'users', () => import('@/views/settings/UsersAccessSettingsView.vue'), [
    'system.users',
    'requests.manage',
    'system.settings',
  ]),
  settings('auth', 'auth', () => import('@/views/settings/AuthSettingsView.vue')),
  settings('general', 'general', () => import('@/views/settings/GeneralSettingsView.vue')),
  settings('system', 'system', () => import('@/views/settings/SystemSettingsView.vue'), [
    'system.settings',
    'system.audit',
  ]),

  // Backwards-compatible redirects for retired settings routes.
  {
    path: '/settings/tags',
    redirect: () => ({ path: '/settings/libraries', query: { tab: 'tags' } }),
  },
  {
    path: '/settings/iam',
    redirect: (to) => ({
      path: '/settings/users',
      query: { tab: to.query.tab === 'roles' ? 'roles' : 'users' },
    }),
  },
  {
    path: '/settings/requests',
    redirect: (to) => ({
      path: '/settings/users',
      query: { tab: to.query.tab === 'defaults' ? 'defaults' : 'users' },
    }),
  },
  {
    path: '/settings/security',
    redirect: (to) => {
      const auth = useAuthStore();
      if (to.query.tab === 'audit' && auth.hasPermission('system.audit')) {
        return { path: '/settings/system', query: { tab: 'audit' } };
      }
      if (to.query.tab === 'sessions') {
        return '/account/profile';
      }
      if (auth.hasPermission('system.audit') && !auth.hasPermission('system.settings')) {
        return { path: '/settings/system', query: { tab: 'audit' } };
      }
      if (auth.hasPermission('system.settings')) {
        return { path: '/settings/integrations', query: { tab: 'keys' } };
      }
      return '/account/profile';
    },
  },

  { path: '/:pathMatch(.*)*', redirect: '/' },
];

export function createAppRouter() {
  const router = createRouter({
    history: createWebHistory(resolveBasePath() || '/'),
    routes,
    scrollBehavior(to, from, saved) {
      if (saved) return saved;
      if (to.path === from.path) return false;
      return { top: 0 };
    },
  });

  setUnauthorizedHandler(() => {
    const auth = useAuthStore();
    if (!auth.isAuthenticated || auth.demoPreview) return;
    auth.handleSessionExpired();
    const current = router.currentRoute.value;
    if (!current.meta.public) {
      const redirect = sanitizeRedirectPath(current.fullPath);
      void router.replace({
        path: '/login',
        query: redirect !== '/' ? { redirect, reason: 'expired' } : { reason: 'expired' },
      });
    }
  });

  router.beforeEach(async (to) => {
    const auth = useAuthStore();
    if (!auth.ready) {
      await auth.bootstrap();
    }

    if (!auth.initialized) {
      if (to.name !== 'setup') {
        return { name: 'setup' };
      }
      return true;
    }

    if (to.name === 'setup') {
      if (auth.isAuthenticated && auth.hasPermission('system.settings') && to.query.wizard === '1') {
        return true;
      }
      return auth.isAuthenticated ? '/' : '/login';
    }

    if (to.meta.public) {
      if (to.name === 'login' && auth.isAuthenticated) {
        return '/';
      }
      return true;
    }

    if (!auth.isAuthenticated) {
      const redirect = sanitizeRedirectPath(to.fullPath);
      return { path: '/login', query: redirect !== '/' ? { redirect } : undefined };
    }

    const required = to.meta.permissions;
    if (required && required.length > 0 && !auth.hasAnyPermission(required)) {
      if (to.path !== '/') {
        useToastStore().warn(
          i18n.global.t('common.accessDenied'),
          i18n.global.t('common.accessDeniedDesc'),
        );
      }
      return to.path === '/' ? true : '/';
    }

    const shell = useShellStore();
    if (!shell.telemetryInitialized) {
      void shell.initShellTelemetry();
    }
    useJobsStore().wire();

    return true;
  });

  return router;
}

const router = createAppRouter();
export default router;

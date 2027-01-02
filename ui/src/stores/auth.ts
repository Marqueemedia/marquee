/**
 * Pinia store for authentication session state, RBAC permission helpers, and runtime safety flags.
 *
 * Owns principal bootstrap, local login/setup/logout, external auth adoption, Read-Only Safe Mode,
 * and recycle-bin state. Resets dependent stores (`shell`, `jobs`, `preferences`, `dashboard`)
 * across session transitions via a monotonic `sessionEpoch` guard.
 */
import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import {
  getAuthProviders,
  getAuthStatus,
  getCurrentUser,
  loginLocal,
  logoutSession,
  setupInitialAdmin,
  type AuthProvidersResponse,
  type LoginBody,
  type PrincipalResponse,
  type SetupBody,
} from '@/api/auth';
import {
  getMediaManagementConfig,
  getMediaManagementRuntime,
  getNamingReference,
} from '@/api/mediaManagement';
import { i18n } from '@/i18n';
import { ApiClientError } from '@/lib/api';
import { useAppearanceStore } from './appearance';
import { useDashboardStore } from './dashboard';
import { useJobsStore } from './jobs';
import { usePreferencesStore } from './preferences';
import { useShellStore } from './shell';

const DEMO_PRINCIPAL: PrincipalResponse = {
  user_id: '00000000-0000-0000-0000-000000000001',
  username: 'admin',
  email: 'admin@example.com',
  roles: ['Admin'],
  permissions: [
    'library.view',
    'library.manage',
    'library.delete',
    'calendar.view',
    'queue.view',
    'queue.manage',
    'system.settings',
    'system.users',
    'system.audit',
    'requests.create',
    'requests.auto_approve',
    'requests.unlimited',
    'requests.manage',
    'lists.personal',
  ],
  read_only_mode: false,
  recycle_bin_path: null,
};

export const useAuthStore = defineStore('auth', () => {
  const initialized = ref<boolean>(true);
  const principal = ref<PrincipalResponse | null>(null);
  const ready = ref<boolean>(false);
  const loading = ref<boolean>(false);
  const demoPreview = ref<boolean>(false);
  const readOnlyMode = ref<boolean>(false);
  const readOnlyEnvLocked = ref<boolean>(false);
  const recycleBinEnabled = ref<boolean>(false);
  const recycleBinPath = ref<string | null>(null);
  const providers = ref<AuthProvidersResponse | null>(null);

  let sessionEpoch = 0;
  let bootstrapPromise: Promise<void> | null = null;

  function applyPrincipalRuntimeFlags(user: PrincipalResponse | null): void {
    if (!user) {
      readOnlyMode.value = false;
      readOnlyEnvLocked.value = false;
      recycleBinEnabled.value = false;
      recycleBinPath.value = null;
      return;
    }
    if (typeof user.read_only_mode === 'boolean') {
      readOnlyMode.value = user.read_only_mode;
    }
    if ('recycle_bin_path' in user) {
      const normalized = user.recycle_bin_path?.trim() || null;
      recycleBinPath.value = normalized;
      recycleBinEnabled.value = Boolean(normalized);
    }
  }

  const isAuthenticated = computed(() => principal.value !== null);
  /** True when mutations are possible (not in Read-Only Safe Mode). */
  const canWrite = computed(() => !readOnlyMode.value);
  const canCreateRequests = computed(
    () => (hasPermission('requests.create') || hasPermission('requests.manage')) && canWrite.value,
  );
  const canWriteWatchlist = computed(
    () =>
      canWrite.value &&
      (hasPermission('requests.create') ||
        hasPermission('requests.manage') ||
        hasPermission('library.manage')),
  );
  const canManageRequests = computed(() => hasPermission('requests.manage') && canWrite.value);
  const isOperator = computed(() =>
    hasAnyPermission([
      'library.manage',
      'queue.view',
      'queue.manage',
      'system.settings',
      'system.users',
      'system.audit',
      'requests.manage',
    ]),
  );
  const isRequesterMode = computed(() => hasPermission('requests.create') && !isOperator.value);
  const username = computed(() => principal.value?.username ?? '');
  const initials = computed(() => {
    const name = principal.value?.username?.trim() || 'MQ';
    return name.slice(0, 2).toUpperCase();
  });

  function hasPermission(perm: string): boolean {
    if (!principal.value) return false;
    return principal.value.permissions.includes(perm);
  }

  function hasAnyPermission(perms: string[]): boolean {
    if (perms.length === 0) return true;
    return perms.some((p) => hasPermission(p));
  }

  async function loadProviders(): Promise<AuthProvidersResponse | null> {
    try {
      providers.value = await getAuthProviders();
    } catch {
      providers.value = null;
    }
    return providers.value;
  }

  /** Reads app-level Read-Only Safe Mode & recycle-bin flags for any authenticated user. */
  async function refreshReadOnlyMode(expectedEpoch = sessionEpoch): Promise<void> {
    if (!hasPermission('library.view')) {
      try {
        const fresh = await getCurrentUser();
        if (
          expectedEpoch !== sessionEpoch ||
          !principal.value ||
          !fresh ||
          typeof fresh !== 'object' ||
          !('user_id' in fresh)
        ) {
          return;
        }
        syncPrincipal(fresh);
      } catch {
        // keep previous value
      }
      return;
    }
    try {
      const rt = await getMediaManagementRuntime();
      if (expectedEpoch !== sessionEpoch || !principal.value) return;
      readOnlyEnvLocked.value = Boolean(rt.read_only_env_locked);
      readOnlyMode.value = Boolean(rt.read_only_env_locked || rt.read_only_mode);
      recycleBinEnabled.value = Boolean(rt.recycle_bin_enabled);
      recycleBinPath.value = rt.recycle_bin_path ?? null;
    } catch {
      if (expectedEpoch !== sessionEpoch || !principal.value) return;
      // Fallback for older servers where only system.settings endpoints exist
      if (!hasPermission('system.settings')) return;
      try {
        const [cfg, refInfo] = await Promise.all([
          getMediaManagementConfig(),
          getNamingReference().catch(() => null),
        ]);
        if (expectedEpoch !== sessionEpoch || !principal.value) return;
        readOnlyEnvLocked.value = Boolean(refInfo?.read_only_env_locked);
        readOnlyMode.value = Boolean(refInfo?.read_only_env_locked || cfg.read_only_mode);
        recycleBinPath.value = cfg.recycle_bin_path?.trim() || null;
        recycleBinEnabled.value = Boolean(recycleBinPath.value);
      } catch {
        // keep previous value
      }
    }
  }

  /** Post-login hydration: per-user preferences (appearance etc.) + read-only state. */
  async function hydrateSession(expectedEpoch = sessionEpoch): Promise<void> {
    if (!principal.value || demoPreview.value || expectedEpoch !== sessionEpoch) return;
    const prefs = usePreferencesStore();
    const [doc] = await Promise.all([prefs.load(), refreshReadOnlyMode(expectedEpoch)]);
    if (expectedEpoch !== sessionEpoch || !principal.value) return;
    if (doc && typeof doc === 'object' && 'appearance' in doc) {
      useAppearanceStore().hydrateFromServer(doc);
    }
  }

  function clearSessionState(): void {
    sessionEpoch += 1;
    useShellStore().teardownShellTelemetry();
    principal.value = null;
    demoPreview.value = false;
    readOnlyMode.value = false;
    readOnlyEnvLocked.value = false;
    recycleBinEnabled.value = false;
    recycleBinPath.value = null;
    usePreferencesStore().reset();
    useJobsStore().reset();
    useDashboardStore().reset();
  }

  async function bootstrap(): Promise<void> {
    if (bootstrapPromise) return bootstrapPromise;
    const run = (async () => {
      loading.value = true;
      demoPreview.value = false;
      const epoch = ++sessionEpoch;
      try {
        const status = await getAuthStatus();
        if (epoch !== sessionEpoch) return;
        initialized.value = status.initialized;
        if (!status.initialized) {
          principal.value = null;
          return;
        }
        try {
          const user = await getCurrentUser();
          if (epoch !== sessionEpoch) return;
          principal.value = user;
          applyPrincipalRuntimeFlags(user);
          void hydrateSession(epoch);
        } catch {
          if (epoch === sessionEpoch) {
            principal.value = null;
          }
        }
      } catch (err) {
        if (epoch !== sessionEpoch) return;
        // Only enable standalone preview when Vite dev server runs without marquee-server
        const isNetworkOrProxyUnavailable =
          !(err instanceof ApiClientError) || err.status === 502 || err.status === 503 || err.status === 504;
        if (import.meta.env.DEV && isNetworkOrProxyUnavailable) {
          initialized.value = true;
          principal.value = DEMO_PRINCIPAL;
          demoPreview.value = true;
        } else {
          initialized.value = true;
          principal.value = null;
        }
      } finally {
        ready.value = true;
        loading.value = false;
      }
    })();
    bootstrapPromise = run.finally(() => {
      if (bootstrapPromise === run) bootstrapPromise = null;
    });
    return bootstrapPromise;
  }

  /** Verifies that the browser retained the session cookie before adopting the principal. */
  async function verifyAndAdoptSession(fallback: PrincipalResponse): Promise<PrincipalResponse> {
    let live: unknown;
    try {
      live = await getCurrentUser();
    } catch (err) {
      if (err instanceof ApiClientError && err.status === 401) {
        throw new ApiClientError(
          401,
          i18n.global.t('auth.login.cookieRejected'),
          'session_cookie_rejected',
          err.requestId,
          err.details,
        );
      }
      throw err;
    }
    const resolved =
      live && typeof live === 'object' && 'user_id' in live && typeof live.user_id === 'string'
        ? (live as PrincipalResponse)
        : fallback;
    adoptPrincipal(resolved);
    return resolved;
  }

  async function login(body: LoginBody): Promise<PrincipalResponse> {
    const user = await loginLocal(body);
    return verifyAndAdoptSession(user);
  }

  /** Adopt a principal established by an external flow (OIDC callback, Plex, Jellyfin, Forward-Auth, Invite). */
  function adoptPrincipal(user: PrincipalResponse): void {
    if ((principal.value && principal.value.user_id !== user.user_id) || demoPreview.value) {
      clearSessionState();
    }
    const epoch = ++sessionEpoch;
    initialized.value = true;
    principal.value = user;
    applyPrincipalRuntimeFlags(user);
    demoPreview.value = false;
    void hydrateSession(epoch);
  }

  async function setup(body: SetupBody): Promise<PrincipalResponse> {
    const user = await setupInitialAdmin(body);
    return verifyAndAdoptSession(user);
  }

  async function logout(): Promise<void> {
    const wasDemo = demoPreview.value;
    clearSessionState();
    if (!wasDemo) {
      await logoutSession().catch(() => undefined);
    }
  }

  /** Updates the active principal from a live `/auth/me` refresh without tearing down session state. */
  function syncPrincipal(fresh: PrincipalResponse): void {
    if (demoPreview.value) return;
    principal.value = fresh;
    applyPrincipalRuntimeFlags(fresh);
  }

  /** Called when any API call returns 401 (expired/revoked session). */
  function handleSessionExpired(): void {
    if (!principal.value || demoPreview.value) return;
    clearSessionState();
  }

  function toggleDemoReadOnly(): void {
    if (!demoPreview.value) return;
    readOnlyMode.value = !readOnlyMode.value;
  }

  return {
    initialized,
    principal,
    ready,
    loading,
    demoPreview,
    readOnlyMode,
    readOnlyEnvLocked,
    recycleBinEnabled,
    recycleBinPath,
    providers,
    canWrite,
    canCreateRequests,
    canWriteWatchlist,
    canManageRequests,
    isOperator,
    isRequesterMode,
    isAuthenticated,
    username,
    initials,
    hasPermission,
    hasAnyPermission,
    bootstrap,
    login,
    verifyAndAdoptSession,
    adoptPrincipal,
    syncPrincipal,
    setup,
    logout,
    handleSessionExpired,
    loadProviders,
    refreshReadOnlyMode,
    toggleDemoReadOnly,
  };
});

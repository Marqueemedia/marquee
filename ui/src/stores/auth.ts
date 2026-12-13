import { computed, ref } from 'vue';
import { defineStore } from 'pinia';
import {
  getAuthStatus,
  getCurrentUser,
  loginLocal,
  logoutSession,
  setupInitialAdmin,
  type LoginBody,
  type PrincipalResponse,
  type SetupBody,
} from '@/api/auth';
import { ApiClientError, apiFetch } from '@/lib/api';
import type { components } from '@/api/schema';
import { useAppearanceStore } from './appearance';
import { useJobsStore } from './jobs';
import { usePreferencesStore } from './preferences';
import { useShellStore } from './shell';

type AuthProvidersResponse = components['schemas']['AuthProvidersResponse'];

const DEMO_PRINCIPAL: PrincipalResponse = {
  user_id: '00000000-0000-0000-0000-000000000001',
  username: 'admin',
  email: 'admin@homelab.local',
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

  function applyPrincipalRuntimeFlags(user: PrincipalResponse | null): void {
    if (!user) {
      readOnlyMode.value = false;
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
      providers.value = await apiFetch<AuthProvidersResponse>('/api/v1/auth/providers');
    } catch {
      providers.value = null;
    }
    return providers.value;
  }

  /** Reads app-level Read-Only Safe Mode & recycle-bin flags for any authenticated user. */
  async function refreshReadOnlyMode(): Promise<void> {
    if (!hasPermission('library.view')) return;
    try {
      const rt = await apiFetch<{
        read_only_mode?: boolean;
        read_only_env_locked?: boolean;
        recycle_bin_enabled?: boolean;
        recycle_bin_path?: string | null;
      }>('/api/v1/media-management/runtime');
      readOnlyEnvLocked.value = Boolean(rt.read_only_env_locked);
      readOnlyMode.value = Boolean(rt.read_only_env_locked || rt.read_only_mode);
      recycleBinEnabled.value = Boolean(rt.recycle_bin_enabled);
      recycleBinPath.value = rt.recycle_bin_path ?? null;
    } catch {
      // Fallback for older servers where only system.settings endpoints exist
      if (!hasPermission('system.settings')) return;
      try {
        const [cfg, refInfo] = await Promise.all([
          apiFetch<{ read_only_mode?: boolean; recycle_bin_path?: string | null }>('/api/v1/media-management/config'),
          apiFetch<{ read_only_env_locked?: boolean }>('/api/v1/media-management/naming/reference').catch(() => null),
        ]);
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
  async function hydrateSession(): Promise<void> {
    if (!principal.value || demoPreview.value) return;
    const prefs = usePreferencesStore();
    const [doc] = await Promise.all([prefs.load(), refreshReadOnlyMode()]);
    if (doc && typeof doc === 'object' && 'appearance' in doc) {
      useAppearanceStore().hydrateFromServer(doc);
    }
  }

  async function bootstrap(): Promise<void> {
    loading.value = true;
    demoPreview.value = false;
    try {
      const status = await getAuthStatus();
      initialized.value = status.initialized;
      if (!status.initialized) {
        principal.value = null;
        return;
      }
      try {
        principal.value = await getCurrentUser();
        applyPrincipalRuntimeFlags(principal.value);
        void hydrateSession();
      } catch (err) {
        if (err instanceof ApiClientError && err.status === 401) {
          principal.value = null;
        } else {
          principal.value = null;
        }
      }
    } catch (err) {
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
  }

  async function login(body: LoginBody): Promise<PrincipalResponse> {
    const user = await loginLocal(body);
    initialized.value = true;
    principal.value = user;
    applyPrincipalRuntimeFlags(user);
    demoPreview.value = false;
    void hydrateSession();
    return user;
  }

  /** Adopt a principal established by an external flow (OIDC callback, Plex, Jellyfin, Forward-Auth). */
  function adoptPrincipal(user: PrincipalResponse): void {
    initialized.value = true;
    principal.value = user;
    applyPrincipalRuntimeFlags(user);
    demoPreview.value = false;
    void hydrateSession();
  }

  async function setup(body: SetupBody): Promise<PrincipalResponse> {
    const user = await setupInitialAdmin(body);
    initialized.value = true;
    principal.value = user;
    applyPrincipalRuntimeFlags(user);
    demoPreview.value = false;
    void hydrateSession();
    return user;
  }

  async function logout(): Promise<void> {
    useShellStore().teardownShellTelemetry();
    if (!demoPreview.value) {
      await logoutSession().catch(() => undefined);
    }
    principal.value = null;
    demoPreview.value = false;
    readOnlyMode.value = false;
    readOnlyEnvLocked.value = false;
    recycleBinEnabled.value = false;
    recycleBinPath.value = null;
    usePreferencesStore().reset();
    useJobsStore().reset();
  }

  /** Called when any API call returns 401 (expired/revoked session). */
  function handleSessionExpired(): void {
    if (!principal.value || demoPreview.value) return;
    principal.value = null;
    usePreferencesStore().reset();
    useJobsStore().reset();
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
    isAuthenticated,
    username,
    initials,
    hasPermission,
    hasAnyPermission,
    bootstrap,
    login,
    adoptPrincipal,
    setup,
    logout,
    handleSessionExpired,
    loadProviders,
    refreshReadOnlyMode,
    toggleDemoReadOnly,
  };
});

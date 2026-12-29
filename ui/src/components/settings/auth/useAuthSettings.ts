/**
 * Composable owning authentication settings state, tab navigation, dirty tracking,
 * OIDC/Plex/Jellyfin/Forward-Auth provider saves (with failed-save rollback), and test actions.
 */
import { computed, reactive, ref, type Ref } from 'vue';
import type { PageTabItem } from '@/components/primitives/types';
import type {
  PlexAuthModalMode,
  SavePlexAuthPayload,
} from '@/components/settings/auth/PlexAuthModal.vue';
import type {
  SaveForwardPayload,
  SaveOidcPayload,
} from '@/components/settings/auth/SsoProviderModal.vue';
import {
  DEFAULT_ROLE_NAMES,
  mapToRows,
  normalizeRole,
  rowsToMap,
  type AuthFormState,
  type AuthTab,
  type SsoProviderKind,
} from '@/components/settings/auth/types';
import { listRoles } from '@/api/iam';
import { listMediaServers, type MediaServerResponse } from '@/api/integrations';
import {
  getAuthSettings,
  getGeneralSettings,
  putAuthSettings,
  revokeExternalAuthUser,
  type AuthSettingsResponse,
  type UpdateAuthSettingsBody,
} from '@/api/settings';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { ApiClientError } from '@/lib/api';
import { resolvePublicOrigin, toFiniteInt } from '@/lib/formUtils';
import { useAuthStore } from '@/stores/auth';

export interface AuthTabReloadHandles {
  reloadPlexTab: () => Promise<void> | undefined;
  reloadPlexModal: () => Promise<void> | undefined;
  reloadJellyfinTab: () => Promise<void> | undefined;
}

export function useAuthSettings(handles: AuthTabReloadHandles) {
  const authStore = useAuthStore();
  const canManageExternalUsers = computed(() => authStore.hasPermission('system.users'));
  const canEditAuthSettings = computed(
    () => Boolean(authStore.principal?.roles?.includes('Admin')) && authStore.hasPermission('system.users'),
  );
  const canManageUsers = canEditAuthSettings;

  const AUTH_TAB_IDS = ['local', 'sso', 'plex', 'jellyfin'] as const;
  const activeTab = useSettingsTab<AuthTab>(() => AUTH_TAB_IDS, 'local');
  const loading = ref(true);
  const saving = ref(false);
  const error = ref('');
  const modalSaveError = ref('');
  const feedback = ref('');
  const hasOidcSecret = ref(false);
  const trustedProxiesConfigured = ref(false);
  const clearOidcSecret = ref(false);
  const confirmDisableLocal = ref(false);
  const loadedRoleNames = ref<string[]>([...DEFAULT_ROLE_NAMES]);
  const configuredPublicUrl = ref<string | null>(null);
  const mediaServers = ref<MediaServerResponse[]>([]);
  const initialJellyfinServerId = ref('');

  const pendingRevokeUser = ref<{
    provider: 'plex' | 'jellyfin';
    externalId: string;
    label: string;
  } | null>(null);
  const busyRevokeId = ref<string | null>(null);
  const revokeUserError = ref<string | null>(null);

  const plexModalOpen = ref(false);
  const plexModalMode = ref<PlexAuthModalMode>('add');
  const plexModalMachineId = ref<string | null>(null);
  const plexServerNames = reactive<Record<string, string>>({});
  const pendingRemovePlexMachineId = ref<string | null>(null);
  const removePlexError = ref<string | null>(null);

  const ssoModalOpen = ref(false);
  const ssoModalMode = ref<'add' | 'edit'>('add');
  const ssoModalKind = ref<SsoProviderKind | null>(null);
  const forwardSessionConfigured = ref(false);
  const pendingRemoveSso = ref<SsoProviderKind | null>(null);
  const removeSsoError = ref<string | null>(null);

  const jellyfinEmbyServers = computed(() =>
    mediaServers.value.filter((s) => s.server_type === 'jellyfin' || s.server_type === 'emby'),
  );

  const form = reactive<AuthFormState>({
    local_auth_enabled: true,
    session_lifetime_days: 14,
    oidc_client_secret: '',
    oidc: {
      enabled: false,
      display_name: 'SSO',
      issuer_url: '',
      client_id: '',
      scopes: 'openid profile email',
      auto_provision: false,
      default_role: 'Viewer',
      group_claim: 'groups',
      allow_insecure_tls: false,
    },
    oidc_group_rows: [],
    plex: {
      enabled: false,
      auto_provision: false,
      default_role: 'Viewer',
      require_server_access: true,
      allowed_machine_ids_text: '',
    },
    jellyfin: {
      enabled: false,
      server_url: '',
      server_type: 'jellyfin',
      auto_provision: false,
      default_role: 'Viewer',
      allow_insecure_tls: false,
    },
    forward_auth: {
      enabled: false,
      preset: 'authelia',
      user_header: 'Remote-User',
      email_header: 'Remote-Email',
      groups_header: 'Remote-Groups',
      group_delimiter: ',',
      auto_provision: false,
      default_role: 'Viewer',
    },
    forward_group_rows: [],
  });

  const savedSnapshot: Ref<string> = ref('');
  const lastSavedPayload: Ref<UpdateAuthSettingsBody | null> = ref(null);

  function currentSnapshot(): string {
    return JSON.stringify({
      local_auth_enabled: form.local_auth_enabled,
      session_lifetime_days: form.session_lifetime_days,
      oidc_client_secret: form.oidc_client_secret,
      clearOidcSecret: clearOidcSecret.value,
      oidc: form.oidc,
      oidc_group_rows: form.oidc_group_rows,
      plex: form.plex,
      jellyfin: form.jellyfin,
      forward_auth: form.forward_auth,
      forward_group_rows: form.forward_group_rows,
    });
  }

  const isDirty = computed(
    () => savedSnapshot.value !== '' && currentSnapshot() !== savedSnapshot.value,
  );

  const oidcRedirectUri = computed(() => {
    const base = resolvePublicOrigin(configuredPublicUrl.value);
    return base ? `${base}/auth/oidc/callback` : '/auth/oidc/callback';
  });

  const roleOptions = computed<string[]>(() => {
    const seen = new Set<string>(loadedRoleNames.value);
    for (const r of [
      form.oidc.default_role,
      form.plex.default_role,
      form.jellyfin.default_role,
      form.forward_auth.default_role,
      ...form.oidc_group_rows.map((row) => row.role),
      ...form.forward_group_rows.map((row) => row.role),
    ]) {
      if (r && r.trim()) seen.add(r.trim());
    }
    return Array.from(seen);
  });

  const anyExternalEnabled = computed(
    () =>
      form.oidc.enabled ||
      form.plex.enabled ||
      form.jellyfin.enabled ||
      form.forward_auth.enabled,
  );

  const oidcConfigured = computed(
    () =>
      form.oidc.enabled ||
      form.oidc.issuer_url.trim() !== '' ||
      form.oidc.client_id.trim() !== '',
  );

  const forwardConfigured = computed(
    () =>
      form.forward_auth.enabled ||
      forwardSessionConfigured.value ||
      form.forward_group_rows.length > 0 ||
      (form.forward_auth.preset !== 'authelia' &&
        form.forward_auth.preset !== 'custom' &&
        form.forward_auth.preset !== '') ||
      (form.forward_auth.user_header.trim() !== '' &&
        form.forward_auth.user_header.trim() !== 'Remote-User') ||
      (form.forward_auth.email_header.trim() !== '' &&
        form.forward_auth.email_header.trim() !== 'Remote-Email') ||
      (form.forward_auth.groups_header.trim() !== '' &&
        form.forward_auth.groups_header.trim() !== 'Remote-Groups'),
  );

  const ssoActiveCount = computed(
    () => (form.oidc.enabled ? 1 : 0) + (form.forward_auth.enabled ? 1 : 0),
  );

  const tabs = computed<PageTabItem[]>(() => [
    {
      id: 'local',
      label: 'Local & Sessions',
      count: form.local_auth_enabled ? 'ON' : undefined,
      tone: form.local_auth_enabled ? 'ok' : undefined,
    },
    {
      id: 'sso',
      label: 'SSO',
      count: ssoActiveCount.value > 0 ? 'ON' : undefined,
      tone: ssoActiveCount.value > 0 ? 'ok' : undefined,
    },
    {
      id: 'plex',
      label: 'Plex Auth',
      count: form.plex.enabled ? 'ON' : undefined,
      tone: form.plex.enabled ? 'ok' : undefined,
    },
    {
      id: 'jellyfin',
      label: 'Jellyfin / Emby',
      count: form.jellyfin.enabled ? 'ON' : undefined,
      tone: form.jellyfin.enabled ? 'ok' : undefined,
    },
  ]);

  function applyAuthResponse(a: AuthSettingsResponse): void {
    form.local_auth_enabled = a.local_auth_enabled;
    form.session_lifetime_days = a.session_lifetime_days;
    hasOidcSecret.value = Boolean(a.has_oidc_client_secret);
    trustedProxiesConfigured.value = Boolean(a.trusted_proxies_configured);
    form.oidc_client_secret = '';
    clearOidcSecret.value = false;
    confirmDisableLocal.value = false;

    form.oidc.enabled = Boolean(a.oidc.enabled);
    form.oidc.display_name = a.oidc.display_name || 'SSO';
    form.oidc.issuer_url = a.oidc.issuer_url || '';
    form.oidc.client_id = a.oidc.client_id || '';
    form.oidc.scopes = a.oidc.scopes || 'openid profile email';
    form.oidc.auto_provision = Boolean(a.oidc.auto_provision);
    form.oidc.default_role = normalizeRole(a.oidc.default_role);
    form.oidc.group_claim = a.oidc.group_claim || 'groups';
    form.oidc.allow_insecure_tls = Boolean(a.oidc.allow_insecure_tls);
    form.oidc_group_rows = mapToRows(a.oidc.group_role_map);

    form.plex.enabled = Boolean(a.plex.enabled);
    form.plex.auto_provision = Boolean(a.plex.auto_provision);
    form.plex.default_role = normalizeRole(a.plex.default_role);
    form.plex.require_server_access = a.plex.require_server_access ?? true;
    form.plex.allowed_machine_ids_text = (a.plex.allowed_machine_ids ?? []).join(', ');

    form.jellyfin.enabled = Boolean(a.jellyfin.enabled);
    form.jellyfin.server_url = a.jellyfin.server_url || '';
    form.jellyfin.server_type = a.jellyfin.server_type || 'jellyfin';
    form.jellyfin.auto_provision = Boolean(a.jellyfin.auto_provision);
    form.jellyfin.default_role = normalizeRole(a.jellyfin.default_role);
    form.jellyfin.allow_insecure_tls = Boolean(a.jellyfin.allow_insecure_tls);

    form.forward_auth.enabled = Boolean(a.forward_auth.enabled);
    form.forward_auth.preset = a.forward_auth.preset || 'custom';
    form.forward_auth.user_header = a.forward_auth.user_header ?? 'Remote-User';
    form.forward_auth.email_header = a.forward_auth.email_header ?? '';
    form.forward_auth.groups_header = a.forward_auth.groups_header ?? '';
    form.forward_auth.group_delimiter = a.forward_auth.group_delimiter || ',';
    form.forward_auth.auto_provision = Boolean(a.forward_auth.auto_provision);
    form.forward_auth.default_role = normalizeRole(a.forward_auth.default_role);
    form.forward_group_rows = mapToRows(a.forward_auth.group_role_map);

    savedSnapshot.value = currentSnapshot();
    lastSavedPayload.value = buildPayloadFromForm();
  }

  function buildPayloadFromForm(): UpdateAuthSettingsBody {
    const secretPayload = clearOidcSecret.value
      ? ''
      : form.oidc_client_secret.trim() || undefined;
    return {
      local_auth_enabled: form.local_auth_enabled,
      session_lifetime_days: toFiniteInt(form.session_lifetime_days, 30, { min: 1, max: 365 }),
      oidc: {
        enabled: form.oidc.enabled,
        display_name: form.oidc.display_name.trim() || 'SSO',
        issuer_url: form.oidc.issuer_url.trim(),
        client_id: form.oidc.client_id.trim(),
        scopes: form.oidc.scopes.trim() || 'openid profile email',
        auto_provision: form.oidc.auto_provision,
        default_role: form.oidc.default_role,
        group_claim: form.oidc.group_claim.trim() || 'groups',
        group_role_map: rowsToMap(form.oidc_group_rows),
        allow_insecure_tls: form.oidc.allow_insecure_tls,
      },
      oidc_client_secret: secretPayload,
      plex: {
        enabled: form.plex.enabled,
        auto_provision: form.plex.auto_provision,
        default_role: form.plex.default_role,
        require_server_access: form.plex.require_server_access,
        allowed_machine_ids: form.plex.allowed_machine_ids_text
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean),
      },
      jellyfin: {
        enabled: form.jellyfin.enabled,
        server_url: form.jellyfin.server_url.trim(),
        server_type: form.jellyfin.server_type,
        auto_provision: form.jellyfin.auto_provision,
        default_role: form.jellyfin.default_role,
        allow_insecure_tls: form.jellyfin.allow_insecure_tls,
      },
      forward_auth: {
        enabled: form.forward_auth.enabled,
        preset: form.forward_auth.preset,
        user_header: form.forward_auth.user_header.trim() || 'Remote-User',
        email_header: form.forward_auth.email_header.trim(),
        groups_header: form.forward_auth.groups_header.trim(),
        group_delimiter: form.forward_auth.group_delimiter || ',',
        auto_provision: form.forward_auth.auto_provision,
        default_role: form.forward_auth.default_role,
        group_role_map: rowsToMap(form.forward_group_rows),
      },
    };
  }

  async function load(): Promise<void> {
    loading.value = true;
    error.value = '';
    try {
      const [a, servers, rolesRes, generalRes] = await Promise.all([
        getAuthSettings(),
        listMediaServers().catch(() => [] as MediaServerResponse[]),
        canManageExternalUsers.value ? listRoles().catch(() => null) : Promise.resolve(null),
        getGeneralSettings().catch(() => null),
      ]);
      if (rolesRes && rolesRes.length > 0) {
        loadedRoleNames.value = rolesRes.map((r) => r.name);
      }
      if (generalRes) {
        configuredPublicUrl.value = generalRes.public_url ?? null;
      }
      mediaServers.value = servers;
      applyAuthResponse(a);

      if (!initialJellyfinServerId.value && jellyfinEmbyServers.value.length > 0) {
        const matched = jellyfinEmbyServers.value.find(
          (s) => s.base_url.replace(/\/+$/, '') === form.jellyfin.server_url.replace(/\/+$/, ''),
        );
        initialJellyfinServerId.value = String((matched ?? jellyfinEmbyServers.value[0]!).id);
      }
    } catch (err) {
      error.value =
        err instanceof ApiClientError ? err.message : 'Failed to load authentication settings.';
    } finally {
      loading.value = false;
    }
  }

  async function save(sectionOnly?: 'oidc' | 'forward' | 'plex'): Promise<boolean> {
    if (!canManageUsers.value) return false;
    saving.value = true;
    error.value = '';
    modalSaveError.value = '';
    feedback.value = '';
    try {
      const formPayload = buildPayloadFromForm();
      let payload: UpdateAuthSettingsBody = formPayload;
      if (sectionOnly && lastSavedPayload.value) {
        const base: UpdateAuthSettingsBody = {
          ...lastSavedPayload.value,
          oidc_client_secret: undefined,
        };
        if (sectionOnly === 'oidc') {
          payload = {
            ...base,
            oidc: formPayload.oidc,
            oidc_client_secret: formPayload.oidc_client_secret,
          };
        } else if (sectionOnly === 'forward') {
          payload = { ...base, forward_auth: formPayload.forward_auth };
        } else if (sectionOnly === 'plex') {
          payload = { ...base, plex: formPayload.plex };
        }
      }
      const saved = await putAuthSettings(payload);
      void authStore.loadProviders();
      if (sectionOnly) {
        // Preserve any unsaved drafts on other tabs while adopting the saved section & server metadata.
        const savedLocal = {
          local_auth_enabled: form.local_auth_enabled,
          session_lifetime_days: form.session_lifetime_days,
        };
        const savedConfirmDisable = confirmDisableLocal.value;
        const savedJellyfin = { ...form.jellyfin };
        applyAuthResponse(saved);
        form.local_auth_enabled = savedLocal.local_auth_enabled;
        form.session_lifetime_days = savedLocal.session_lifetime_days;
        confirmDisableLocal.value = savedConfirmDisable;
        Object.assign(form.jellyfin, savedJellyfin);
        feedback.value =
          sectionOnly === 'oidc'
            ? 'OIDC / SSO settings saved.'
            : sectionOnly === 'forward'
              ? 'Forward-Auth settings saved.'
              : 'Plex Auth settings saved.';
      } else {
        applyAuthResponse(saved);
        feedback.value = 'Authentication settings saved.';
      }
      return true;
    } catch (err) {
      const msg =
        err instanceof ApiClientError ? err.message : 'Failed to save authentication settings.';
      if (sectionOnly && (ssoModalOpen.value || plexModalOpen.value)) {
        modalSaveError.value = msg;
      } else {
        error.value = msg;
      }
      return false;
    } finally {
      saving.value = false;
    }
  }

  function requestRevokeUser(provider: 'plex' | 'jellyfin', externalId: string, label: string): void {
    if (!canManageExternalUsers.value) return;
    revokeUserError.value = null;
    pendingRevokeUser.value = { provider, externalId, label };
  }

  function closeRevokeModal(): void {
    pendingRevokeUser.value = null;
    revokeUserError.value = null;
  }

  async function confirmRevokeUser(): Promise<void> {
    if (!pendingRevokeUser.value || !canManageExternalUsers.value) return;
    const { provider, externalId, label } = pendingRevokeUser.value;
    busyRevokeId.value = externalId;
    revokeUserError.value = null;
    error.value = '';
    feedback.value = '';
    try {
      await revokeExternalAuthUser(provider, externalId);
      closeRevokeModal();
      feedback.value = `Revoked Marquee access for ${label}.`;
      if (provider === 'plex') {
        await Promise.all([
          handles.reloadPlexTab(),
          plexModalOpen.value && plexModalMode.value === 'users'
            ? handles.reloadPlexModal()
            : Promise.resolve(),
        ]);
      } else {
        await handles.reloadJellyfinTab();
      }
    } catch (err) {
      revokeUserError.value =
        err instanceof ApiClientError ? err.message : `Failed to revoke access for ${label}.`;
    } finally {
      busyRevokeId.value = null;
    }
  }

  function openAddSsoModal(): void {
    if (!canManageUsers.value) return;
    modalSaveError.value = '';
    ssoModalMode.value = 'add';
    ssoModalKind.value = null;
    ssoModalOpen.value = true;
  }

  function openEditSsoModal(kind: SsoProviderKind): void {
    if (!canManageUsers.value) return;
    modalSaveError.value = '';
    ssoModalMode.value = 'edit';
    ssoModalKind.value = kind;
    ssoModalOpen.value = true;
  }

  async function handleSaveOidc(payload: SaveOidcPayload): Promise<void> {
    const prevOidc = { ...form.oidc };
    const prevGroupRows = form.oidc_group_rows.map((r) => ({ ...r }));
    const prevSecret = form.oidc_client_secret;
    const prevClear = clearOidcSecret.value;

    Object.assign(form.oidc, payload.oidc);
    form.oidc_group_rows = payload.groupRows;
    form.oidc_client_secret = payload.secret;
    clearOidcSecret.value = payload.clearSecret;

    const ok = await save('oidc');
    if (ok) {
      ssoModalOpen.value = false;
    } else {
      Object.assign(form.oidc, prevOidc);
      form.oidc_group_rows = prevGroupRows;
      form.oidc_client_secret = prevSecret;
      clearOidcSecret.value = prevClear;
    }
  }

  async function handleSaveForward(payload: SaveForwardPayload): Promise<void> {
    const prevForward = { ...form.forward_auth };
    const prevGroupRows = form.forward_group_rows.map((r) => ({ ...r }));
    const prevConfigured = forwardSessionConfigured.value;

    Object.assign(form.forward_auth, payload.forward_auth);
    form.forward_group_rows = payload.groupRows;
    forwardSessionConfigured.value = true;

    const ok = await save('forward');
    if (ok) {
      ssoModalOpen.value = false;
    } else {
      Object.assign(form.forward_auth, prevForward);
      form.forward_group_rows = prevGroupRows;
      forwardSessionConfigured.value = prevConfigured;
    }
  }

  function requestRemoveSso(kind: SsoProviderKind): void {
    if (!canManageUsers.value) return;
    removeSsoError.value = null;
    pendingRemoveSso.value = kind;
  }

  function closeRemoveSsoModal(): void {
    pendingRemoveSso.value = null;
    removeSsoError.value = null;
  }

  async function handleToggleSso(kind: SsoProviderKind): Promise<void> {
    if (!canManageUsers.value) return;
    const prevOidcEnabled = form.oidc.enabled;
    const prevForwardEnabled = form.forward_auth.enabled;
    const prevForwardConfigured = forwardSessionConfigured.value;
    if (kind === 'oidc') {
      form.oidc.enabled = !form.oidc.enabled;
    } else {
      forwardSessionConfigured.value = true;
      form.forward_auth.enabled = !form.forward_auth.enabled;
    }
    const ok = await save(kind === 'oidc' ? 'oidc' : 'forward');
    if (!ok) {
      form.oidc.enabled = prevOidcEnabled;
      form.forward_auth.enabled = prevForwardEnabled;
      forwardSessionConfigured.value = prevForwardConfigured;
    }
  }

  async function confirmRemoveSso(): Promise<void> {
    const kind = pendingRemoveSso.value;
    if (!kind) return;
    removeSsoError.value = null;

    const prevOidc = { ...form.oidc };
    const prevOidcGroupRows = form.oidc_group_rows.map((r) => ({ ...r }));
    const prevOidcClientSecret = form.oidc_client_secret;
    const prevClearOidcSecret = clearOidcSecret.value;
    const prevForward = { ...form.forward_auth };
    const prevForwardGroupRows = form.forward_group_rows.map((r) => ({ ...r }));
    const prevForwardConfigured = forwardSessionConfigured.value;

    if (kind === 'oidc') {
      form.oidc.enabled = false;
      form.oidc.display_name = 'SSO';
      form.oidc.issuer_url = '';
      form.oidc.client_id = '';
      form.oidc.scopes = 'openid profile email';
      form.oidc.auto_provision = false;
      form.oidc.default_role = 'Viewer';
      form.oidc.group_claim = 'groups';
      form.oidc.allow_insecure_tls = false;
      form.oidc_group_rows = [];
      form.oidc_client_secret = '';
      clearOidcSecret.value = true;
    } else {
      form.forward_auth.enabled = false;
      form.forward_auth.preset = 'authelia';
      form.forward_auth.user_header = 'Remote-User';
      form.forward_auth.email_header = 'Remote-Email';
      form.forward_auth.groups_header = 'Remote-Groups';
      form.forward_auth.group_delimiter = ',';
      form.forward_auth.auto_provision = false;
      form.forward_auth.default_role = 'Viewer';
      form.forward_group_rows = [];
      forwardSessionConfigured.value = false;
    }
    const ok = await save(kind === 'oidc' ? 'oidc' : 'forward');
    if (ok) {
      closeRemoveSsoModal();
    } else {
      Object.assign(form.oidc, prevOidc);
      form.oidc_group_rows = prevOidcGroupRows;
      form.oidc_client_secret = prevOidcClientSecret;
      clearOidcSecret.value = prevClearOidcSecret;
      Object.assign(form.forward_auth, prevForward);
      form.forward_group_rows = prevForwardGroupRows;
      forwardSessionConfigured.value = prevForwardConfigured;
      removeSsoError.value = error.value || 'Failed to remove authentication provider.';
    }
  }

  function openAddPlexModal(): void {
    if (!canManageUsers.value) return;
    modalSaveError.value = '';
    plexModalMode.value = 'add';
    plexModalMachineId.value = null;
    plexModalOpen.value = true;
  }

  function openEditPlexModal(machineId: string | null): void {
    if (!canManageUsers.value) return;
    modalSaveError.value = '';
    plexModalMode.value = 'edit';
    plexModalMachineId.value = machineId;
    plexModalOpen.value = true;
  }

  function openPlexUsersModal(machineId: string | null): void {
    if (!canManageExternalUsers.value) return;
    modalSaveError.value = '';
    plexModalMode.value = 'users';
    plexModalMachineId.value = machineId;
    plexModalOpen.value = true;
  }

  function handlePlexServerDiscovered(machineId: string, name: string): void {
    if (machineId && name) {
      plexServerNames[machineId] = name;
    }
  }

  async function handleSavePlex(payload: SavePlexAuthPayload): Promise<void> {
    if (!canManageUsers.value) return;
    const prevPlex = { ...form.plex };
    const ids = form.plex.allowed_machine_ids_text
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);

    if (payload.machineId) {
      if (payload.serverName) {
        plexServerNames[payload.machineId] = payload.serverName;
      }
      if (payload.mode === 'edit' && payload.previousMachineId) {
        const idx = ids.indexOf(payload.previousMachineId);
        if (idx >= 0) {
          ids[idx] = payload.machineId;
        } else if (!ids.includes(payload.machineId)) {
          ids.push(payload.machineId);
        }
      } else if (!ids.includes(payload.machineId)) {
        ids.push(payload.machineId);
      }
    }

    form.plex.enabled = payload.enabled;
    form.plex.default_role = payload.default_role;
    form.plex.require_server_access = payload.require_server_access;
    form.plex.auto_provision = payload.auto_provision;
    form.plex.allowed_machine_ids_text = Array.from(new Set(ids)).join(', ');

    const ok = await save('plex');
    if (ok) {
      plexModalOpen.value = false;
      await handles.reloadPlexTab();
    } else {
      Object.assign(form.plex, prevPlex);
    }
  }

  async function handleTogglePlex(): Promise<void> {
    if (!canManageUsers.value) return;
    const prevEnabled = form.plex.enabled;
    form.plex.enabled = !form.plex.enabled;
    const ok = await save('plex');
    if (!ok) {
      form.plex.enabled = prevEnabled;
    }
  }

  function requestRemovePlexServer(machineId: string): void {
    if (!canManageUsers.value) return;
    removePlexError.value = null;
    pendingRemovePlexMachineId.value = machineId;
  }

  function closeRemovePlexModal(): void {
    pendingRemovePlexMachineId.value = null;
    removePlexError.value = null;
  }

  async function confirmRemovePlexServer(): Promise<void> {
    const targetMid = pendingRemovePlexMachineId.value;
    if (!targetMid) return;
    removePlexError.value = null;
    const prevPlex = { ...form.plex };
    const remaining = form.plex.allowed_machine_ids_text
      .split(',')
      .map((s) => s.trim())
      .filter((s) => s && s !== targetMid);
    form.plex.allowed_machine_ids_text = remaining.join(', ');
    const ok = await save('plex');
    if (ok) {
      closeRemovePlexModal();
    } else {
      Object.assign(form.plex, prevPlex);
      removePlexError.value = error.value || 'Failed to remove Plex server.';
    }
  }

  return {
    canEditAuthSettings,
    canManageExternalUsers,
    canManageUsers,
    activeTab,
    loading,
    saving,
    error,
    modalSaveError,
    feedback,
    hasOidcSecret,
    trustedProxiesConfigured,
    confirmDisableLocal,
    initialJellyfinServerId,
    jellyfinEmbyServers,
    form,
    isDirty,
    oidcRedirectUri,
    roleOptions,
    anyExternalEnabled,
    oidcConfigured,
    forwardConfigured,
    tabs,
    plexModalOpen,
    plexModalMode,
    plexModalMachineId,
    plexServerNames,
    pendingRemovePlexMachineId,
    removePlexError,
    ssoModalOpen,
    ssoModalMode,
    ssoModalKind,
    pendingRemoveSso,
    removeSsoError,
    pendingRevokeUser,
    busyRevokeId,
    revokeUserError,
    load,
    save,
    requestRevokeUser,
    closeRevokeModal,
    confirmRevokeUser,
    openAddSsoModal,
    openEditSsoModal,
    handleSaveOidc,
    handleSaveForward,
    requestRemoveSso,
    closeRemoveSsoModal,
    handleToggleSso,
    confirmRemoveSso,
    openAddPlexModal,
    openEditPlexModal,
    openPlexUsersModal,
    handlePlexServerDiscovered,
    handleSavePlex,
    handleTogglePlex,
    requestRemovePlexServer,
    closeRemovePlexModal,
    confirmRemovePlexServer,
  };
}

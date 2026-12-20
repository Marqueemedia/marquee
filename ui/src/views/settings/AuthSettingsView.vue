<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue';
import { onBeforeRouteLeave } from 'vue-router';
import { CheckCircle2, Loader2, RotateCcw, Save } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import type { PageTabItem } from '@/components/primitives/types';
import JellyfinAuthTab from '@/components/settings/auth/JellyfinAuthTab.vue';
import LocalAuthTab from '@/components/settings/auth/LocalAuthTab.vue';
import PlexAuthModal, {
  type PlexAuthModalMode,
  type SavePlexAuthPayload,
} from '@/components/settings/auth/PlexAuthModal.vue';
import PlexAuthTab from '@/components/settings/auth/PlexAuthTab.vue';
import SsoAuthTab from '@/components/settings/auth/SsoAuthTab.vue';
import SsoProviderModal, {
  type SaveForwardPayload,
  type SaveOidcPayload,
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
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';
import { resolvePublicOrigin, toFiniteInt } from '@/lib/formUtils';
import { useAuthStore } from '@/stores/auth';

const authStore = useAuthStore();
const canManageUsers = computed(() => authStore.hasPermission('system.users'));

const activeTab = ref<AuthTab>('local');
const loading = ref(true);
const saving = ref(false);
const error = ref('');
const feedback = ref('');
const hasOidcSecret = ref(false);
const trustedProxiesConfigured = ref(false);
const clearOidcSecret = ref(false);
const confirmDisableLocal = ref(false);
const loadedRoleNames = ref<string[]>([...DEFAULT_ROLE_NAMES]);
const configuredPublicUrl = ref<string | null>(null);
const mediaServers = ref<MediaServerResponse[]>([]);
const initialJellyfinServerId = ref('');

const pendingRevokeUser = ref<{ provider: 'plex' | 'jellyfin'; externalId: string; label: string } | null>(null);
const busyRevokeId = ref<string | null>(null);
const plexTabRef = ref<InstanceType<typeof PlexAuthTab> | null>(null);
const plexModalRef = ref<InstanceType<typeof PlexAuthModal> | null>(null);
const jellyfinTabRef = ref<InstanceType<typeof JellyfinAuthTab> | null>(null);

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

const savedSnapshot = ref('');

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

const isDirty = computed(() => savedSnapshot.value !== '' && currentSnapshot() !== savedSnapshot.value);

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
    form.forward_auth.preset !== 'authelia' ||
    form.forward_auth.user_header !== 'Remote-User',
);

const ssoActiveCount = computed(() => (form.oidc.enabled ? 1 : 0) + (form.forward_auth.enabled ? 1 : 0));

const tabs = computed<PageTabItem[]>(() => [
  { id: 'local', label: 'Local & Sessions', count: form.local_auth_enabled ? 'ON' : undefined, tone: form.local_auth_enabled ? 'ok' : undefined },
  {
    id: 'sso',
    label: 'SSO',
    count: ssoActiveCount.value > 0 ? 'ON' : undefined,
    tone: ssoActiveCount.value > 0 ? 'ok' : undefined,
  },
  { id: 'plex', label: 'Plex Auth', count: form.plex.enabled ? 'ON' : undefined, tone: form.plex.enabled ? 'ok' : undefined },
  { id: 'jellyfin', label: 'Jellyfin / Emby', count: form.jellyfin.enabled ? 'ON' : undefined, tone: form.jellyfin.enabled ? 'ok' : undefined },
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
  form.forward_auth.preset = a.forward_auth.preset || 'authelia';
  form.forward_auth.user_header = a.forward_auth.user_header || 'Remote-User';
  form.forward_auth.email_header = a.forward_auth.email_header || 'Remote-Email';
  form.forward_auth.groups_header = a.forward_auth.groups_header || 'Remote-Groups';
  form.forward_auth.group_delimiter = a.forward_auth.group_delimiter || ',';
  form.forward_auth.auto_provision = Boolean(a.forward_auth.auto_provision);
  form.forward_auth.default_role = normalizeRole(a.forward_auth.default_role);
  form.forward_group_rows = mapToRows(a.forward_auth.group_role_map);

  savedSnapshot.value = currentSnapshot();
}

async function load(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [a, servers, rolesRes, generalRes] = await Promise.all([
      getAuthSettings(),
      listMediaServers().catch(() => [] as MediaServerResponse[]),
      canManageUsers.value ? listRoles().catch(() => null) : Promise.resolve(null),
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

const leaveConfirmOpen = ref(false);
let resolveLeaveConfirm: ((allow: boolean) => void) | null = null;

function settleLeaveConfirm(allow: boolean): void {
  const resolve = resolveLeaveConfirm;
  resolveLeaveConfirm = null;
  leaveConfirmOpen.value = false;
  resolve?.(allow);
}

onBeforeRouteLeave(() => {
  if (!isDirty.value) return true;
  if (resolveLeaveConfirm) {
    resolveLeaveConfirm(false);
    resolveLeaveConfirm = null;
  }
  leaveConfirmOpen.value = true;
  return new Promise<boolean>((resolve) => {
    resolveLeaveConfirm = resolve;
  });
});

onBeforeUnmount(() => {
  if (resolveLeaveConfirm) {
    resolveLeaveConfirm(false);
    resolveLeaveConfirm = null;
  }
});

function requestRevokeUser(provider: 'plex' | 'jellyfin', externalId: string, label: string): void {
  if (!canManageUsers.value) return;
  revokeUserError.value = null;
  pendingRevokeUser.value = { provider, externalId, label };
}

const revokeUserError = ref<string | null>(null);

function closeRevokeModal(): void {
  pendingRevokeUser.value = null;
  revokeUserError.value = null;
}

async function confirmRevokeUser(): Promise<void> {
  if (!pendingRevokeUser.value || !canManageUsers.value) return;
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
        plexTabRef.value?.reloadUsers(),
        plexModalOpen.value && plexModalMode.value === 'users'
          ? plexModalRef.value?.reloadUsers()
          : Promise.resolve(),
      ]);
    } else {
      await jellyfinTabRef.value?.reloadUsers();
    }
  } catch (err) {
    revokeUserError.value =
      err instanceof ApiClientError ? err.message : `Failed to revoke access for ${label}.`;
  } finally {
    busyRevokeId.value = null;
  }
}

async function save(): Promise<boolean> {
  if (!canManageUsers.value) return false;
  saving.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const secretPayload = clearOidcSecret.value
      ? ''
      : form.oidc_client_secret.trim() || undefined;
    const saved = await putAuthSettings({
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
        email_header: form.forward_auth.email_header.trim() || 'Remote-Email',
        groups_header: form.forward_auth.groups_header.trim(),
        group_delimiter: form.forward_auth.group_delimiter || ',',
        auto_provision: form.forward_auth.auto_provision,
        default_role: form.forward_auth.default_role,
        group_role_map: rowsToMap(form.forward_group_rows),
      },
    });
    applyAuthResponse(saved);
    feedback.value = 'Authentication settings saved.';
    return true;
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to save authentication settings.';
    return false;
  } finally {
    saving.value = false;
  }
}

function openAddSsoModal(): void {
  if (!canManageUsers.value) return;
  ssoModalMode.value = 'add';
  ssoModalKind.value = null;
  ssoModalOpen.value = true;
}

function openEditSsoModal(kind: SsoProviderKind): void {
  if (!canManageUsers.value) return;
  ssoModalMode.value = 'edit';
  ssoModalKind.value = kind;
  ssoModalOpen.value = true;
}

async function handleSaveOidc(payload: SaveOidcPayload): Promise<void> {
  Object.assign(form.oidc, payload.oidc);
  form.oidc_group_rows = payload.groupRows;
  form.oidc_client_secret = payload.secret;
  clearOidcSecret.value = payload.clearSecret;
  const ok = await save();
  if (ok) {
    ssoModalOpen.value = false;
  }
}

async function handleSaveForward(payload: SaveForwardPayload): Promise<void> {
  Object.assign(form.forward_auth, payload.forward_auth);
  form.forward_group_rows = payload.groupRows;
  forwardSessionConfigured.value = true;
  const ok = await save();
  if (ok) {
    ssoModalOpen.value = false;
  }
}

const removeSsoError = ref<string | null>(null);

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
  const ok = await save();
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
  const ok = await save();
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
  plexModalMode.value = 'add';
  plexModalMachineId.value = null;
  plexModalOpen.value = true;
}

function openEditPlexModal(machineId: string | null): void {
  if (!canManageUsers.value) return;
  plexModalMode.value = 'edit';
  plexModalMachineId.value = machineId;
  plexModalOpen.value = true;
}

function openPlexUsersModal(machineId: string | null): void {
  if (!canManageUsers.value) return;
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

  const ok = await save();
  if (ok) {
    plexModalOpen.value = false;
    await plexTabRef.value?.reloadUsers();
  } else {
    Object.assign(form.plex, prevPlex);
  }
}

async function handleTogglePlex(): Promise<void> {
  if (!canManageUsers.value) return;
  const prevEnabled = form.plex.enabled;
  form.plex.enabled = !form.plex.enabled;
  const ok = await save();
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
  const ok = await save();
  if (ok) {
    closeRemovePlexModal();
  } else {
    Object.assign(form.plex, prevPlex);
    removePlexError.value = error.value || 'Failed to remove Plex server.';
  }
}

onMounted(() => void load());
</script>

<template>
  <div class="space-y-4 max-w-4xl min-w-0">
    <div class="flex flex-wrap items-start justify-between gap-2">
      <p class="text-sm text-muted">
        Configure local login, OIDC SSO, Plex, Jellyfin / Emby, and Reverse Proxy Forward-Auth.
      </p>
      <span
        v-if="isDirty"
        class="inline-flex items-center gap-1.5 rounded-chip border border-warn/40 bg-warn-soft px-2.5 py-1 font-mono text-[11px] font-semibold text-warn"
      >
        Unsaved changes
      </span>
    </div>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Authentication providers" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading auth settings…</div>

    <form v-else class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="save">
      <div class="p-4 sm:p-5 space-y-5">
        <LocalAuthTab
          v-if="activeTab === 'local'"
          v-model:confirm-disable-local="confirmDisableLocal"
          :form="form"
          :any-external-enabled="anyExternalEnabled"
          @select-tab="activeTab = $event"
        />

        <SsoAuthTab
          v-else-if="activeTab === 'sso'"
          :form="form"
          :oidc-configured="oidcConfigured"
          :forward-configured="forwardConfigured"
          :has-oidc-secret="hasOidcSecret"
          :trusted-proxies-configured="trustedProxiesConfigured"
          :busy="saving || !canManageUsers"
          @add="openAddSsoModal"
          @edit="openEditSsoModal"
          @toggle="handleToggleSso"
          @remove="requestRemoveSso"
        />

        <PlexAuthTab
          v-else-if="activeTab === 'plex'"
          ref="plexTabRef"
          :form="form"
          :can-manage-users="canManageUsers"
          :busy="saving || !canManageUsers"
          :busy-revoke-id="busyRevokeId"
          :server-names="plexServerNames"
          @add="openAddPlexModal"
          @edit="openEditPlexModal"
          @view-users="openPlexUsersModal"
          @toggle="handleTogglePlex"
          @remove="requestRemovePlexServer"
          @revoke="(extId, label) => requestRevokeUser('plex', extId, label)"
        />

        <JellyfinAuthTab
          v-else
          ref="jellyfinTabRef"
          :form="form"
          :role-options="roleOptions"
          :can-manage-users="canManageUsers"
          :jellyfin-emby-servers="jellyfinEmbyServers"
          :initial-server-id="initialJellyfinServerId"
          :busy-revoke-id="busyRevokeId"
          @feedback="feedback = $event"
          @error="error = $event"
          @revoke="(extId, label) => requestRevokeUser('jellyfin', extId, label)"
        />
      </div>

      <footer
        v-if="(activeTab !== 'sso' && activeTab !== 'plex') || isDirty"
        class="border-t border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2"
      >
        <button
          v-if="isDirty"
          type="button"
          class="btn btn-sm"
          :disabled="saving"
          @click="load"
        >
          <RotateCcw class="h-3.5 w-3.5" />
          <span>Discard</span>
        </button>
        <div v-else class="text-[11px] font-mono text-muted">
          {{
            canManageUsers
              ? 'Changes apply immediately after saving.'
              : 'Read-only: requires system.users permission to modify authentication settings.'
          }}
        </div>
        <button type="submit" class="btn btn-primary" :disabled="saving || !canManageUsers">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Auth Settings</span>
        </button>
      </footer>
    </form>

    <SsoProviderModal
      :open="ssoModalOpen"
      :mode="ssoModalMode"
      :initial-kind="ssoModalKind"
      :oidc-configured="oidcConfigured"
      :forward-configured="forwardConfigured"
      :form="form"
      :oidc-redirect-uri="oidcRedirectUri"
      :has-oidc-secret="hasOidcSecret"
      :trusted-proxies-configured="trustedProxiesConfigured"
      :role-options="roleOptions"
      :saving="saving"
      @close="ssoModalOpen = false"
      @save-oidc="handleSaveOidc"
      @save-forward="handleSaveForward"
    />

    <PlexAuthModal
      ref="plexModalRef"
      :open="plexModalOpen"
      :mode="plexModalMode"
      :target-machine-id="plexModalMachineId"
      :target-server-name="plexModalMachineId ? plexServerNames[plexModalMachineId] ?? null : null"
      :form="form"
      :role-options="roleOptions"
      :can-manage-users="canManageUsers"
      :saving="saving"
      :busy-revoke-id="busyRevokeId"
      @close="plexModalOpen = false"
      @save="handleSavePlex"
      @revoke="(extId, label) => requestRevokeUser('plex', extId, label)"
      @users-changed="plexTabRef?.reloadUsers()"
      @server-discovered="handlePlexServerDiscovered"
    />

    <ConfirmModal
      :open="Boolean(pendingRemovePlexMachineId)"
      title="Remove Plex Auth Server?"
      :message="
        pendingRemovePlexMachineId
          ? `Remove Plex server '${plexServerNames[pendingRemovePlexMachineId] || pendingRemovePlexMachineId}' from allowed Plex authentication servers?`
          : null
      "
      confirm-label="Remove Server"
      danger
      :busy="saving"
      :error="removePlexError"
      @close="closeRemovePlexModal"
      @confirm="confirmRemovePlexServer"
    />

    <ConfirmModal
      :open="Boolean(pendingRemoveSso)"
      :title="pendingRemoveSso === 'oidc' ? 'Remove OIDC / SSO Provider?' : 'Remove Forward-Auth Provider?'"
      :message="
        pendingRemoveSso === 'oidc'
          ? 'This will disable OIDC / SSO and clear its issuer URL, client ID, client secret, and group mappings.'
          : 'This will disable Reverse Proxy Forward-Auth and reset its header configuration and group mappings.'
      "
      confirm-label="Remove Provider"
      danger
      :busy="saving"
      :error="removeSsoError"
      @close="closeRemoveSsoModal"
      @confirm="confirmRemoveSso"
    />

    <ConfirmModal
      :open="Boolean(pendingRevokeUser)"
      title="Revoke External User Access"
      :message="
        pendingRevokeUser
          ? `Revoke ${pendingRevokeUser.provider === 'plex' ? 'Plex' : 'Jellyfin / Emby'} sign-in access for '${pendingRevokeUser.label}'?`
          : null
      "
      confirm-label="Revoke Access"
      danger
      :busy="Boolean(busyRevokeId)"
      :error="revokeUserError"
      @close="closeRevokeModal"
      @confirm="confirmRevokeUser"
    />

    <ConfirmModal
      :open="leaveConfirmOpen"
      title="Leave Without Saving?"
      message="You have unsaved authentication changes. Leaving this page will discard those changes."
      confirm-label="Leave Without Saving"
      cancel-label="Stay"
      danger
      @close="settleLeaveConfirm(false)"
      @confirm="settleLeaveConfirm(true)"
    />
  </div>
</template>

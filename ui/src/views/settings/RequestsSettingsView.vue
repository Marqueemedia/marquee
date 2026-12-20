<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertCircle,
  AlertTriangle,
  BookmarkCheck,
  CheckCircle2,
  Download,
  Link2,
  Loader2,
  Pencil,
  RefreshCw,
  Save,
  Shield,
  Sliders,
  UserPlus,
  Users,
  Zap,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import BulkPlexImportModal from '@/components/settings/requests/BulkPlexImportModal.vue';
import InvitesModal from '@/components/settings/requests/InvitesModal.vue';
import ProfileGrantsPicker from '@/components/settings/requests/ProfileGrantsPicker.vue';
import QuotaLimitEditor from '@/components/settings/requests/QuotaLimitEditor.vue';
import { createUser } from '@/api/iam';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import {
  grantExternalAuthUser,
  listPlexAuthUsers,
  type ExternalServerUserResponse,
} from '@/api/settings';
import {
  getRequestSettings,
  listInvites,
  listRoleRequestPolicies,
  listUserRequestPolicies,
  putRoleRequestPolicy,
  putUserRequestPolicy,
  updateRequestSettings,
  type RoleProfileGrantSpec,
  type RoleRequestPolicyResponse,
  type TvQuotaMode,
  type UserProfileGrantOverrideSpec,
  type UserRequestPolicyResponse,
} from '@/api/requests';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

type TabKey = 'users' | 'defaults';

const auth = useAuthStore();
const canViewSettings = computed(
  () => auth.hasPermission('system.settings') || auth.hasPermission('requests.manage'),
);
const canEditSettings = computed(() => auth.hasPermission('system.settings') && auth.canWrite);
const canEditPolicies = computed(
  () => auth.hasPermission('system.users') || auth.hasPermission('requests.manage'),
);
const canManageIamUsers = computed(() => auth.hasPermission('system.users') && auth.canWrite);

const activeTab = ref<TabKey>('users');
const loading = ref(true);
const loadError = ref('');
const feedback = ref('');
const actionError = ref('');

const profiles = ref<QualityProfileResponse[]>([]);
const rolePolicies = ref<RoleRequestPolicyResponse[]>([]);
const userPolicies = ref<UserRequestPolicyResponse[]>([]);
const activeInvitesCount = ref(0);
const userSearch = ref('');

// Discovered Plex server users (persisted from Plex Auth / Bulk Plex Import)
const plexServerUsers = ref<ExternalServerUserResponse[]>([]);
const loadingPlexUsers = ref(false);
const plexRoleSelection = reactive<Record<string, string>>({});
const importingPlexId = ref<string | null>(null);

// Global defaults form
const savingGeneral = ref(false);
const generalForm = reactive({
  enabled: true,
  movie_limit: 0,
  movie_window_days: 7,
  tv_limit: 0,
  tv_window_days: 7,
  tv_quota_mode: 'series' as TvQuotaMode,
  allow_requester_note: true,
  auto_search_on_approve: true,
  plex_watchlist_sync_enabled: false,
  plex_watchlist_sync_interval_secs: 1800,
});

// Top-bar modals
const plexImportOpen = ref(false);
const invitesOpen = ref(false);
const inviteTargetPlexUser = ref<ExternalServerUserResponse | null>(null);
const addUserOpen = ref(false);

function openInvitesModal(target: ExternalServerUserResponse | null = null): void {
  inviteTargetPlexUser.value = target;
  invitesOpen.value = true;
}
const savingAddUser = ref(false);
const addUserError = ref('');
const addUserDraft = reactive({
  username: '',
  email: '',
  password: '',
  roleId: '',
  profileOverrides: [] as UserProfileGrantOverrideSpec[],
  movie_limit: '' as string | number,
  movie_window_days: '' as string | number,
  tv_limit: '' as string | number,
  tv_window_days: '' as string | number,
  plex_auto_request_movies: false,
  plex_auto_request_tv: false,
});

// Role policy modal
const editingRole = ref<RoleRequestPolicyResponse | null>(null);
const savingRole = ref(false);
const roleModalError = ref('');
const roleDraft = reactive({
  grants: [] as RoleProfileGrantSpec[],
  movie_limit: '' as string | number,
  movie_window_days: '' as string | number,
  tv_limit: '' as string | number,
  tv_window_days: '' as string | number,
});

// Edit user modal
const editingUser = ref<UserRequestPolicyResponse | null>(null);
const savingUser = ref(false);
const userModalError = ref('');
const userDraft = reactive({
  profileOverrides: [] as UserProfileGrantOverrideSpec[],
  movie_limit: '' as string | number,
  movie_window_days: '' as string | number,
  tv_limit: '' as string | number,
  tv_window_days: '' as string | number,
  plex_auto_request_movies: false,
  plex_auto_request_tv: false,
});

const PRIVILEGED_PERMISSIONS = new Set([
  'system.settings',
  'system.users',
  'system.audit',
  'library.manage',
  'library.delete',
  'queue.manage',
  'requests.manage',
]);

function isPrivilegedRole(rp: RoleRequestPolicyResponse): boolean {
  if (rp.role_name === 'Admin') return true;
  return rp.permissions.some((p) => PRIVILEGED_PERMISSIONS.has(p));
}

const requesterRolePolicies = computed(() =>
  rolePolicies.value.filter(
    (rp) => !isPrivilegedRole(rp) && rp.permissions.includes('requests.create'),
  ),
);

const requesterRoleNames = computed(() => {
  const names = requesterRolePolicies.value.map((r) => r.role_name);
  return names.length > 0 ? names : ['Requester'];
});

const unlinkedPlexUsers = computed(() =>
  plexServerUsers.value.filter((u) => !u.linked_user_id),
);

const privilegedRoleIds = computed(() => {
  const s = new Set<string>();
  for (const rp of rolePolicies.value) {
    if (isPrivilegedRole(rp)) s.add(String(rp.role_id));
  }
  return s;
});

const privilegedRoleNames = computed(() => {
  const s = new Set<string>(['Admin', 'Moderator']);
  for (const rp of rolePolicies.value) {
    if (isPrivilegedRole(rp)) s.add(rp.role_name);
  }
  return s;
});

const requesterUsers = computed(() =>
  userPolicies.value.filter(
    (u) =>
      !u.role_ids.some((id) => privilegedRoleIds.value.has(String(id))) &&
      !u.roles.some((r) => privilegedRoleNames.value.has(r)),
  ),
);

const hiddenStaffCount = computed(() =>
  Math.max(0, userPolicies.value.length - requesterUsers.value.length),
);

const tabs = computed(() => [
  { id: 'users', label: 'Requester Users', count: requesterUsers.value.length || undefined },
  { id: 'defaults', label: 'Defaults & Roles', count: requesterRolePolicies.value.length || undefined },
]);

const profileNameMap = computed(() => {
  const m = new Map<string, string>();
  for (const p of profiles.value) {
    m.set(String(p.id), p.name);
  }
  return m;
});

const rolePolicyById = computed(() => {
  const m = new Map<string, RoleRequestPolicyResponse>();
  for (const rp of rolePolicies.value) {
    m.set(String(rp.role_id), rp);
  }
  return m;
});

const filteredUsers = computed(() => {
  const q = userSearch.value.trim().toLowerCase();
  if (!q) return requesterUsers.value;
  return requesterUsers.value.filter(
    (u) =>
      u.username.toLowerCase().includes(q) ||
      (u.email ?? '').toLowerCase().includes(q) ||
      u.roles.some((r) => r.toLowerCase().includes(q)) ||
      u.auth_providers.some((p) => p.toLowerCase().includes(q)),
  );
});

const addUserSelectedRole = computed(() =>
  rolePolicyById.value.get(addUserDraft.roleId) ?? requesterRolePolicies.value[0] ?? null,
);

const editingUserInheritedGrants = computed<RoleProfileGrantSpec[]>(() => {
  if (!editingUser.value) return [];
  return mergeRoleGrants(editingUser.value.role_ids.map(String));
});

const editingUserRoleLabel = computed(() => {
  if (!editingUser.value) return 'Role';
  return editingUser.value.roles.join(' / ') || 'Role';
});

const plexSyncIntervalMinutes = computed({
  get: () => Math.max(5, Math.round((Number(generalForm.plex_watchlist_sync_interval_secs) || 1800) / 60)),
  set: (mins: number) => {
    const clamped = Math.max(5, Math.min(1440, Math.trunc(Number(mins) || 30)));
    generalForm.plex_watchlist_sync_interval_secs = clamped * 60;
  },
});

function mergeRoleGrants(roleIds: string[]): RoleProfileGrantSpec[] {
  const byKey = new Map<string, RoleProfileGrantSpec>();
  for (const rid of roleIds) {
    const rp = rolePolicyById.value.get(rid);
    if (!rp) continue;
    for (const g of rp.profile_grants) {
      const k = `${g.media_type}:${g.quality_profile_id}`;
      const existing = byKey.get(k);
      if (!existing || g.auto_approve === true) {
        byKey.set(k, { ...g });
      }
    }
  }
  return Array.from(byKey.values());
}

function summarizeEffectiveProfiles(
  u: UserRequestPolicyResponse,
): { unrestricted: boolean; items: { key: string; label: string; auto: boolean }[] } {
  if (u.roles.includes('Admin')) {
    return { unrestricted: true, items: [] };
  }
  const inherited = mergeRoleGrants(u.role_ids.map(String));
  const map = new Map<string, { mediaType: string; profileId: string; auto: boolean }>();
  for (const g of inherited) {
    map.set(`${g.media_type}:${g.quality_profile_id}`, {
      mediaType: g.media_type,
      profileId: String(g.quality_profile_id),
      auto: g.auto_approve === true,
    });
  }
  for (const ov of u.profile_overrides) {
    const k = `${ov.media_type}:${ov.quality_profile_id}`;
    if (ov.effect === 'deny') {
      map.delete(k);
    } else {
      const prev = map.get(k);
      map.set(k, {
        mediaType: ov.media_type,
        profileId: String(ov.quality_profile_id),
        auto: ov.auto_approve === null || ov.auto_approve === undefined ? (prev?.auto ?? false) : ov.auto_approve,
      });
    }
  }
  const items = Array.from(map.entries()).map(([key, v]) => {
    const prefix = v.mediaType === 'movie' ? 'Movies' : v.mediaType === 'series' ? 'TV' : 'Anime';
    const name = profileNameMap.value.get(v.profileId) ?? `#${v.profileId}`;
    return { key, label: `${prefix}: ${name}`, auto: v.auto };
  });
  return { unrestricted: false, items };
}

function summarizeRoleGrants(grants: RoleProfileGrantSpec[]): { key: string; label: string; auto: boolean }[] {
  return grants.map((g) => {
    const prefix = g.media_type === 'movie' ? 'Movies' : g.media_type === 'series' ? 'TV' : 'Anime';
    const name = profileNameMap.value.get(String(g.quality_profile_id)) ?? `#${g.quality_profile_id}`;
    return {
      key: `${g.media_type}:${g.quality_profile_id}`,
      label: `${prefix}: ${name}`,
      auto: g.auto_approve === true,
    };
  });
}

function formatQuotaSummary(limit: number | null | undefined, windowDays: number | null | undefined): string {
  if (limit === null || limit === undefined) return 'Inherit';
  if (limit === 0) return 'Unlimited';
  return `${limit} / ${windowDays ?? 7}d`;
}

function formatLiveBucket(bucket: { limit: number; used: number; unlimited: boolean; window_days: number }): string {
  if (bucket.unlimited) return 'Unlimited';
  return `${bucket.used}/${bucket.limit} (${bucket.window_days}d)`;
}

function parseOptionalInt(raw: string | number | null | undefined): number | null {
  const trimmed = String(raw ?? '').trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) ? Math.trunc(n) : null;
}

function authProviderLabel(provider: string): string {
  switch (provider.toLowerCase()) {
    case 'plex':
      return 'Plex';
    case 'local':
      return 'Local';
    case 'jellyfin':
      return 'Jellyfin';
    case 'oidc':
      return 'OIDC';
    case 'forward_auth':
      return 'Forward Auth';
    default:
      return provider;
  }
}

async function loadPlexUsers(): Promise<void> {
  if (!canManageIamUsers.value || !auth.hasPermission('system.settings')) {
    plexServerUsers.value = [];
    return;
  }
  loadingPlexUsers.value = true;
  try {
    const res = await listPlexAuthUsers({});
    plexServerUsers.value = res.server_users ?? [];
    const defaultRole = requesterRoleNames.value.includes('Requester')
      ? 'Requester'
      : requesterRoleNames.value[0] ?? 'Requester';
    for (const u of plexServerUsers.value) {
      if (!plexRoleSelection[u.external_id] || !requesterRoleNames.value.includes(plexRoleSelection[u.external_id]!)) {
        plexRoleSelection[u.external_id] = defaultRole;
      }
    }
  } catch {
    plexServerUsers.value = [];
  } finally {
    loadingPlexUsers.value = false;
  }
}

async function importDiscoveredPlexUser(u: ExternalServerUserResponse): Promise<void> {
  if (importingPlexId.value) return;
  importingPlexId.value = u.external_id;
  actionError.value = '';
  feedback.value = '';
  try {
    const selected = plexRoleSelection[u.external_id];
    const role = selected && requesterRoleNames.value.includes(selected)
      ? selected
      : requesterRoleNames.value[0] ?? 'Requester';
    await grantExternalAuthUser('plex', {
      external_id: u.external_id,
      external_username: u.username,
      external_email: u.email ?? null,
      mode: 'create',
      role,
    });
    feedback.value = `Imported Plex user "${u.username}" as ${role}.`;
    await loadAll();
  } catch (err) {
    actionError.value = errorMessage(err, `Failed to import Plex user "${u.username}".`);
  } finally {
    importingPlexId.value = null;
  }
}

async function loadAll(): Promise<void> {
  loading.value = true;
  loadError.value = '';
  try {
    const [cfgRes, profRes, rolesRes, usersRes, invitesRes] = await Promise.allSettled([
      canViewSettings.value ? getRequestSettings() : Promise.resolve(null),
      listQualityProfiles(),
      canEditPolicies.value ? listRoleRequestPolicies() : Promise.resolve([]),
      canEditPolicies.value ? listUserRequestPolicies() : Promise.resolve([]),
      canEditPolicies.value ? listInvites() : Promise.resolve([]),
    ]);

    if (cfgRes.status === 'fulfilled' && cfgRes.value) {
      const cfg = cfgRes.value;
      generalForm.enabled = cfg.enabled;
      generalForm.movie_limit = cfg.movie_limit;
      generalForm.movie_window_days = cfg.movie_window_days;
      generalForm.tv_limit = cfg.tv_limit;
      generalForm.tv_window_days = cfg.tv_window_days;
      generalForm.tv_quota_mode = cfg.tv_quota_mode;
      generalForm.allow_requester_note = cfg.allow_requester_note;
      generalForm.auto_search_on_approve = cfg.auto_search_on_approve;
      generalForm.plex_watchlist_sync_enabled = cfg.plex_watchlist_sync_enabled;
      generalForm.plex_watchlist_sync_interval_secs = cfg.plex_watchlist_sync_interval_secs;
    } else if (cfgRes.status === 'rejected') {
      loadError.value = errorMessage(cfgRes.reason, 'Failed to load request settings.');
    }

    if (profRes.status === 'fulfilled') profiles.value = profRes.value;
    if (rolesRes.status === 'fulfilled') rolePolicies.value = rolesRes.value;
    if (usersRes.status === 'fulfilled') userPolicies.value = usersRes.value;
    if (invitesRes.status === 'fulfilled') {
      activeInvitesCount.value = invitesRes.value.filter((i) => i.status === 'active').length;
    }
  } finally {
    loading.value = false;
  }
  void loadPlexUsers();
}

async function saveGeneral(): Promise<void> {
  if (savingGeneral.value) return;
  savingGeneral.value = true;
  actionError.value = '';
  feedback.value = '';
  try {
    await updateRequestSettings({
      enabled: generalForm.enabled,
      movie_limit: Math.max(0, Math.trunc(Number(generalForm.movie_limit) || 0)),
      movie_window_days: Math.max(1, Math.min(365, Math.trunc(Number(generalForm.movie_window_days) || 7))),
      tv_limit: Math.max(0, Math.trunc(Number(generalForm.tv_limit) || 0)),
      tv_window_days: Math.max(1, Math.min(365, Math.trunc(Number(generalForm.tv_window_days) || 7))),
      tv_quota_mode: generalForm.tv_quota_mode,
      allow_requester_note: generalForm.allow_requester_note,
      auto_search_on_approve: generalForm.auto_search_on_approve,
      plex_watchlist_sync_enabled: generalForm.plex_watchlist_sync_enabled,
      plex_watchlist_sync_interval_secs: Math.max(
        300,
        Math.trunc(Number(generalForm.plex_watchlist_sync_interval_secs) || 1800),
      ),
    });
    feedback.value = 'Global request defaults saved.';
    await loadAll();
  } catch (err) {
    actionError.value = errorMessage(err, 'Failed to save request defaults.');
  } finally {
    savingGeneral.value = false;
  }
}

function openAddUserModal(): void {
  addUserError.value = '';
  addUserDraft.username = '';
  addUserDraft.email = '';
  addUserDraft.password = '';
  const reqRole =
    requesterRolePolicies.value.find((r) => r.role_name === 'Requester') ??
    requesterRolePolicies.value[0];
  addUserDraft.roleId = reqRole ? String(reqRole.role_id) : '';
  addUserDraft.profileOverrides = [];
  addUserDraft.movie_limit = '';
  addUserDraft.movie_window_days = '';
  addUserDraft.tv_limit = '';
  addUserDraft.tv_window_days = '';
  addUserDraft.plex_auto_request_movies = false;
  addUserDraft.plex_auto_request_tv = false;
  addUserOpen.value = true;
}

async function saveNewUser(): Promise<void> {
  if (savingAddUser.value) return;
  savingAddUser.value = true;
  addUserError.value = '';
  feedback.value = '';
  try {
    const created = await createUser({
      username: addUserDraft.username.trim(),
      email: addUserDraft.email.trim() || null,
      password: addUserDraft.password,
      role_ids: addUserDraft.roleId ? [addUserDraft.roleId] : [],
    });

    const hasPolicy =
      addUserDraft.profileOverrides.length > 0 ||
      String(addUserDraft.movie_limit ?? '').trim() !== '' ||
      String(addUserDraft.movie_window_days ?? '').trim() !== '' ||
      String(addUserDraft.tv_limit ?? '').trim() !== '' ||
      String(addUserDraft.tv_window_days ?? '').trim() !== '' ||
      addUserDraft.plex_auto_request_movies ||
      addUserDraft.plex_auto_request_tv;

    if (hasPolicy) {
      await putUserRequestPolicy(String(created.id), {
        profile_overrides: addUserDraft.profileOverrides,
        quota_override: {
          movie_limit: parseOptionalInt(addUserDraft.movie_limit),
          movie_window_days: parseOptionalInt(addUserDraft.movie_window_days),
          tv_limit: parseOptionalInt(addUserDraft.tv_limit),
          tv_window_days: parseOptionalInt(addUserDraft.tv_window_days),
        },
        plex_auto_request_movies: addUserDraft.plex_auto_request_movies,
        plex_auto_request_tv: addUserDraft.plex_auto_request_tv,
      });
    }

    addUserOpen.value = false;
    feedback.value = `Created user "${created.username}".`;
    await loadAll();
  } catch (err) {
    addUserError.value = errorMessage(err, 'Failed to create user.');
  } finally {
    savingAddUser.value = false;
  }
}

function openRoleEditor(rp: RoleRequestPolicyResponse): void {
  editingRole.value = rp;
  roleModalError.value = '';
  roleDraft.grants = rp.profile_grants.map((g) => ({ ...g }));
  roleDraft.movie_limit = rp.quota.movie_limit != null ? String(rp.quota.movie_limit) : '';
  roleDraft.movie_window_days =
    rp.quota.movie_window_days != null ? String(rp.quota.movie_window_days) : '';
  roleDraft.tv_limit = rp.quota.tv_limit != null ? String(rp.quota.tv_limit) : '';
  roleDraft.tv_window_days = rp.quota.tv_window_days != null ? String(rp.quota.tv_window_days) : '';
}

async function saveRolePolicy(): Promise<void> {
  if (!editingRole.value || savingRole.value) return;
  savingRole.value = true;
  roleModalError.value = '';
  feedback.value = '';
  try {
    await putRoleRequestPolicy(String(editingRole.value.role_id), {
      profile_grants: roleDraft.grants,
      quota: {
        movie_limit: parseOptionalInt(roleDraft.movie_limit),
        movie_window_days: parseOptionalInt(roleDraft.movie_window_days),
        tv_limit: parseOptionalInt(roleDraft.tv_limit),
        tv_window_days: parseOptionalInt(roleDraft.tv_window_days),
      },
    });
    const roleName = editingRole.value.role_name;
    editingRole.value = null;
    feedback.value = `Updated request policy for role "${roleName}".`;
    await loadAll();
  } catch (err) {
    roleModalError.value = errorMessage(err, 'Failed to save role policy.');
  } finally {
    savingRole.value = false;
  }
}

function openUserEditor(u: UserRequestPolicyResponse): void {
  editingUser.value = u;
  userModalError.value = '';
  userDraft.profileOverrides = u.profile_overrides.map((ov) => ({ ...ov }));
  userDraft.movie_limit =
    u.quota_override.movie_limit != null ? String(u.quota_override.movie_limit) : '';
  userDraft.movie_window_days =
    u.quota_override.movie_window_days != null ? String(u.quota_override.movie_window_days) : '';
  userDraft.tv_limit = u.quota_override.tv_limit != null ? String(u.quota_override.tv_limit) : '';
  userDraft.tv_window_days =
    u.quota_override.tv_window_days != null ? String(u.quota_override.tv_window_days) : '';
  userDraft.plex_auto_request_movies = u.plex_auto_request_movies;
  userDraft.plex_auto_request_tv = u.plex_auto_request_tv;
}

async function saveUserPolicy(): Promise<void> {
  if (!editingUser.value || savingUser.value) return;
  savingUser.value = true;
  userModalError.value = '';
  feedback.value = '';
  try {
    const uid = String(editingUser.value.user_id);

    await putUserRequestPolicy(uid, {
      profile_overrides: userDraft.profileOverrides,
      quota_override: {
        movie_limit: parseOptionalInt(userDraft.movie_limit),
        movie_window_days: parseOptionalInt(userDraft.movie_window_days),
        tv_limit: parseOptionalInt(userDraft.tv_limit),
        tv_window_days: parseOptionalInt(userDraft.tv_window_days),
      },
      plex_auto_request_movies: userDraft.plex_auto_request_movies,
      plex_auto_request_tv: userDraft.plex_auto_request_tv,
    });
    const uname = editingUser.value.username;
    editingUser.value = null;
    feedback.value = `Updated request access for "${uname}".`;
    await loadAll();
  } catch (err) {
    userModalError.value = errorMessage(err, 'Failed to save user request access.');
  } finally {
    savingUser.value = false;
  }
}

async function onPlexUsersImported(count: number): Promise<void> {
  feedback.value = `Imported ${count} Plex user(s).`;
  await loadAll();
}

onMounted(() => void loadAll());
</script>

<template>
  <div class="space-y-4 max-w-5xl min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-sm text-muted">
        Manage requester accounts, Plex imports, shareable invite links, allowed quality profiles, and rolling quotas.
      </p>
      <RouterLink
        to="/settings/iam"
        class="inline-flex items-center gap-1.5 text-xs font-medium text-accent hover:underline shrink-0"
      >
        <Shield class="h-3.5 w-3.5" />
        <span>Advanced IAM &amp; RBAC →</span>
      </RouterLink>
    </div>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Request settings tabs" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <div
      v-if="actionError || loadError"
      class="flex items-start gap-2 border border-err/40 bg-err-soft text-err px-3.5 py-2 rounded-ui text-xs"
      role="alert"
    >
      <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
      <span>{{ actionError || loadError }}</span>
    </div>

    <div v-if="loading" class="py-12 flex items-center justify-center gap-2 text-xs font-mono text-muted">
      <Loader2 class="h-4 w-4 animate-spin" />
      <span>Loading request configuration…</span>
    </div>

    <!-- Tab 1: Users (First-Class Requester Roster) -->
    <section v-else-if="activeTab === 'users'" class="space-y-3">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <input
          v-model="userSearch"
          type="search"
          aria-label="Filter users"
          placeholder="Search users, roles, or Plex…"
          class="field w-full sm:w-64 text-base sm:text-sm"
        />

        <div class="flex flex-wrap items-center gap-2">
          <button
            v-if="canManageIamUsers"
            type="button"
            class="btn btn-sm"
            @click="openAddUserModal"
          >
            <UserPlus class="h-3.5 w-3.5" />
            <span>Add User</span>
          </button>

          <button
            v-if="canManageIamUsers && auth.hasPermission('system.settings')"
            type="button"
            class="btn btn-sm"
            @click="plexImportOpen = true"
          >
            <Download class="h-3.5 w-3.5" />
            <span>Import from Plex</span>
          </button>

          <button
            v-if="canEditPolicies"
            type="button"
            class="btn btn-primary btn-sm"
            @click="openInvitesModal(null)"
          >
            <Link2 class="h-3.5 w-3.5" />
            <span>Invites</span>
            <span
              v-if="activeInvitesCount > 0"
              class="rounded-chip bg-white/20 px-1.5 py-0.2 font-mono text-[10px] tabular-nums"
            >
              {{ activeInvitesCount }}
            </span>
          </button>
        </div>
      </div>

      <div
        v-if="filteredUsers.length === 0"
        class="rounded-ui border border-dashed border-border bg-card p-8 text-center text-xs text-muted"
      >
        {{
          userSearch.trim()
            ? 'No requester users match your search.'
            : 'No requester users yet. Add a requester, import friends from Plex, or create an invite link.'
        }}
      </div>

      <div v-else class="divide-y divide-border rounded-ui border border-border bg-card">
        <div
          v-for="u in filteredUsers"
          :key="String(u.user_id)"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-3"
        >
          <div class="min-w-0 space-y-1.5">
            <div class="flex flex-wrap items-center gap-1.5">
              <Users class="h-3.5 w-3.5 text-accent shrink-0" />
              <span class="text-sm font-semibold text-fg">{{ u.username }}</span>
              <span
                v-if="u.disabled"
                class="rounded-chip border border-err/40 bg-err-soft px-1.5 py-0.5 font-mono text-[10px] text-err"
              >
                Disabled
              </span>
              <span
                v-for="r in u.roles"
                :key="r"
                class="rounded-chip border border-accent/30 bg-accent-soft px-1.5 py-0.5 font-mono text-[10px] font-medium text-accent"
              >
                {{ r }}
              </span>
              <span
                v-for="prov in u.auth_providers"
                :key="prov"
                class="rounded-chip border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted"
              >
                {{ authProviderLabel(prov) }}
              </span>
              <span
                v-if="u.plex_token_stale"
                class="inline-flex items-center gap-1 rounded-chip border border-warn/40 bg-warn-soft px-1.5 py-0.5 font-mono text-[10px] text-warn"
              >
                <AlertTriangle class="h-2.5 w-2.5" />
                <span>Plex Reconnect Needed</span>
              </span>
              <span
                v-else-if="u.plex_watchlist_connected"
                class="inline-flex items-center gap-1 rounded-chip border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok"
              >
                <BookmarkCheck class="h-2.5 w-2.5" />
                <span>Plex Watchlist</span>
              </span>
            </div>

            <!-- Effective Allowed Profiles -->
            <div class="flex flex-wrap items-center gap-1">
              <span
                v-if="summarizeEffectiveProfiles(u).unrestricted"
                class="rounded-chip border border-ok/30 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok"
              >
                All Quality Profiles (Auto-Approve)
              </span>
              <template v-else-if="summarizeEffectiveProfiles(u).items.length > 0">
                <span
                  v-for="p in summarizeEffectiveProfiles(u).items.slice(0, 5)"
                  :key="p.key"
                  class="inline-flex items-center gap-1 rounded-chip border px-1.5 py-0.5 font-mono text-[10px]"
                  :class="p.auto ? 'border-ok/40 bg-ok-soft text-ok' : 'border-border bg-bg text-fg'"
                >
                  <span>{{ p.label }}</span>
                  <Zap v-if="p.auto" class="h-2.5 w-2.5 shrink-0" />
                </span>
                <span
                  v-if="summarizeEffectiveProfiles(u).items.length > 5"
                  class="font-mono text-[10px] text-muted"
                >
                  +{{ summarizeEffectiveProfiles(u).items.length - 5 }} more
                </span>
              </template>
              <span v-else class="font-mono text-[11px] text-muted">
                No requestable profiles assigned
              </span>
            </div>

            <!-- Live Quota Usage & Auto-Request -->
            <div class="flex flex-wrap items-center gap-2 text-[11px] font-mono text-muted">
              <span>Movies: {{ formatLiveBucket(u.quota_usage.movie) }}</span>
              <span>·</span>
              <span>TV: {{ formatLiveBucket(u.quota_usage.tv) }}</span>
              <template v-if="u.plex_auto_request_movies || u.plex_auto_request_tv">
                <span>·</span>
                <span class="text-accent">
                  Auto-request:
                  {{
                    [u.plex_auto_request_movies ? 'Movies' : null, u.plex_auto_request_tv ? 'TV' : null]
                      .filter(Boolean)
                      .join(' & ')
                  }}
                </span>
              </template>
            </div>
          </div>

          <button
            type="button"
            class="btn btn-sm shrink-0 self-start sm:self-center"
            @click="openUserEditor(u)"
          >
            <Pencil class="h-3 w-3" />
            <span>Edit Access</span>
          </button>
        </div>
      </div>

      <!-- Discovered Plex Server Users (persisted from Settings -> Auth / Import from Plex) -->
      <div
        v-if="canManageIamUsers && auth.hasPermission('system.settings') && unlinkedPlexUsers.length > 0"
        data-requests-plex-users
        class="space-y-2 pt-2"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <span class="micro-label">DISCOVERED PLEX SERVER USERS</span>
            <span class="px-1.5 py-0.5 font-mono text-[10px] tabular-nums border border-border bg-obi text-muted rounded-chip">
              {{ unlinkedPlexUsers.length }}
            </span>
          </div>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="loadingPlexUsers"
            @click="loadPlexUsers"
          >
            <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loadingPlexUsers }" />
            <span>Refresh Plex</span>
          </button>
        </div>

        <div class="divide-y divide-border border border-border rounded-ui bg-card">
          <div
            v-for="pu in unlinkedPlexUsers"
            :key="pu.external_id"
            class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 min-w-0"
          >
            <div class="min-w-0 space-y-0.5">
              <div class="flex flex-wrap items-center gap-2">
                <span class="text-sm font-semibold text-fg">{{ pu.username }}</span>
                <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 bg-bg text-accent rounded-chip">
                  Plex
                </span>
                <span
                  v-if="pu.is_owner"
                  class="px-1.5 py-0.5 font-mono text-[10px] border border-ok/40 bg-ok-soft text-ok rounded-chip"
                >
                  Owner
                </span>
              </div>
              <div v-if="pu.email" class="font-mono text-xs text-muted">{{ pu.email }}</div>
            </div>

            <div class="flex flex-wrap items-center gap-2 shrink-0">
              <select
                v-if="requesterRoleNames.length > 1"
                v-model="plexRoleSelection[pu.external_id]"
                :aria-label="`Requester role for Plex user ${pu.username}`"
                class="field w-36 text-base sm:text-xs"
              >
                <option v-for="rn in requesterRoleNames" :key="rn" :value="rn">
                  {{ rn }}
                </option>
              </select>
              <span
                v-else
                class="rounded-chip border border-accent/30 bg-accent-soft px-2 py-0.5 font-mono text-[10px] font-medium text-accent"
              >
                {{ requesterRoleNames[0] }}
              </span>
              <button
                v-if="canEditPolicies"
                type="button"
                class="btn btn-sm"
                @click="openInvitesModal(pu)"
              >
                <Link2 class="h-3.5 w-3.5" />
                <span>Invite</span>
              </button>
              <button
                type="button"
                class="btn btn-sm btn-primary"
                :disabled="importingPlexId === pu.external_id"
                @click="importDiscoveredPlexUser(pu)"
              >
                <Loader2 v-if="importingPlexId === pu.external_id" class="h-3.5 w-3.5 animate-spin" />
                <UserPlus v-else class="h-3.5 w-3.5" />
                <span>Import</span>
              </button>
            </div>
          </div>
        </div>
      </div>

      <p
        v-if="hiddenStaffCount > 0"
        class="text-[11px] text-muted flex flex-wrap items-center gap-1"
      >
        <span>
          {{ hiddenStaffCount }} admin / staff {{ hiddenStaffCount === 1 ? 'account is' : 'accounts are' }} managed separately in
        </span>
        <RouterLink to="/settings/iam" class="text-accent hover:underline">
          Settings → IAM
        </RouterLink>
        <span>.</span>
      </p>
    </section>

    <!-- Tab 2: Defaults & Roles -->
    <div v-else class="space-y-5">
      <form
        class="space-y-4 rounded-ui border border-border bg-card p-4 sm:p-5"
        @submit.prevent="saveGeneral"
      >
        <div class="flex items-center gap-2 border-b border-border pb-2.5">
          <Sliders class="h-4 w-4 text-accent" />
          <h3 class="text-sm font-semibold text-fg">Global Request Defaults</h3>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3.5">
          <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer">
            <input v-model="generalForm.enabled" type="checkbox" class="mt-0.5 h-4 w-4 accent-accent shrink-0" />
            <div>
              <div class="text-xs font-semibold text-fg">Enable Media Requests</div>
              <p class="text-[11px] text-muted">Allow users with request access to submit new movie &amp; TV requests.</p>
            </div>
          </label>

          <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer">
            <input v-model="generalForm.auto_search_on_approve" type="checkbox" class="mt-0.5 h-4 w-4 accent-accent shrink-0" />
            <div>
              <div class="text-xs font-semibold text-fg">Auto-Search on Approval</div>
              <p class="text-[11px] text-muted">Automatically enqueue an indexer search when a request is approved.</p>
            </div>
          </label>

          <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer">
            <input v-model="generalForm.allow_requester_note" type="checkbox" class="mt-0.5 h-4 w-4 accent-accent shrink-0" />
            <div>
              <div class="text-xs font-semibold text-fg">Allow Requester Notes</div>
              <p class="text-[11px] text-muted">Let requesters attach an optional note when submitting requests.</p>
            </div>
          </label>

          <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer">
            <input v-model="generalForm.plex_watchlist_sync_enabled" type="checkbox" class="mt-0.5 h-4 w-4 accent-accent shrink-0" />
            <div>
              <div class="text-xs font-semibold text-fg">Background Plex Watchlist Sync</div>
              <p class="text-[11px] text-muted">Periodically sync Plex Discover Watchlists for linked users.</p>
            </div>
          </label>
        </div>

        <div class="space-y-3 pt-2 border-t border-border">
          <div class="space-y-0.5">
            <div class="micro-label">DEFAULT REQUEST LIMITS</div>
            <p class="text-[11px] text-muted">
              Rolling limits control how many requests a user can submit within a sliding window of days.
            </p>
          </div>

          <QuotaLimitEditor
            v-model:movie-limit="generalForm.movie_limit"
            v-model:movie-window-days="generalForm.movie_window_days"
            v-model:tv-limit="generalForm.tv_limit"
            v-model:tv-window-days="generalForm.tv_window_days"
            :tv-quota-mode="generalForm.tv_quota_mode"
            :allow-inherit="false"
            :disabled="!canEditSettings"
          />

          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3.5 pt-1">
            <div class="space-y-1">
              <label for="req-tv-mode" class="text-xs font-medium text-fg">How TV Limits Are Counted</label>
              <select
                id="req-tv-mode"
                v-model="generalForm.tv_quota_mode"
                :disabled="!canEditSettings"
                class="field w-full text-base sm:text-sm"
              >
                <option value="series">1 slot per TV show requested</option>
                <option value="season">1 slot per individual season requested</option>
              </select>
            </div>
            <div class="space-y-1">
              <label for="req-plex-interval" class="text-xs font-medium text-fg">
                Plex Watchlist Sync Frequency <span class="text-muted">(minutes)</span>
              </label>
              <input
                id="req-plex-interval"
                v-model.number="plexSyncIntervalMinutes"
                type="number"
                min="5"
                max="1440"
                :disabled="!canEditSettings"
                class="field w-full text-base sm:text-sm"
              />
            </div>
          </div>
        </div>

        <div class="flex justify-end pt-2 border-t border-border">
          <button
            type="submit"
            class="btn btn-primary"
            :disabled="savingGeneral || !canEditSettings"
          >
            <Loader2 v-if="savingGeneral" class="h-3.5 w-3.5 animate-spin" />
            <Save v-else class="h-3.5 w-3.5" />
            <span>Save Defaults</span>
          </button>
        </div>
      </form>

      <!-- Requester Role Policy Templates -->
      <section class="space-y-2.5">
        <div class="micro-label">REQUESTER ROLE TEMPLATES</div>
        <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
          <div
            v-for="rp in requesterRolePolicies"
            :key="String(rp.role_id)"
            class="rounded-ui border border-border bg-card p-4 space-y-2.5"
          >
            <div class="flex items-start justify-between gap-2">
              <div>
                <div class="flex items-center gap-2">
                  <h4 class="text-sm font-semibold text-fg">{{ rp.role_name }}</h4>
                  <span
                    v-if="rp.is_system"
                    class="rounded-chip border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted"
                  >
                    System
                  </span>
                </div>
                <p class="mt-0.5 text-[11px] font-mono text-muted">
                  Movies: {{ formatQuotaSummary(rp.quota.movie_limit, rp.quota.movie_window_days) }}
                  · TV: {{ formatQuotaSummary(rp.quota.tv_limit, rp.quota.tv_window_days) }}
                </p>
              </div>
              <button
                type="button"
                class="btn btn-sm shrink-0"
                @click="openRoleEditor(rp)"
              >
                <Pencil class="h-3 w-3" />
                <span>Edit Policy</span>
              </button>
            </div>

            <div class="flex flex-wrap gap-1 pt-2 border-t border-border">
              <span
                v-if="rp.role_name === 'Admin'"
                class="rounded-chip border border-ok/30 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok"
              >
                All Quality Profiles (Auto-Approve)
              </span>
              <template v-else-if="rp.profile_grants.length > 0">
                <span
                  v-for="g in summarizeRoleGrants(rp.profile_grants)"
                  :key="g.key"
                  class="inline-flex items-center gap-1 rounded-chip border px-1.5 py-0.5 font-mono text-[10px]"
                  :class="g.auto ? 'border-ok/40 bg-ok-soft text-ok' : 'border-border bg-bg text-fg'"
                >
                  <span>{{ g.label }}</span>
                  <Zap v-if="g.auto" class="h-2.5 w-2.5 shrink-0" />
                </span>
              </template>
              <span v-else class="font-mono text-[11px] text-muted">
                No quality profiles granted
              </span>
            </div>
          </div>
        </div>
      </section>
    </div>

    <!-- Add Local User Modal -->
    <ArchitecturalModal
      :open="addUserOpen"
      title="Add Requester User"
      size="lg"
      :busy="savingAddUser"
      @close="addUserOpen = false"
    >
      <form id="add-requester-user-form" class="space-y-4" @submit.prevent="saveNewUser">
        <div
          v-if="addUserError"
          role="alert"
          class="rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
        >
          {{ addUserError }}
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div class="space-y-1">
            <label class="text-xs font-medium text-fg">Username</label>
            <input
              v-model="addUserDraft.username"
              type="text"
              required
              minlength="2"
              maxlength="64"
              class="field w-full text-base sm:text-sm"
              placeholder="e.g. sarah"
            />
          </div>
          <div class="space-y-1">
            <label class="text-xs font-medium text-fg">Email <span class="text-muted font-normal">(optional)</span></label>
            <input
              v-model="addUserDraft.email"
              type="email"
              class="field w-full text-base sm:text-sm"
              placeholder="sarah@example.com"
            />
          </div>
          <div class="space-y-1">
            <label class="text-xs font-medium text-fg">Password</label>
            <input
              v-model="addUserDraft.password"
              type="password"
              required
              minlength="8"
              autocomplete="new-password"
              class="field w-full text-base sm:text-sm"
              placeholder="At least 8 characters"
            />
          </div>
          <div class="space-y-1">
            <label class="text-xs font-medium text-fg">Requester Role</label>
            <select
              v-if="requesterRolePolicies.length > 1"
              v-model="addUserDraft.roleId"
              class="field w-full text-base sm:text-sm"
            >
              <option v-for="r in requesterRolePolicies" :key="String(r.role_id)" :value="String(r.role_id)">
                {{ r.role_name }}
              </option>
            </select>
            <div
              v-else
              class="field w-full text-base sm:text-sm bg-obi text-fg flex items-center"
            >
              {{ addUserSelectedRole?.role_name ?? 'Requester' }}
            </div>
          </div>
        </div>

        <div class="space-y-1.5 pt-2 border-t border-border">
          <label class="text-xs font-medium text-fg">Allowed Request Profiles</label>
          <ProfileGrantsPicker
            mode="user"
            :profiles="profiles"
            :inherited-grants="addUserSelectedRole?.profile_grants ?? []"
            :user-overrides="addUserDraft.profileOverrides"
            :role-label="addUserSelectedRole?.role_name ?? 'Requester'"
            @update:user-overrides="addUserDraft.profileOverrides = $event"
          />
        </div>

        <div class="space-y-2 pt-2 border-t border-border">
          <div class="micro-label">REQUEST LIMITS</div>
          <QuotaLimitEditor
            v-model:movie-limit="addUserDraft.movie_limit"
            v-model:movie-window-days="addUserDraft.movie_window_days"
            v-model:tv-limit="addUserDraft.tv_limit"
            v-model:tv-window-days="addUserDraft.tv_window_days"
            :tv-quota-mode="generalForm.tv_quota_mode"
            inherit-label="Uses role / global default"
          />
        </div>
      </form>

      <template #footer>
        <div class="flex justify-end gap-2">
          <button type="button" class="btn" :disabled="savingAddUser" @click="addUserOpen = false">
            Cancel
          </button>
          <button
            type="submit"
            form="add-requester-user-form"
            class="btn btn-primary"
            :disabled="savingAddUser"
          >
            <Loader2 v-if="savingAddUser" class="h-3.5 w-3.5 animate-spin" />
            <span>Create User</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>

    <!-- Role Policy Editor Modal -->
    <ArchitecturalModal
      :open="editingRole !== null"
      :title="`Role Request Policy · ${editingRole?.role_name ?? ''}`"
      size="lg"
      :busy="savingRole"
      @close="editingRole = null"
    >
      <div class="space-y-4">
        <div
          v-if="roleModalError"
          class="rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
        >
          {{ roleModalError }}
        </div>

        <div class="space-y-1.5">
          <label class="text-xs font-medium text-fg">Allowed Request Profiles</label>
          <ProfileGrantsPicker
            mode="role"
            :profiles="profiles"
            :role-grants="roleDraft.grants"
            placeholder="Tick profiles this role can request…"
            @update:role-grants="roleDraft.grants = $event"
          />
        </div>

        <div class="pt-2 border-t border-border space-y-2">
          <div class="micro-label">ROLE REQUEST LIMITS</div>
          <QuotaLimitEditor
            v-model:movie-limit="roleDraft.movie_limit"
            v-model:movie-window-days="roleDraft.movie_window_days"
            v-model:tv-limit="roleDraft.tv_limit"
            v-model:tv-window-days="roleDraft.tv_window_days"
            :tv-quota-mode="generalForm.tv_quota_mode"
            inherit-label="Uses global default"
          />
        </div>
      </div>

      <template #footer>
        <div class="flex justify-end gap-2">
          <button type="button" class="btn" :disabled="savingRole" @click="editingRole = null">
            Cancel
          </button>
          <button type="button" class="btn btn-primary" :disabled="savingRole" @click="saveRolePolicy">
            <Loader2 v-if="savingRole" class="h-3.5 w-3.5 animate-spin" />
            <span>Save Policy</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>

    <!-- Edit User Request Access Modal -->
    <ArchitecturalModal
      :open="editingUser !== null"
      :title="`Edit Request Access · ${editingUser?.username ?? ''}`"
      size="lg"
      :busy="savingUser"
      @close="editingUser = null"
    >
      <div class="space-y-4">
        <div
          v-if="userModalError"
          class="rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
        >
          {{ userModalError }}
        </div>

        <!-- Read-only Role Display (role changes belong in Settings -> IAM) -->
        <div class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs">
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="text-muted">Role:</span>
            <span
              v-for="r in editingUser?.roles ?? []"
              :key="r"
              class="rounded-chip border border-accent/30 bg-accent-soft px-2 py-0.5 font-mono text-[11px] font-medium text-accent"
            >
              {{ r }}
            </span>
          </div>
          <RouterLink
            to="/settings/iam"
            class="text-[11px] text-accent hover:underline shrink-0"
          >
            Manage roles in IAM →
          </RouterLink>
        </div>

        <!-- Allowed Profiles Multi-Select Dropdown -->
        <div class="space-y-1.5 pt-2 border-t border-border">
          <label class="text-xs font-medium text-fg">Allowed Request Profiles</label>
          <ProfileGrantsPicker
            mode="user"
            :profiles="profiles"
            :inherited-grants="editingUserInheritedGrants"
            :user-overrides="userDraft.profileOverrides"
            :role-label="editingUserRoleLabel"
            placeholder="Tick profiles this user can request…"
            @update:user-overrides="userDraft.profileOverrides = $event"
          />
        </div>

        <!-- Quotas -->
        <div class="pt-2 border-t border-border space-y-2">
          <div class="micro-label">REQUEST LIMITS</div>
          <QuotaLimitEditor
            v-model:movie-limit="userDraft.movie_limit"
            v-model:movie-window-days="userDraft.movie_window_days"
            v-model:tv-limit="userDraft.tv_limit"
            v-model:tv-window-days="userDraft.tv_window_days"
            :tv-quota-mode="generalForm.tv_quota_mode"
            :inherit-label="`Uses ${editingUserRoleLabel} / global default`"
          />
        </div>

        <!-- Plex Watchlist Auto-Request -->
        <div class="pt-2 border-t border-border space-y-2">
          <div class="micro-label">PLEX WATCHLIST AUTO-REQUEST</div>
          <div class="flex flex-wrap gap-4">
            <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="userDraft.plex_auto_request_movies" type="checkbox" class="h-4 w-4 accent-accent" />
              <span>Auto-request Watchlisted Movies</span>
            </label>
            <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="userDraft.plex_auto_request_tv" type="checkbox" class="h-4 w-4 accent-accent" />
              <span>Auto-request Watchlisted TV</span>
            </label>
          </div>
        </div>
      </div>

      <template #footer>
        <div class="flex justify-end gap-2">
          <button type="button" class="btn" :disabled="savingUser" @click="editingUser = null">
            Cancel
          </button>
          <button type="button" class="btn btn-primary" :disabled="savingUser" @click="saveUserPolicy">
            <Loader2 v-if="savingUser" class="h-3.5 w-3.5 animate-spin" />
            <span>Save Access</span>
          </button>
        </div>
      </template>
    </ArchitecturalModal>

    <BulkPlexImportModal
      :open="plexImportOpen"
      :profiles="profiles"
      :role-policies="requesterRolePolicies"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="plexImportOpen = false"
      @imported="onPlexUsersImported"
    />

    <InvitesModal
      :open="invitesOpen"
      :profiles="profiles"
      :role-policies="requesterRolePolicies"
      :tv-quota-mode="generalForm.tv_quota_mode"
      :plex-users="unlinkedPlexUsers"
      :initial-target-plex-user="inviteTargetPlexUser"
      @close="invitesOpen = false; inviteTargetPlexUser = null"
      @changed="(cnt) => (activeInvitesCount = cnt)"
    />
  </div>
</template>

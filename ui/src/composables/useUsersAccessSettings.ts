/**
 * Composable unifying IAM (users, roles, permission overrides) and Requests settings
 * (role/user request policies, rolling quotas, invites, Plex discovery) for `/settings/users`.
 *
 * Strictly gates API fetches on the caller's live permissions so least-privilege roles
 * (e.g., `requests.manage` without `system.users`) never fire unauthorized requests.
 */
import { computed, onMounted, reactive, ref } from 'vue';
import {
  deleteRole,
  deleteUser,
  listRoles,
  listUsers,
  type RoleResponse,
  type UserResponse,
} from '@/api/iam';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import {
  getRequestSettings,
  listInvites,
  listRoleRequestPolicies,
  listUserRequestPolicies,
  updateRequestSettings,
  type RoleRequestPolicyResponse,
  type UserRequestPolicyResponse,
} from '@/api/requests';
import {
  grantExternalAuthUser,
  listPlexAuthUsers,
  type ExternalServerUserResponse,
} from '@/api/settings';
import { isBuiltInRole } from '@/components/settings/iam/permissions';
import { isPrivilegedRole } from '@/components/settings/requests/policyHelpers';
import type { GeneralRequestDefaultsForm } from '@/components/settings/requests/RequestDefaultsAndRolesTab.vue';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { ApiClientError, errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

export type UsersAccessTabId = 'users' | 'roles' | 'defaults';

export function useUsersAccessSettings() {
  const auth = useAuthStore();

  const canManageIam = computed(() => auth.hasPermission('system.users'));
  const canViewSystemSettings = computed(() => auth.hasPermission('system.settings'));
  const canViewRequestSettings = computed(
    () => canViewSystemSettings.value || auth.hasPermission('requests.manage'),
  );
  const canEditRequestSettings = computed(() => canViewSystemSettings.value && auth.canWrite);
  const canEditPolicies = computed(
    () => auth.hasPermission('system.users') || auth.hasPermission('requests.manage'),
  );
  const canWritePolicies = computed(() => canEditPolicies.value && auth.canWrite);
  const canManageIamUsersWrite = computed(() => canManageIam.value && auth.canWrite);
  const canImportPlex = computed(() => canManageIamUsersWrite.value && canViewSystemSettings.value);

  const validTabIds = computed<UsersAccessTabId[]>(() => {
    const ids: UsersAccessTabId[] = [];
    if (canManageIam.value || canEditPolicies.value) {
      ids.push('users', 'roles');
    }
    if (canViewRequestSettings.value) {
      ids.push('defaults');
    }
    return ids.length > 0 ? ids : ['users'];
  });

  const activeTab = useSettingsTab<UsersAccessTabId>(
    () => validTabIds.value,
    () => validTabIds.value[0] ?? 'users',
  );

  const loading = ref(true);
  const error = ref('');
  const feedback = ref('');
  let loadSeq = 0;

  // IAM state
  const users = ref<UserResponse[]>([]);
  const roles = ref<RoleResponse[]>([]);
  const userModalOpen = ref(false);
  const editingUser = ref<UserResponse | null>(null);
  const roleModalOpen = ref(false);
  const editingRole = ref<RoleResponse | null>(null);
  const cloningRole = ref<RoleResponse | null>(null);
  const deleteTarget = ref<{ kind: 'user' | 'role'; id: string; label: string } | null>(null);
  const deleting = ref(false);
  const deleteError = ref<string | null>(null);

  // Requests & invites state
  const profiles = ref<QualityProfileResponse[]>([]);
  const rolePolicies = ref<RoleRequestPolicyResponse[]>([]);
  const userPolicies = ref<UserRequestPolicyResponse[]>([]);
  const activeInvitesCount = ref(0);
  const savingGeneral = ref(false);
  const generalForm = reactive<GeneralRequestDefaultsForm>({
    enabled: true,
    movie_limit: 0,
    movie_window_days: 7,
    tv_limit: 0,
    tv_window_days: 7,
    tv_quota_mode: 'series',
    allow_requester_note: true,
    auto_search_on_approve: true,
    plex_watchlist_sync_enabled: false,
    plex_watchlist_sync_interval_secs: 1800,
  });

  // Plex server user discovery state
  const plexServerUsers = ref<ExternalServerUserResponse[]>([]);
  const loadingPlexUsers = ref(false);
  const plexRoleSelection = reactive<Record<string, string>>({});
  const importingPlexId = ref<string | null>(null);

  // Request modals
  const plexImportOpen = ref(false);
  const jellyfinImportOpen = ref(false);
  const invitesOpen = ref(false);
  const inviteTargetPlexUser = ref<ExternalServerUserResponse | null>(null);
  const addRequesterOpen = ref(false);
  const editingRolePolicy = ref<RoleRequestPolicyResponse | null>(null);
  const editingUserPolicy = ref<UserRequestPolicyResponse | null>(null);

  // Anti-escalation helpers (fail closed when principal is absent)
  const isActorAdmin = computed(() => Boolean(auth.principal?.roles?.includes('Admin')));
  const actorRoles = computed(() => new Set(auth.principal?.roles ?? []));
  const actorPermissions = computed(() => new Set(auth.principal?.permissions ?? []));

  function canGrantPermission(perm: string): boolean {
    if (!auth.principal) return false;
    return isActorAdmin.value || actorPermissions.value.has(perm);
  }

  function canAssignRole(r: RoleResponse): boolean {
    if (!auth.principal) return false;
    if (r.is_system) return isActorAdmin.value;
    return r.permissions.every((p) => actorPermissions.value.has(p));
  }

  function canManageTargetUser(u: UserResponse): boolean {
    if (!auth.principal) return false;
    if (isActorAdmin.value) return true;
    if (u.roles.includes('Admin')) return false;
    return u.permissions.every((p) => actorPermissions.value.has(p));
  }

  function isSelfUser(userId: string): boolean {
    return Boolean(auth.principal?.user_id && auth.principal.user_id === userId);
  }

  function canEditUserRequestPolicy(u: UserResponse): boolean {
    if (!canWritePolicies.value || !canManageTargetUser(u)) return false;
    return !isSelfUser(u.id) || isActorAdmin.value;
  }

  function canManageRole(r: RoleResponse): boolean {
    if (!canManageIamUsersWrite.value) return false;
    if (isActorAdmin.value) return !isBuiltInRole(r);
    return (
      !isBuiltInRole(r) &&
      !actorRoles.value.has(r.name) &&
      r.permissions.every((p) => actorPermissions.value.has(p))
    );
  }

  function canEditRolePolicy(rp: RoleRequestPolicyResponse): boolean {
    if (!canWritePolicies.value) return false;
    if (isActorAdmin.value) return rp.role_name !== 'Admin';
    return (
      rp.role_name !== 'Admin' &&
      !actorRoles.value.has(rp.role_name) &&
      rp.permissions.every((p) => actorPermissions.value.has(p))
    );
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

  const profileNameMap = computed(() => {
    const m = new Map<string, string>();
    for (const p of profiles.value) m.set(String(p.id), p.name);
    return m;
  });

  const rolePolicyById = computed(() => {
    const m = new Map<string, RoleRequestPolicyResponse>();
    for (const rp of rolePolicies.value) m.set(String(rp.role_id), rp);
    return m;
  });

  const userPolicyById = computed(() => {
    const m = new Map<string, UserRequestPolicyResponse>();
    for (const up of userPolicies.value) m.set(String(up.user_id), up);
    return m;
  });

  const tabs = computed(() => {
    const items: Array<{ id: UsersAccessTabId; label: string; count?: number }> = [];
    if (canManageIam.value || canEditPolicies.value) {
      items.push(
        {
          id: 'users',
          label: 'Users',
          count: (canManageIam.value ? users.value.length : requesterUsers.value.length) || undefined,
        },
        {
          id: 'roles',
          label: 'Roles & Policies',
          count:
            (canManageIam.value ? roles.value.length : requesterRolePolicies.value.length) ||
            undefined,
        },
      );
    }
    if (canViewRequestSettings.value) {
      items.push({ id: 'defaults', label: 'Request Defaults' });
    }
    return items;
  });

  async function loadPlexUsers(): Promise<void> {
    if (!canImportPlex.value) {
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
        if (
          !plexRoleSelection[u.external_id] ||
          !requesterRoleNames.value.includes(plexRoleSelection[u.external_id]!)
        ) {
          plexRoleSelection[u.external_id] = defaultRole;
        }
      }
    } catch {
      plexServerUsers.value = [];
    } finally {
      loadingPlexUsers.value = false;
    }
  }

  async function loadAll(): Promise<void> {
    const seq = ++loadSeq;
    loading.value = true;
    error.value = '';
    try {
      const [uRes, rRes, cfgRes, profRes, rpRes, upRes, invRes] = await Promise.allSettled([
        canManageIam.value ? listUsers() : Promise.resolve([]),
        canManageIam.value ? listRoles() : Promise.resolve([]),
        canViewRequestSettings.value ? getRequestSettings() : Promise.resolve(null),
        canEditPolicies.value || canViewRequestSettings.value
          ? listQualityProfiles()
          : Promise.resolve([]),
        canEditPolicies.value ? listRoleRequestPolicies() : Promise.resolve([]),
        canEditPolicies.value ? listUserRequestPolicies() : Promise.resolve([]),
        canEditPolicies.value ? listInvites() : Promise.resolve([]),
      ]);
      if (seq !== loadSeq) return;

      if (uRes.status === 'fulfilled') {
        users.value = uRes.value;
        if (editingUser.value) {
          editingUser.value =
            uRes.value.find((item) => String(item.id) === String(editingUser.value?.id)) ?? null;
        }
      } else if (canManageIam.value) {
        error.value = errorMessage(uRes.reason, 'Failed to load users.');
      }

      if (rRes.status === 'fulfilled') roles.value = rRes.value;
      else if (canManageIam.value && !error.value) {
        error.value = errorMessage(rRes.reason, 'Failed to load roles.');
      }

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
      } else if (cfgRes.status === 'rejected' && !error.value) {
        error.value = errorMessage(cfgRes.reason, 'Failed to load request settings.');
      }

      if (profRes.status === 'fulfilled') profiles.value = profRes.value;
      if (rpRes.status === 'fulfilled') rolePolicies.value = rpRes.value;
      if (upRes.status === 'fulfilled') userPolicies.value = upRes.value;
      if (invRes.status === 'fulfilled') {
        activeInvitesCount.value = invRes.value.filter((i) => i.status === 'active').length;
      }
    } finally {
      if (seq === loadSeq) {
        loading.value = false;
      }
    }
    void loadPlexUsers();
  }

  async function saveGeneral(): Promise<void> {
    if (!canEditRequestSettings.value || savingGeneral.value) return;
    const rawMovie = String(generalForm.movie_limit ?? '').trim();
    const rawTv = String(generalForm.tv_limit ?? '').trim();
    if (rawMovie === '' || rawTv === '') {
      error.value = 'Enter a numeric limit (or choose Unlimited) for both Movie and TV defaults.';
      return;
    }
    savingGeneral.value = true;
    error.value = '';
    feedback.value = '';
    try {
      await updateRequestSettings({
        enabled: generalForm.enabled,
        movie_limit: Math.max(0, Math.trunc(Number(rawMovie))),
        movie_window_days: Math.max(
          1,
          Math.min(365, Math.trunc(Number(generalForm.movie_window_days) || 7)),
        ),
        tv_limit: Math.max(0, Math.trunc(Number(rawTv))),
        tv_window_days: Math.max(
          1,
          Math.min(365, Math.trunc(Number(generalForm.tv_window_days) || 7)),
        ),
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
      error.value = errorMessage(err, 'Failed to save request defaults.');
    } finally {
      savingGeneral.value = false;
    }
  }

  async function importDiscoveredPlexUser(u: ExternalServerUserResponse): Promise<void> {
    if (!canImportPlex.value || importingPlexId.value) return;
    importingPlexId.value = u.external_id;
    error.value = '';
    feedback.value = '';
    try {
      const selected = plexRoleSelection[u.external_id];
      const role =
        selected && requesterRoleNames.value.includes(selected)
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
      error.value = errorMessage(err, `Failed to import Plex user "${u.username}".`);
    } finally {
      importingPlexId.value = null;
    }
  }

  function openInvitesModal(target: ExternalServerUserResponse | null = null): void {
    inviteTargetPlexUser.value = target;
    invitesOpen.value = true;
  }

  async function confirmDelete(): Promise<void> {
    if (!canManageIamUsersWrite.value || deleting.value || !deleteTarget.value) return;
    const target = deleteTarget.value;
    deleting.value = true;
    deleteError.value = null;
    error.value = '';
    feedback.value = '';
    try {
      if (target.kind === 'user') await deleteUser(target.id);
      else await deleteRole(target.id);
      deleteTarget.value = null;
      feedback.value = `Deleted ${target.kind} "${target.label}".`;
      await loadAll();
    } catch (err) {
      deleteError.value = err instanceof ApiClientError ? err.message : 'Delete failed.';
    } finally {
      deleting.value = false;
    }
  }

  function openCreateUser(): void {
    if (!canManageIamUsersWrite.value) return;
    editingUser.value = null;
    userModalOpen.value = true;
  }

  function openEditUser(u: UserResponse): void {
    if (!canManageIamUsersWrite.value || !canManageTargetUser(u)) return;
    editingUser.value = u;
    userModalOpen.value = true;
  }

  function openCreateRole(): void {
    if (!canManageIamUsersWrite.value) return;
    editingRole.value = null;
    cloningRole.value = null;
    roleModalOpen.value = true;
  }

  function openCloneRole(r: RoleResponse): void {
    if (!canManageIamUsersWrite.value) return;
    editingRole.value = null;
    cloningRole.value = r;
    roleModalOpen.value = true;
  }

  function openEditRole(r: RoleResponse): void {
    if (!canManageRole(r)) return;
    editingRole.value = r;
    cloningRole.value = null;
    roleModalOpen.value = true;
  }

  onMounted(() => void loadAll());

  return {
    canManageIam,
    canViewSystemSettings,
    canEditRequestSettings,
    canEditPolicies,
    canWritePolicies,
    canManageIamUsersWrite,
    canImportPlex,
    activeTab,
    tabs,
    loading,
    error,
    feedback,
    users,
    roles,
    profiles,
    rolePolicies,
    requesterRolePolicies,
    requesterRoleNames,
    requesterUsers,
    hiddenStaffCount,
    unlinkedPlexUsers,
    activeInvitesCount,
    profileNameMap,
    rolePolicyById,
    userPolicyById,
    generalForm,
    savingGeneral,
    plexRoleSelection,
    loadingPlexUsers,
    importingPlexId,
    userModalOpen,
    editingUser,
    roleModalOpen,
    editingRole,
    cloningRole,
    deleteTarget,
    deleting,
    deleteError,
    plexImportOpen,
    jellyfinImportOpen,
    invitesOpen,
    inviteTargetPlexUser,
    addRequesterOpen,
    editingRolePolicy,
    editingUserPolicy,
    canGrantPermission,
    canAssignRole,
    canManageTargetUser,
    canEditUserRequestPolicy,
    canManageRole,
    canEditRolePolicy,
    isSelfUser,
    isActorAdmin,
    loadAll,
    loadPlexUsers,
    saveGeneral,
    importDiscoveredPlexUser,
    openInvitesModal,
    openCreateUser,
    openEditUser,
    openCreateRole,
    openCloneRole,
    openEditRole,
    confirmDelete,
  };
}

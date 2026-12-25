<script setup lang="ts">
/**
 * Identity & Access Management settings view (`/settings/iam`).
 * Owns user/role CRUD modals, anti-escalation filtering against the signed-in actor's
 * capabilities, per-user active session inspection/revocation, and external login identity
 * unlinking. Requires `system.users` (and an interactive session for all mutations).
 */
import { computed, onMounted, reactive, ref } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertTriangle,
  CheckCircle2,
  Copy,
  Eye,
  EyeOff,
  Inbox,
  Laptop,
  Link2Off,
  Pencil,
  Plus,
  Search,
  Shield,
  Trash2,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import { getCurrentUser } from '@/api/auth';
import {
  createRole,
  createUser,
  deleteRole,
  deleteUser,
  listRoles,
  listUserSessionsAdmin,
  listUsers,
  revokeUserIdentityAdmin,
  setUserOverrides,
  updateRole,
  updateUser,
  type PermissionEffect,
  type RoleResponse,
  type UserIdentityResponse,
  type UserResponse,
  type UserSessionResponse,
} from '@/api/iam';
import { revokeSession } from '@/api/security';
import { ApiClientError } from '@/lib/api';
import { formatDateTime } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

interface PermMeta {
  key: string;
  label: string;
  description: string;
  group: 'Library' | 'Queue & Downloads' | 'Requests' | 'System & Security';
}

const BUILT_IN_ROLE_NAMES = new Set(['Admin', 'Moderator', 'User', 'Requester', 'Viewer']);
const MANUAL_ROLE_SOURCES = new Set(['manual', 'local', 'invite']);

const PERMISSION_META: PermMeta[] = [
  { key: 'library.view', label: 'View Library', description: 'Browse movies, series, anime, and details.', group: 'Library' },
  { key: 'library.manage', label: 'Manage Library', description: 'Add, edit, scan, search, and organize titles.', group: 'Library' },
  { key: 'library.delete', label: 'Delete Media', description: 'Remove titles and delete files from disk.', group: 'Library' },
  { key: 'calendar.view', label: 'View Calendar', description: 'View upcoming release & air-date schedules.', group: 'Library' },
  { key: 'queue.view', label: 'View Queue', description: 'Inspect active downloads, history, and blocklist.', group: 'Queue & Downloads' },
  { key: 'queue.manage', label: 'Manage Queue', description: 'Grab releases, cancel/retry downloads, manual import.', group: 'Queue & Downloads' },
  { key: 'requests.create', label: 'Create Requests', description: 'Submit media requests using granted quality profiles.', group: 'Requests' },
  { key: 'requests.auto_approve', label: 'Auto-Approve Requests', description: 'Automatically approve requests when profile grants inherit approval.', group: 'Requests' },
  { key: 'requests.unlimited', label: 'Unlimited Quota', description: 'Bypass rolling movie and TV request limits.', group: 'Requests' },
  { key: 'requests.manage', label: 'Manage Requests', description: 'Review, approve, decline, and configure request policies.', group: 'Requests' },
  { key: 'lists.personal', label: 'Personal Import Lists', description: 'Connect personal Trakt, MDBList, Plex, TMDB, Simkl, AniList, MAL, Letterboxd, or RSS lists in Profile.', group: 'Requests' },
  { key: 'system.settings', label: 'System Settings', description: 'Modify instance, quality, indexer, and integration settings.', group: 'System & Security' },
  { key: 'system.users', label: 'Manage Users & Roles', description: 'Create/edit users, roles, and external auth grants.', group: 'System & Security' },
  { key: 'system.audit', label: 'Audit & Logs', description: 'Inspect security audit trails and system logs.', group: 'System & Security' },
];

const PERM_GROUPS = ['Library', 'Queue & Downloads', 'Requests', 'System & Security'] as const;

const auth = useAuthStore();
const activeTab = ref<'users' | 'roles'>('users');
const loading = ref(true);
const error = ref('');
const feedback = ref('');
const users = ref<UserResponse[]>([]);
const roles = ref<RoleResponse[]>([]);
const userSearch = ref('');

// Actor anti-escalation capability helpers
const isActorAdmin = computed(() => {
  if (!auth.principal) return true;
  return auth.principal.roles.includes('Admin');
});
const actorPermissions = computed(() => new Set(auth.principal?.permissions ?? []));

function canGrantPermission(perm: string): boolean {
  if (!auth.principal) return true;
  return isActorAdmin.value || actorPermissions.value.has(perm);
}

function canAssignRole(r: RoleResponse): boolean {
  if (!auth.principal) return true;
  if (r.is_system) return isActorAdmin.value;
  return r.permissions.every((p) => actorPermissions.value.has(p));
}

function isBuiltInRole(r: RoleResponse): boolean {
  return Boolean(r.is_system) || BUILT_IN_ROLE_NAMES.has(r.name);
}

function isSelfUser(userId: string): boolean {
  return Boolean(auth.principal?.user_id && auth.principal.user_id === userId);
}

function loginIdentities(u: UserResponse): UserIdentityResponse[] {
  return (u.identities ?? []).filter((ident) => ident.provider !== 'mdblist');
}

function roleSourceBadge(u: UserResponse, roleName: string): string | null {
  const assignments = u.role_assignments ?? [];
  const match = assignments.find((a) => a.role_name === roleName && a.source !== 'manual');
  return match ? match.source : null;
}

const filteredUsers = computed(() => {
  const q = userSearch.value.trim().toLowerCase();
  if (!q) return users.value;
  return users.value.filter((u) => {
    const hay = [
      u.username,
      u.email ?? '',
      ...u.roles,
      ...loginIdentities(u).map((i) => `${i.provider} ${i.provider_subject}`),
    ]
      .join(' ')
      .toLowerCase();
    return hay.includes(q);
  });
});

// User modal
const userModalOpen = ref(false);
const userEditId = ref<string | null>(null);
const savingUser = ref(false);
const userModalError = ref('');
const showUserPassword = ref(false);
const userSessions = ref<UserSessionResponse[]>([]);
const loadingUserSessions = ref(false);
const busySessionId = ref<string | null>(null);
const busyIdentityId = ref<string | null>(null);
const userForm = reactive({
  username: '',
  email: '',
  password: '',
  disabled: false,
  role_ids: [] as string[],
  overrides: {} as Record<string, PermissionEffect | 'default'>,
});
const initialUserRoleIds = ref<string[]>([]);
const initialUserOverrides = ref<Record<string, PermissionEffect | 'default'>>({});

const editingUser = computed(() =>
  userEditId.value ? users.value.find((u) => String(u.id) === userEditId.value) ?? null : null,
);
const editingUserIdpRoles = computed(() =>
  (editingUser.value?.role_assignments ?? []).filter((a) => !MANUAL_ROLE_SOURCES.has(a.source)),
);
const editingUserIsAdmin = computed(() => {
  const adminRole = roles.value.find((r) => r.name === 'Admin');
  if (adminRole && userForm.role_ids.includes(String(adminRole.id))) return true;
  return editingUserIdpRoles.value.some((a) => a.role_name === 'Admin');
});
const isEditingSelf = computed(() => Boolean(userEditId.value && isSelfUser(userEditId.value)));

// Role modal
const roleModalOpen = ref(false);
const roleEditId = ref<string | null>(null);
const savingRole = ref(false);
const roleModalError = ref('');
const roleForm = reactive({
  name: '',
  description: '',
  permissions: [] as string[],
});

const deleteTarget = ref<{ kind: 'user' | 'role'; id: string; label: string } | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function requestDelete(target: { kind: 'user' | 'role'; id: string; label: string }): void {
  deleteError.value = null;
  deleteTarget.value = target;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

const tabs = computed(() => [
  { id: 'users', label: 'Users', count: users.value.length },
  { id: 'roles', label: 'Roles & Permissions', count: roles.value.length },
]);

function permLabel(key: string): string {
  return PERMISSION_META.find((p) => p.key === key)?.label ?? key;
}

async function loadAll(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [u, r] = await Promise.all([listUsers(), listRoles()]);
    users.value = u;
    roles.value = r;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load users and roles.';
  } finally {
    loading.value = false;
  }
}

async function loadEditingUserSessions(userId: string): Promise<void> {
  loadingUserSessions.value = true;
  try {
    userSessions.value = await listUserSessionsAdmin(userId);
  } catch {
    userSessions.value = [];
  } finally {
    loadingUserSessions.value = false;
  }
}

function resetOverridesMap(u?: UserResponse): void {
  const map: Record<string, PermissionEffect | 'default'> = {};
  for (const p of PERMISSION_META) {
    map[p.key] = 'default';
  }
  if (u?.overrides) {
    for (const ov of u.overrides) {
      map[ov.permission] = ov.effect;
    }
  }
  userForm.overrides = map;
}

function pickDefaultNewUserRoleId(): string[] {
  const preferredOrder = ['Viewer', 'Requester', 'User'];
  for (const name of preferredOrder) {
    const found = roles.value.find((r) => r.name === name && canAssignRole(r));
    if (found) return [String(found.id)];
  }
  const nonAdmin = roles.value.find((r) => r.name !== 'Admin' && canAssignRole(r));
  return nonAdmin ? [String(nonAdmin.id)] : [];
}

function openCreateUser(): void {
  userEditId.value = null;
  userModalError.value = '';
  showUserPassword.value = false;
  userSessions.value = [];
  userForm.username = '';
  userForm.email = '';
  userForm.password = '';
  userForm.disabled = false;
  userForm.role_ids = pickDefaultNewUserRoleId();
  initialUserRoleIds.value = [];
  resetOverridesMap();
  initialUserOverrides.value = { ...userForm.overrides };
  userModalOpen.value = true;
}

function openEditUser(u: UserResponse): void {
  userEditId.value = String(u.id);
  userModalError.value = '';
  showUserPassword.value = false;
  userSessions.value = [];
  userForm.username = u.username;
  userForm.email = u.email ?? '';
  userForm.password = '';
  userForm.disabled = u.disabled;
  const assignments = u.role_assignments ?? [];
  if (assignments.length > 0) {
    userForm.role_ids = Array.from(
      new Set(
        assignments
          .filter((a) => MANUAL_ROLE_SOURCES.has(a.source))
          .map((a) => String(a.role_id)),
      ),
    );
  } else {
    userForm.role_ids = roles.value
      .filter((r) => u.roles.includes(r.name))
      .map((r) => String(r.id));
  }
  initialUserRoleIds.value = [...userForm.role_ids];
  resetOverridesMap(u);
  initialUserOverrides.value = { ...userForm.overrides };
  userModalOpen.value = true;
  void loadEditingUserSessions(String(u.id));
}

function toggleRoleId(r: RoleResponse): void {
  const id = String(r.id);
  const idx = userForm.role_ids.indexOf(id);
  if (idx >= 0) {
    if (!canAssignRole(r)) return;
    userForm.role_ids.splice(idx, 1);
  } else {
    if (!canAssignRole(r)) return;
    userForm.role_ids.push(id);
  }
}

async function handleRevokeUserSession(sessionId: string): Promise<void> {
  if (!userEditId.value) return;
  busySessionId.value = sessionId;
  userModalError.value = '';
  try {
    await revokeSession(sessionId);
    userSessions.value = userSessions.value.filter((s) => s.id !== sessionId);
  } catch (err) {
    userModalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to revoke session.';
  } finally {
    busySessionId.value = null;
  }
}

async function handleUnlinkIdentity(ident: UserIdentityResponse): Promise<void> {
  if (!userEditId.value) return;
  busyIdentityId.value = String(ident.id);
  userModalError.value = '';
  try {
    await revokeUserIdentityAdmin(userEditId.value, String(ident.id));
    await loadAll();
  } catch (err) {
    userModalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to unlink external identity.';
  } finally {
    busyIdentityId.value = null;
  }
}

async function saveUser(): Promise<void> {
  if (!userForm.username.trim()) {
    userModalError.value = 'Username is required.';
    return;
  }
  savingUser.value = true;
  userModalError.value = '';
  error.value = '';
  feedback.value = '';
  const editedSelf = isEditingSelf.value;
  let userPersisted = false;
  try {
    let targetUserId = userEditId.value;
    if (targetUserId) {
      const currentRolesSorted = [...userForm.role_ids].sort().join(',');
      const initialRolesSorted = [...initialUserRoleIds.value].sort().join(',');
      const rolesChanged = currentRolesSorted !== initialRolesSorted;
      await updateUser(targetUserId, {
        username: userForm.username.trim(),
        email: userForm.email.trim() || null,
        password: userForm.password.trim() || undefined,
        disabled: editedSelf ? false : userForm.disabled,
        role_ids: rolesChanged ? userForm.role_ids : undefined,
      });
      userPersisted = true;
      if (editedSelf) {
        try {
          const refreshed = await getCurrentUser();
          auth.adoptPrincipal(refreshed);
        } catch {
          // Keep current principal if refresh fails
        }
      }
    } else {
      const created = await createUser({
        username: userForm.username.trim(),
        email: userForm.email.trim() || null,
        password: userForm.password.trim() || null,
        disabled: userForm.disabled,
        role_ids: userForm.role_ids,
      });
      targetUserId = String(created.id);
      userEditId.value = targetUserId;
      userPersisted = true;
    }

    const overridesChanged = PERMISSION_META.some(
      (p) => userForm.overrides[p.key] !== initialUserOverrides.value[p.key],
    );
    if (overridesChanged) {
      const overrideList = Object.entries(userForm.overrides)
        .filter(([, eff]) => eff === 'grant' || eff === 'deny')
        .map(([permission, effect]) => ({ permission, effect: effect as PermissionEffect }));
      await setUserOverrides(targetUserId, { overrides: overrideList });
      if (editedSelf) {
        try {
          const refreshed = await getCurrentUser();
          auth.adoptPrincipal(refreshed);
        } catch {
          // Keep current principal if refresh fails
        }
      }
    }

    userModalOpen.value = false;
    feedback.value = `Saved user "${userForm.username.trim()}".`;
  } catch (err) {
    userModalError.value = err instanceof ApiClientError ? err.message : 'Failed to save user.';
  } finally {
    if (userPersisted) {
      await loadAll();
    }
    savingUser.value = false;
  }
}

function openCreateRole(): void {
  roleEditId.value = null;
  roleModalError.value = '';
  roleForm.name = '';
  roleForm.description = '';
  roleForm.permissions = canGrantPermission('library.view') ? ['library.view'] : [];
  roleModalOpen.value = true;
}

function openCloneRole(r: RoleResponse): void {
  roleEditId.value = null;
  roleModalError.value = '';
  roleForm.name = `${r.name} (Copy)`;
  roleForm.description = r.description ?? '';
  roleForm.permissions = r.permissions.filter((p) => canGrantPermission(p));
  roleModalOpen.value = true;
}

function openEditRole(r: RoleResponse): void {
  if (isBuiltInRole(r)) return;
  roleEditId.value = String(r.id);
  roleModalError.value = '';
  roleForm.name = r.name;
  roleForm.description = r.description ?? '';
  roleForm.permissions = [...r.permissions];
  roleModalOpen.value = true;
}

function togglePerm(p: string): void {
  if (!canGrantPermission(p)) return;
  const idx = roleForm.permissions.indexOf(p);
  if (idx >= 0) roleForm.permissions.splice(idx, 1);
  else roleForm.permissions.push(p);
}

async function saveRole(): Promise<void> {
  if (!roleForm.name.trim()) {
    roleModalError.value = 'Role name is required.';
    return;
  }
  savingRole.value = true;
  roleModalError.value = '';
  error.value = '';
  feedback.value = '';
  const body = {
    name: roleForm.name.trim(),
    description: roleForm.description.trim() || null,
    permissions: roleForm.permissions,
  };
  try {
    if (roleEditId.value) await updateRole(roleEditId.value, body);
    else await createRole(body);
    roleModalOpen.value = false;
    feedback.value = `Saved role "${body.name}".`;
    await loadAll();
  } catch (err) {
    roleModalError.value = err instanceof ApiClientError ? err.message : 'Failed to save role.';
  } finally {
    savingRole.value = false;
  }
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    if (deleteTarget.value.kind === 'user') await deleteUser(deleteTarget.value.id);
    else await deleteRole(deleteTarget.value.id);
    closeDeleteModal();
    await loadAll();
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Delete failed.';
  } finally {
    deleting.value = false;
  }
}

onMounted(() => void loadAll());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-sm text-muted">
        Manage user accounts, role assignments, per-user permission overrides, and custom RBAC roles. Last-Admin lockout protection is enforced server-side.
      </p>
      <RouterLink
        to="/settings/requests"
        class="inline-flex items-center gap-1.5 text-xs font-medium text-accent hover:underline shrink-0"
      >
        <Inbox class="h-3.5 w-3.5" />
        <span>Configure Request Profiles &amp; Quotas →</span>
      </RouterLink>
    </div>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="IAM sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading IAM…</div>

    <!-- Users -->
    <section v-else-if="activeTab === 'users'" class="space-y-3">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="relative flex-1 min-w-0 max-w-xs">
          <Search class="h-3.5 w-3.5 text-muted absolute left-2.5 top-1/2 -translate-y-1/2" />
          <input
            v-model="userSearch"
            type="search"
            aria-label="Search users"
            placeholder="Filter users, email, role…"
            class="field pl-8 text-base sm:text-sm"
          />
        </div>
        <button type="button" class="btn btn-primary shrink-0" @click="openCreateUser">
          <Plus class="h-3.5 w-3.5" />
          <span>Add User</span>
        </button>
      </div>
      <div class="divide-y divide-border border border-border rounded-ui bg-card">
        <div v-if="filteredUsers.length === 0" class="py-8 text-center text-xs font-mono text-muted">
          No users match "{{ userSearch }}".
        </div>
        <div
          v-for="u in filteredUsers"
          :key="u.id"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
        >
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <span class="text-sm font-semibold text-fg">{{ u.username }}</span>
              <span
                v-if="isSelfUser(u.id)"
                class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-ok/40 bg-ok-soft text-ok rounded-chip"
              >
                You
              </span>
              <span
                v-for="role in u.roles"
                :key="role"
                class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-fg rounded-chip"
                :title="roleSourceBadge(u, role) ? `Synced via ${roleSourceBadge(u, role)}` : 'Assigned manually'"
              >
                <span>{{ role }}</span>
                <span
                  v-if="roleSourceBadge(u, role)"
                  class="text-[9px] uppercase text-accent"
                >
                  ({{ roleSourceBadge(u, role) }})
                </span>
              </span>
              <span
                v-for="ident in loginIdentities(u)"
                :key="String(ident.id)"
                class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 bg-bg text-accent rounded-chip"
                :title="ident.provider_issuer ? `${ident.provider} (${ident.provider_issuer})` : ident.provider"
              >
                {{ ident.provider }}
              </span>
              <span
                v-if="u.overrides.length > 0"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip"
              >
                {{ u.overrides.length }} override{{ u.overrides.length === 1 ? '' : 's' }}
              </span>
              <span v-if="u.disabled" class="px-1.5 py-0.5 font-mono text-[10px] bg-err-soft text-err rounded-chip">
                Disabled
              </span>
            </div>
            <div v-if="u.email" class="font-mono text-xs text-muted truncate">{{ u.email }}</div>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <button type="button" class="btn btn-sm" @click="openEditUser(u)">
              <Pencil class="h-3.5 w-3.5" />
              <span>Edit</span>
            </button>
            <button
              type="button"
              class="btn btn-sm text-err"
              :disabled="isSelfUser(u.id)"
              :title="isSelfUser(u.id) ? 'You cannot delete your own active account' : `Delete user ${u.username}`"
              :aria-label="`Delete user ${u.username}`"
              @click="requestDelete({ kind: 'user', id: u.id, label: u.username })"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- Roles -->
    <section v-else class="space-y-3">
      <div class="flex justify-end">
        <button type="button" class="btn btn-primary" @click="openCreateRole">
          <Plus class="h-3.5 w-3.5" />
          <span>Add Role</span>
        </button>
      </div>
      <div class="divide-y divide-border border border-border rounded-ui bg-card">
        <div
          v-for="r in roles"
          :key="String(r.id)"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
        >
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <Shield class="h-3.5 w-3.5 text-accent" />
              <span class="text-sm font-semibold text-fg">{{ r.name }}</span>
              <span v-if="isBuiltInRole(r)" class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-obi border border-border text-muted rounded-chip">
                System
              </span>
            </div>
            <p v-if="r.description" class="text-xs text-muted">{{ r.description }}</p>
            <div class="flex flex-wrap gap-1">
              <span
                v-for="perm in r.permissions"
                :key="perm"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-muted rounded-chip"
                :title="perm"
              >
                {{ permLabel(perm) }}
              </span>
            </div>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <button type="button" class="btn btn-sm" title="Clone role" @click="openCloneRole(r)">
              <Copy class="h-3.5 w-3.5" />
              <span>Clone</span>
            </button>
            <template v-if="!isBuiltInRole(r)">
              <button
                type="button"
                class="btn btn-sm"
                :aria-label="`Edit role ${r.name}`"
                @click="openEditRole(r)"
              >
                <Pencil class="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                class="btn btn-sm text-err"
                :aria-label="`Delete role ${r.name}`"
                @click="requestDelete({ kind: 'role', id: String(r.id), label: r.name })"
              >
                <Trash2 class="h-3.5 w-3.5" />
              </button>
            </template>
          </div>
        </div>
      </div>
    </section>

    <!-- User Modal -->
    <ArchitecturalModal
      :open="userModalOpen"
      :title="userEditId ? 'Edit User & Access' : 'Add User'"
      size="lg"
      :busy="savingUser"
      @close="userModalOpen = false"
    >
      <form id="iam-user-form" class="space-y-4" @submit.prevent="saveUser">
        <p v-if="userModalError" class="alert alert-err text-xs" role="alert">{{ userModalError }}</p>
        <div
          v-if="isEditingSelf"
          class="flex items-start gap-2 rounded-ui border border-warn/40 bg-warn-soft p-3 text-xs text-warn"
          role="status"
        >
          <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
          <span>You are editing your own account. Disabling yourself is blocked to prevent self-lockout.</span>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Username</span>
            <input v-model="userForm.username" type="text" class="field text-base sm:text-sm" required />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Email</span>
            <input v-model="userForm.email" type="email" class="field text-base sm:text-sm" />
          </label>
        </div>

        <label class="block space-y-1">
          <span class="micro-label">Password {{ userEditId ? '(leave blank to keep)' : '' }}</span>
          <div class="relative">
            <input
              v-model="userForm.password"
              :type="showUserPassword ? 'text' : 'password'"
              class="field text-base sm:text-sm pr-10"
              autocomplete="new-password"
            />
            <button
              type="button"
              class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted hover:text-fg"
              :aria-label="showUserPassword ? 'Hide password' : 'Show password'"
              :aria-pressed="showUserPassword"
              @click="showUserPassword = !showUserPassword"
            >
              <EyeOff v-if="showUserPassword" class="h-4 w-4" />
              <Eye v-else class="h-4 w-4" />
            </button>
          </div>
        </label>

        <div class="space-y-1.5">
          <span class="micro-label">Manual Roles</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="r in roles"
              :key="String(r.id)"
              type="button"
              class="px-2.5 py-1 text-xs font-mono border rounded-chip cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed"
              :class="userForm.role_ids.includes(String(r.id)) ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-bg text-muted'"
              :disabled="!canAssignRole(r)"
              :title="!canAssignRole(r) ? 'Requires holding all permissions in this role (or Admin for system roles)' : r.name"
              @click="toggleRoleId(r)"
            >
              {{ r.name }}
            </button>
          </div>
          <div v-if="editingUserIdpRoles.length > 0" class="flex flex-wrap items-center gap-1.5 pt-1 text-[11px] text-muted">
            <span class="font-mono uppercase text-[10px]">Synced via IdP:</span>
            <span
              v-for="a in editingUserIdpRoles"
              :key="`${a.role_id}-${a.source}`"
              class="px-2 py-0.5 font-mono text-[10px] border border-accent/40 bg-obi text-fg rounded-chip"
              title="Managed automatically by your identity provider group mappings"
            >
              {{ a.role_name }} ({{ a.source }})
            </span>
          </div>
        </div>

        <div class="space-y-2 border-t border-border pt-3">
          <div class="micro-label">PER-USER PERMISSION OVERRIDES</div>
          <p class="text-xs text-muted">
            Override role permissions for this user. <strong>Deny</strong> always takes precedence over role grants.
          </p>
          <div class="divide-y divide-border border border-border rounded-ui bg-bg max-h-56 overflow-y-auto">
            <div
              v-for="p in PERMISSION_META"
              :key="p.key"
              class="px-3 py-2 flex items-center justify-between gap-2 text-xs"
            >
              <div class="min-w-0">
                <div class="font-medium text-fg">{{ p.label }}</div>
                <div class="font-mono text-[10px] text-muted">{{ p.key }}</div>
              </div>
              <select
                v-model="userForm.overrides[p.key]"
                class="field w-auto max-w-full text-base sm:text-xs py-1"
                :disabled="!canGrantPermission(p.key)"
                :aria-label="`Override for ${p.label}`"
              >
                <option value="default">Inherit Role</option>
                <option value="grant">Allow</option>
                <option value="deny" :disabled="editingUserIsAdmin">Deny</option>
              </select>
            </div>
          </div>
        </div>

        <!-- External Login Identities (Edit Mode) -->
        <div
          v-if="editingUser && loginIdentities(editingUser).length > 0"
          class="space-y-2 border-t border-border pt-3"
        >
          <div class="micro-label">LINKED EXTERNAL IDENTITIES</div>
          <div class="divide-y divide-border border border-border rounded-ui bg-bg">
            <div
              v-for="ident in loginIdentities(editingUser)"
              :key="String(ident.id)"
              class="px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs"
            >
              <div class="min-w-0 flex-1 space-y-0.5">
                <div class="flex items-center gap-2">
                  <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 text-accent rounded-chip">
                    {{ ident.provider }}
                  </span>
                  <span class="font-mono text-fg truncate">{{ ident.provider_subject }}</span>
                </div>
                <div v-if="ident.provider_issuer" class="font-mono text-[10px] text-muted truncate">
                  Issuer: {{ ident.provider_issuer }}
                </div>
              </div>
              <button
                type="button"
                class="btn btn-sm text-err shrink-0"
                :disabled="busyIdentityId === String(ident.id)"
                @click="handleUnlinkIdentity(ident)"
              >
                <Link2Off class="h-3.5 w-3.5" />
                <span>Unlink</span>
              </button>
            </div>
          </div>
        </div>

        <!-- Active Sessions (Edit Mode) -->
        <div v-if="userEditId" class="space-y-2 border-t border-border pt-3">
          <div class="flex items-center gap-1.5 micro-label">
            <Laptop class="h-3.5 w-3.5 text-muted" />
            <span>ACTIVE SESSIONS ({{ userSessions.length }})</span>
          </div>
          <div v-if="loadingUserSessions" class="text-xs font-mono text-muted">
            Loading sessions…
          </div>
          <div v-else-if="userSessions.length === 0" class="text-xs text-muted">
            No active sessions for this user.
          </div>
          <div v-else class="divide-y divide-border border border-border rounded-ui bg-bg max-h-48 overflow-y-auto">
            <div
              v-for="s in userSessions"
              :key="s.id"
              class="px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs"
            >
              <div class="min-w-0 space-y-0.5 font-mono">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="text-fg truncate">{{ s.user_agent || 'Browser session' }}</span>
                  <span
                    v-if="s.auth_provider"
                    class="px-1.5 py-0.5 text-[10px] uppercase border border-border bg-obi text-muted rounded-chip"
                  >
                    {{ s.auth_provider }}
                  </span>
                </div>
                <div class="text-[10px] text-muted">
                  IP {{ s.ip_address || 'unknown' }} · Expires {{ formatDateTime(s.expires_at) }}
                </div>
              </div>
              <button
                type="button"
                class="btn btn-sm text-err shrink-0"
                :disabled="busySessionId === s.id"
                @click="handleRevokeUserSession(s.id)"
              >
                Revoke
              </button>
            </div>
          </div>
        </div>

        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input
            v-model="userForm.disabled"
            type="checkbox"
            :disabled="isEditingSelf"
            class="accent-[var(--accent)]"
          />
          <span>Disable account</span>
        </label>
      </form>
      <template #footer>
        <button type="button" class="btn" :disabled="savingUser" @click="userModalOpen = false">Cancel</button>
        <button type="submit" form="iam-user-form" class="btn btn-primary" :disabled="savingUser">Save</button>
      </template>
    </ArchitecturalModal>

    <!-- Role Modal -->
    <ArchitecturalModal
      :open="roleModalOpen"
      :title="roleEditId ? 'Edit Role' : 'Add Role'"
      size="lg"
      :busy="savingRole"
      @close="roleModalOpen = false"
    >
      <form id="iam-role-form" class="space-y-4" @submit.prevent="saveRole">
        <p v-if="roleModalError" class="alert alert-err text-xs" role="alert">{{ roleModalError }}</p>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Role Name</span>
            <input v-model="roleForm.name" type="text" class="field text-base sm:text-sm" required />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Description</span>
            <input v-model="roleForm.description" type="text" class="field text-base sm:text-sm" />
          </label>
        </div>

        <div class="space-y-3">
          <div v-for="group in PERM_GROUPS" :key="group" class="space-y-1.5">
            <span class="micro-label">{{ group }}</span>
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
              <label
                v-for="p in PERMISSION_META.filter((m) => m.group === group)"
                :key="p.key"
                class="flex items-start gap-2 border border-border bg-bg rounded-ui p-2.5"
                :class="canGrantPermission(p.key) ? 'cursor-pointer' : 'opacity-50 cursor-not-allowed'"
              >
                <input
                  type="checkbox"
                  class="accent-[var(--accent)] mt-0.5"
                  :checked="roleForm.permissions.includes(p.key)"
                  :disabled="!canGrantPermission(p.key)"
                  @change="togglePerm(p.key)"
                />
                <span class="min-w-0">
                  <span class="block text-xs font-medium text-fg">{{ p.label }}</span>
                  <span class="block text-[11px] text-muted">{{ p.description }}</span>
                </span>
              </label>
            </div>
          </div>
        </div>
      </form>
      <template #footer>
        <button type="button" class="btn" :disabled="savingRole" @click="roleModalOpen = false">Cancel</button>
        <button type="submit" form="iam-role-form" class="btn btn-primary" :disabled="savingRole">Save</button>
      </template>
    </ArchitecturalModal>

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Confirm Deletion"
      :message="deleteTarget ? `Delete '${deleteTarget.label}'?` : null"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>

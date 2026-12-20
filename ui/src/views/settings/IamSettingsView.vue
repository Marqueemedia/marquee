<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue';
import { RouterLink } from 'vue-router';
import {
  CheckCircle2,
  Copy,
  Eye,
  EyeOff,
  Inbox,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Shield,
  Trash2,
  UserPlus,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import {
  createRole,
  createUser,
  deleteRole,
  deleteUser,
  listRoles,
  listUsers,
  setUserOverrides,
  updateRole,
  updateUser,
  type PermissionEffect,
  type RoleResponse,
  type UserResponse,
} from '@/api/iam';
import {
  grantExternalAuthUser,
  listPlexAuthUsers,
  type ExternalServerUserResponse,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';

interface PermMeta {
  key: string;
  label: string;
  description: string;
  group: 'Library' | 'Queue & Downloads' | 'Requests' | 'System & Security';
}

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
  { key: 'system.settings', label: 'System Settings', description: 'Modify instance, quality, indexer, and integration settings.', group: 'System & Security' },
  { key: 'system.users', label: 'Manage Users & Roles', description: 'Create/edit users, roles, and external auth grants.', group: 'System & Security' },
  { key: 'system.audit', label: 'Audit & Logs', description: 'Inspect security audit trails and system logs.', group: 'System & Security' },
];

const PERM_GROUPS = ['Library', 'Queue & Downloads', 'Requests', 'System & Security'] as const;

const activeTab = ref<'users' | 'roles'>('users');
const loading = ref(true);
const error = ref('');
const feedback = ref('');
const users = ref<UserResponse[]>([]);
const roles = ref<RoleResponse[]>([]);
const plexServerUsers = ref<ExternalServerUserResponse[]>([]);
const loadingPlexUsers = ref(false);
const plexRoleSelection = reactive<Record<string, string>>({});
const importingPlexId = ref<string | null>(null);

const unlinkedPlexUsers = computed(() =>
  plexServerUsers.value.filter((u) => !u.linked_user_id),
);

const availableRoleNames = computed(() => {
  const names = roles.value.map((r) => r.name);
  return names.length > 0 ? names : ['Requester', 'User', 'Viewer', 'Moderator', 'Admin'];
});

// User modal
const userModalOpen = ref(false);
const userEditId = ref<string | null>(null);
const savingUser = ref(false);
const userModalError = ref('');
const showUserPassword = ref(false);
const userForm = reactive({
  username: '',
  email: '',
  password: '',
  disabled: false,
  role_ids: [] as string[],
  overrides: {} as Record<string, PermissionEffect | 'default'>,
});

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

async function loadPlexUsers(): Promise<void> {
  loadingPlexUsers.value = true;
  try {
    const res = await listPlexAuthUsers({});
    plexServerUsers.value = res.server_users ?? [];
    const defaultRole = availableRoleNames.value.includes('Requester')
      ? 'Requester'
      : availableRoleNames.value[0] ?? 'Requester';
    for (const u of plexServerUsers.value) {
      if (!plexRoleSelection[u.external_id]) {
        plexRoleSelection[u.external_id] = defaultRole;
      }
    }
  } catch {
    plexServerUsers.value = [];
  } finally {
    loadingPlexUsers.value = false;
  }
}

async function importPlexUser(u: ExternalServerUserResponse): Promise<void> {
  if (importingPlexId.value) return;
  importingPlexId.value = u.external_id;
  error.value = '';
  feedback.value = '';
  try {
    const role = plexRoleSelection[u.external_id] || 'Requester';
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
    error.value = err instanceof ApiClientError ? err.message : 'Failed to import Plex user.';
  } finally {
    importingPlexId.value = null;
  }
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
  void loadPlexUsers();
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

function openCreateUser(): void {
  userEditId.value = null;
  userModalError.value = '';
  showUserPassword.value = false;
  userForm.username = '';
  userForm.email = '';
  userForm.password = '';
  userForm.disabled = false;
  userForm.role_ids = roles.value[0] ? [String(roles.value[0].id)] : [];
  resetOverridesMap();
  userModalOpen.value = true;
}

function openEditUser(u: UserResponse): void {
  userEditId.value = String(u.id);
  userModalError.value = '';
  showUserPassword.value = false;
  userForm.username = u.username;
  userForm.email = u.email ?? '';
  userForm.password = '';
  userForm.disabled = u.disabled;
  userForm.role_ids = roles.value
    .filter((r) => u.roles.includes(r.name))
    .map((r) => String(r.id));
  resetOverridesMap(u);
  userModalOpen.value = true;
}

function toggleRoleId(id: string): void {
  const idx = userForm.role_ids.indexOf(id);
  if (idx >= 0) userForm.role_ids.splice(idx, 1);
  else userForm.role_ids.push(id);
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
  try {
    let targetUserId = userEditId.value;
    if (targetUserId) {
      await updateUser(targetUserId, {
        username: userForm.username.trim(),
        email: userForm.email.trim() || null,
        password: userForm.password.trim() || undefined,
        disabled: userForm.disabled,
        role_ids: userForm.role_ids,
      });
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
    }

    const overrideList = Object.entries(userForm.overrides)
      .filter(([, eff]) => eff === 'grant' || eff === 'deny')
      .map(([permission, effect]) => ({ permission, effect: effect as PermissionEffect }));

    await setUserOverrides(targetUserId, { overrides: overrideList });

    userModalOpen.value = false;
    feedback.value = `Saved user "${userForm.username.trim()}".`;
    await loadAll();
  } catch (err) {
    userModalError.value = err instanceof ApiClientError ? err.message : 'Failed to save user.';
  } finally {
    savingUser.value = false;
  }
}

function openCreateRole(): void {
  roleEditId.value = null;
  roleModalError.value = '';
  roleForm.name = '';
  roleForm.description = '';
  roleForm.permissions = ['library.view'];
  roleModalOpen.value = true;
}

function openCloneRole(r: RoleResponse): void {
  roleEditId.value = null;
  roleModalError.value = '';
  roleForm.name = `${r.name} (Copy)`;
  roleForm.description = r.description ?? '';
  roleForm.permissions = [...r.permissions];
  roleModalOpen.value = true;
}

function openEditRole(r: RoleResponse): void {
  roleEditId.value = String(r.id);
  roleModalError.value = '';
  roleForm.name = r.name;
  roleForm.description = r.description ?? '';
  roleForm.permissions = [...r.permissions];
  roleModalOpen.value = true;
}

function togglePerm(p: string): void {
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
  <div class="space-y-4 max-w-5xl min-w-0">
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
      <div class="flex justify-end">
        <button type="button" class="btn btn-primary" @click="openCreateUser">
          <Plus class="h-3.5 w-3.5" />
          <span>Add User</span>
        </button>
      </div>
      <div class="divide-y divide-border border border-border rounded-ui bg-card">
        <div
          v-for="u in users"
          :key="u.id"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
        >
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <span class="text-sm font-semibold text-fg">{{ u.username }}</span>
              <span
                v-for="role in u.roles"
                :key="role"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-fg rounded-chip"
              >
                {{ role }}
              </span>
              <span
                v-for="ident in u.identities"
                :key="String(ident.id)"
                class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 bg-bg text-accent rounded-chip"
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
            <div v-if="u.email" class="font-mono text-xs text-muted">{{ u.email }}</div>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <button type="button" class="btn btn-sm" @click="openEditUser(u)">
              <Pencil class="h-3.5 w-3.5" />
              <span>Edit</span>
            </button>
            <button
              type="button"
              class="btn btn-sm text-err"
              :aria-label="`Delete user ${u.username}`"
              @click="requestDelete({ kind: 'user', id: u.id, label: u.username })"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>

      <!-- Discovered Plex Server Users (persisted from Settings -> Auth / Requests) -->
      <div
        v-if="unlinkedPlexUsers.length > 0"
        data-iam-plex-users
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
                v-model="plexRoleSelection[pu.external_id]"
                :aria-label="`Role for Plex user ${pu.username}`"
                class="field w-36 text-base sm:text-xs"
              >
                <option v-for="rn in availableRoleNames" :key="rn" :value="rn">
                  {{ rn }}
                </option>
              </select>
              <button
                type="button"
                class="btn btn-sm btn-primary"
                :disabled="importingPlexId === pu.external_id"
                @click="importPlexUser(pu)"
              >
                <Loader2 v-if="importingPlexId === pu.external_id" class="h-3.5 w-3.5 animate-spin" />
                <UserPlus v-else class="h-3.5 w-3.5" />
                <span>Import</span>
              </button>
            </div>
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
              <span v-if="r.is_system" class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-obi border border-border text-muted rounded-chip">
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
            <template v-if="!r.is_system">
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
          <span class="micro-label">Assigned Roles</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="r in roles"
              :key="String(r.id)"
              type="button"
              class="px-2.5 py-1 text-xs font-mono border rounded-chip cursor-pointer"
              :class="userForm.role_ids.includes(String(r.id)) ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-bg text-muted'"
              @click="toggleRoleId(String(r.id))"
            >
              {{ r.name }}
            </button>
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
                :aria-label="`Override for ${p.label}`"
              >
                <option value="default">Inherit Role</option>
                <option value="grant">Allow</option>
                <option value="deny">Deny</option>
              </select>
            </div>
          </div>
        </div>

        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="userForm.disabled" type="checkbox" class="accent-[var(--accent)]" />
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
                class="flex items-start gap-2 border border-border bg-bg rounded-ui p-2.5 cursor-pointer"
              >
                <input
                  type="checkbox"
                  class="accent-[var(--accent)] mt-0.5"
                  :checked="roleForm.permissions.includes(p.key)"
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

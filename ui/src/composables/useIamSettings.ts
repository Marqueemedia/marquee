/**
 * Composable owning IAM state, fail-closed anti-escalation checks, modal orchestration, and
 * delete confirmations for `/settings/iam` (`IamSettingsView.vue`).
 */
import { computed, onMounted, ref } from 'vue';
import {
  deleteRole,
  deleteUser,
  listRoles,
  listUsers,
  type RoleResponse,
  type UserResponse,
} from '@/api/iam';
import { isBuiltInRole } from '@/components/settings/iam/permissions';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

export function useIamSettings() {
  const auth = useAuthStore();
  const activeTab = ref<'users' | 'roles'>('users');
  const loading = ref(true);
  const error = ref('');
  const feedback = ref('');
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
  let loadSeq = 0;

  // Fail closed when principal is absent so privileged controls never appear unauthenticated.
  const isActorAdmin = computed(() => Boolean(auth.principal?.roles?.includes('Admin')));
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

  const tabs = computed(() => [
    { id: 'users', label: 'Users', count: users.value.length },
    { id: 'roles', label: 'Roles & Permissions', count: roles.value.length },
  ]);

  async function loadAll(): Promise<void> {
    const seq = ++loadSeq;
    loading.value = true;
    error.value = '';
    try {
      const [u, r] = await Promise.all([listUsers(), listRoles()]);
      if (seq !== loadSeq) return;
      users.value = u;
      roles.value = r;
      // Keep active editingUser object fresh (e.g., after unlinking an external identity).
      if (editingUser.value) {
        editingUser.value =
          u.find((item) => String(item.id) === String(editingUser.value?.id)) ?? null;
      }
    } catch (err) {
      if (seq !== loadSeq) return;
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load users and roles.';
    } finally {
      if (seq === loadSeq) {
        loading.value = false;
      }
    }
  }

  function openCreateUser(): void {
    editingUser.value = null;
    userModalOpen.value = true;
  }

  function openEditUser(u: UserResponse): void {
    if (!canManageTargetUser(u)) return;
    editingUser.value = u;
    userModalOpen.value = true;
  }

  function closeUserModal(): void {
    userModalOpen.value = false;
    editingUser.value = null;
  }

  function openCreateRole(): void {
    editingRole.value = null;
    cloningRole.value = null;
    roleModalOpen.value = true;
  }

  function openCloneRole(r: RoleResponse): void {
    editingRole.value = null;
    cloningRole.value = r;
    roleModalOpen.value = true;
  }

  function openEditRole(r: RoleResponse): void {
    if (isBuiltInRole(r)) return;
    editingRole.value = r;
    cloningRole.value = null;
    roleModalOpen.value = true;
  }

  function closeRoleModal(): void {
    roleModalOpen.value = false;
    editingRole.value = null;
    cloningRole.value = null;
  }

  function requestDelete(target: { kind: 'user' | 'role'; id: string; label: string }): void {
    deleteError.value = null;
    deleteTarget.value = target;
  }

  function closeDeleteModal(): void {
    deleteTarget.value = null;
    deleteError.value = null;
  }

  async function handleEntitySaved(message: string): Promise<void> {
    feedback.value = message;
    error.value = '';
    await loadAll();
  }

  async function confirmDelete(): Promise<void> {
    if (!deleteTarget.value) return;
    const target = deleteTarget.value;
    deleting.value = true;
    deleteError.value = null;
    error.value = '';
    feedback.value = '';
    try {
      if (target.kind === 'user') await deleteUser(target.id);
      else await deleteRole(target.id);
      closeDeleteModal();
      feedback.value = `Deleted ${target.kind} "${target.label}".`;
      await loadAll();
    } catch (err) {
      deleteError.value = err instanceof ApiClientError ? err.message : 'Delete failed.';
    } finally {
      deleting.value = false;
    }
  }

  onMounted(() => {
    void loadAll();
  });

  return {
    activeTab,
    tabs,
    loading,
    error,
    feedback,
    users,
    roles,
    userModalOpen,
    editingUser,
    roleModalOpen,
    editingRole,
    cloningRole,
    deleteTarget,
    deleting,
    deleteError,
    canGrantPermission,
    canAssignRole,
    canManageTargetUser,
    isSelfUser,
    loadAll,
    openCreateUser,
    openEditUser,
    closeUserModal,
    openCreateRole,
    openCloneRole,
    openEditRole,
    closeRoleModal,
    requestDelete,
    closeDeleteModal,
    handleEntitySaved,
    confirmDelete,
  };
}

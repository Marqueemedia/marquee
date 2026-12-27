<script setup lang="ts">
/**
 * Identity & Access Management settings view (`/settings/iam`).
 * Thin shell orchestrating Users/Roles tabs, edit modals, and delete confirmation via `useIamSettings`.
 */
import { CheckCircle2, Inbox } from 'lucide-vue-next';
import { RouterLink } from 'vue-router';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import IamRoleModal from '@/components/settings/iam/IamRoleModal.vue';
import IamRolesTab from '@/components/settings/iam/IamRolesTab.vue';
import IamUserModal from '@/components/settings/iam/IamUserModal.vue';
import IamUsersTab from '@/components/settings/iam/IamUsersTab.vue';
import { useIamSettings } from '@/composables/useIamSettings';

const {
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
} = useIamSettings();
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

    <IamUsersTab
      v-else-if="activeTab === 'users'"
      :users="users"
      :is-self-user="isSelfUser"
      :can-manage-user="canManageTargetUser"
      @create="openCreateUser"
      @edit="openEditUser"
      @delete="requestDelete({ kind: 'user', id: $event.id, label: $event.username })"
    />

    <IamRolesTab
      v-else
      :roles="roles"
      @create="openCreateRole"
      @clone="openCloneRole"
      @edit="openEditRole"
      @delete="requestDelete({ kind: 'role', id: String($event.id), label: $event.name })"
    />

    <IamUserModal
      :open="userModalOpen"
      :user="editingUser"
      :roles="roles"
      :is-self="Boolean(editingUser && isSelfUser(editingUser.id))"
      :can-assign-role="canAssignRole"
      :can-grant-permission="canGrantPermission"
      @close="closeUserModal"
      @saved="handleEntitySaved"
      @identities-changed="loadAll"
    />

    <IamRoleModal
      :open="roleModalOpen"
      :editing-role="editingRole"
      :clone-from="cloningRole"
      :can-grant-permission="canGrantPermission"
      @close="closeRoleModal"
      @saved="handleEntitySaved"
    />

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

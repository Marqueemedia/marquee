<script setup lang="ts">
/**
 * Unified Users & Access settings view (`/settings/users`).
 *
 * Consolidates IAM (users, roles, permission overrides) and Requests governance (role/user
 * quotas, profile grants, shareable invites, Plex imports, global request defaults) with strict
 * RBAC gating so `requests.manage`-only moderators never see or call admin IAM endpoints.
 */
import { CheckCircle2, Loader2, Pencil, Zap } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import IamRoleModal from '@/components/settings/iam/IamRoleModal.vue';
import IamRolesTab from '@/components/settings/iam/IamRolesTab.vue';
import IamUserModal from '@/components/settings/iam/IamUserModal.vue';
import IamUsersTab from '@/components/settings/iam/IamUsersTab.vue';
import AddRequesterUserModal from '@/components/settings/requests/AddRequesterUserModal.vue';
import BulkJellyfinImportModal from '@/components/settings/requests/BulkJellyfinImportModal.vue';
import BulkPlexImportModal from '@/components/settings/requests/BulkPlexImportModal.vue';
import InvitesModal from '@/components/settings/requests/InvitesModal.vue';
import {
  formatQuotaSummary,
  summarizeRoleGrants,
} from '@/components/settings/requests/policyHelpers';
import RequestDefaultsAndRolesTab from '@/components/settings/requests/RequestDefaultsAndRolesTab.vue';
import RequesterUsersTab from '@/components/settings/requests/RequesterUsersTab.vue';
import RolePolicyEditorModal from '@/components/settings/requests/RolePolicyEditorModal.vue';
import UserRequestPolicyModal from '@/components/settings/requests/UserRequestPolicyModal.vue';
import { useUsersAccessSettings } from '@/composables/useUsersAccessSettings';

const {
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
} = useUsersAccessSettings();

async function handleEntitySaved(message: string): Promise<void> {
  feedback.value = message;
  error.value = '';
  await loadAll();
}
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Manage user accounts, RBAC roles, request quotas, allowed quality profiles, shareable invite links, and Plex imports.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Users and access sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 flex items-center justify-center gap-2 text-xs font-mono text-muted">
      <Loader2 class="h-4 w-4 animate-spin" />
      <span>Loading users &amp; access…</span>
    </div>

    <!-- Tab 1: Users -->
    <template v-else-if="activeTab === 'users'">
      <IamUsersTab
        v-if="canManageIam"
        :users="users"
        :is-self-user="isSelfUser"
        :can-manage-user="canManageTargetUser"
        :can-edit-user-request-policy="canEditUserRequestPolicy"
        :can-write-iam="canManageIamUsersWrite"
        :user-policy-by-id="userPolicyById"
        :role-policy-by-id="rolePolicyById"
        :profile-name-map="profileNameMap"
        :can-edit-policies="canEditPolicies"
        :can-write-policies="canWritePolicies"
        :can-import-plex="canImportPlex"
        :active-invites-count="activeInvitesCount"
        :unlinked-plex-users="unlinkedPlexUsers"
        :requester-role-names="requesterRoleNames"
        :plex-role-selection="plexRoleSelection"
        :loading-plex-users="loadingPlexUsers"
        :importing-plex-id="importingPlexId"
        @create="openCreateUser"
        @edit="openEditUser"
        @delete="deleteError = null; deleteTarget = { kind: 'user', id: $event.id, label: $event.username }"
        @open-invites="openInvitesModal"
        @open-plex-import="plexImportOpen = true"
        @open-jellyfin-import="jellyfinImportOpen = true"
        @edit-request-policy="editingUserPolicy = $event"
        @refresh-plex="loadPlexUsers"
        @import-plex-user="importDiscoveredPlexUser"
        @update-plex-role="(id, role) => (plexRoleSelection[id] = role)"
      />

      <RequesterUsersTab
        v-else
        :requester-users="requesterUsers"
        :hidden-staff-count="hiddenStaffCount"
        :role-policy-by-id="rolePolicyById"
        :profile-name-map="profileNameMap"
        :active-invites-count="activeInvitesCount"
        :unlinked-plex-users="unlinkedPlexUsers"
        :requester-role-names="requesterRoleNames"
        :plex-role-selection="plexRoleSelection"
        :loading-plex-users="loadingPlexUsers"
        :importing-plex-id="importingPlexId"
        :can-manage-iam-users="canManageIamUsersWrite"
        :can-view-system-settings="canViewSystemSettings"
        :can-edit-policies="canEditPolicies"
        :can-write-policies="canWritePolicies"
        @open-add-user="addRequesterOpen = true"
        @open-plex-import="plexImportOpen = true"
        @open-jellyfin-import="jellyfinImportOpen = true"
        @open-invites="openInvitesModal"
        @edit-user="editingUserPolicy = $event"
        @refresh-plex="loadPlexUsers"
        @import-plex-user="importDiscoveredPlexUser"
        @update-plex-role="(id, role) => (plexRoleSelection[id] = role)"
      />
    </template>

    <!-- Tab 2: Roles & Policies -->
    <template v-else-if="activeTab === 'roles'">
      <IamRolesTab
        v-if="canManageIam"
        :roles="roles"
        :role-policy-by-id="rolePolicyById"
        :profile-name-map="profileNameMap"
        :can-write-iam="canManageIamUsersWrite"
        :can-manage-role="canManageRole"
        :can-edit-role-policy="canEditRolePolicy"
        :can-write-policies="canWritePolicies"
        @create="openCreateRole"
        @clone="openCloneRole"
        @edit="openEditRole"
        @delete="deleteError = null; deleteTarget = { kind: 'role', id: String($event.id), label: $event.name }"
        @edit-policy="editingRolePolicy = $event"
      />

      <section v-else class="space-y-3">
        <div class="micro-label">REQUESTER ROLE TEMPLATES</div>
        <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
          <div
            v-for="rp in requesterRolePolicies"
            :key="String(rp.role_id)"
            class="rounded-ui border border-border bg-card p-4 space-y-2.5"
          >
            <div class="flex items-start justify-between gap-2">
              <div>
                <h4 class="text-sm font-semibold text-fg">{{ rp.role_name }}</h4>
                <p class="mt-0.5 text-[11px] font-mono text-muted">
                  Movies: {{ formatQuotaSummary(rp.quota.movie_limit, rp.quota.movie_window_days) }}
                  · TV: {{ formatQuotaSummary(rp.quota.tv_limit, rp.quota.tv_window_days) }}
                </p>
              </div>
              <button
                v-if="canEditRolePolicy(rp)"
                type="button"
                class="btn btn-sm shrink-0"
                @click="editingRolePolicy = rp"
              >
                <Pencil class="h-3 w-3" />
                <span>Edit Policy</span>
              </button>
            </div>
            <div class="flex flex-wrap gap-1 pt-2 border-t border-border">
              <template v-if="rp.profile_grants.length > 0">
                <span
                  v-for="g in summarizeRoleGrants(rp.profile_grants, profileNameMap)"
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
    </template>

    <!-- Tab 3: Request Defaults -->
    <RequestDefaultsAndRolesTab
      v-else
      :form="generalForm"
      :requester-role-policies="requesterRolePolicies"
      :profile-name-map="profileNameMap"
      :saving-general="savingGeneral"
      :can-edit-settings="canEditRequestSettings"
      :can-write-policies="canWritePolicies"
      :show-role-cards="false"
      @save-general="saveGeneral"
      @edit-role="editingRolePolicy = $event"
    />

    <!-- IAM Modals -->
    <IamUserModal
      v-if="canManageIam"
      :open="userModalOpen"
      :user="editingUser"
      :roles="roles"
      :is-self="Boolean(editingUser && isSelfUser(editingUser.id))"
      :is-actor-admin="isActorAdmin"
      :can-assign-role="canAssignRole"
      :can-grant-permission="canGrantPermission"
      @close="userModalOpen = false; editingUser = null"
      @saved="handleEntitySaved"
      @identities-changed="loadAll"
    />

    <IamRoleModal
      v-if="canManageIam"
      :open="roleModalOpen"
      :editing-role="editingRole"
      :clone-from="cloningRole"
      :can-grant-permission="canGrantPermission"
      @close="roleModalOpen = false; editingRole = null; cloningRole = null"
      @saved="handleEntitySaved"
    />

    <!-- Request & Invite Modals -->
    <AddRequesterUserModal
      :open="addRequesterOpen"
      :profiles="profiles"
      :requester-role-policies="requesterRolePolicies"
      :role-policy-by-id="rolePolicyById"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="addRequesterOpen = false"
      @created="(msg) => { addRequesterOpen = false; void handleEntitySaved(msg); }"
      @partial-error="(msg) => { addRequesterOpen = false; feedback = ''; error = msg; void loadAll(); }"
    />

    <RolePolicyEditorModal
      :role="editingRolePolicy"
      :profiles="profiles"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="editingRolePolicy = null"
      @saved="(name) => { editingRolePolicy = null; void handleEntitySaved('Updated request policy for role \'' + name + '\'.'); }"
    />

    <UserRequestPolicyModal
      :user="editingUserPolicy"
      :profiles="profiles"
      :role-policy-by-id="rolePolicyById"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="editingUserPolicy = null"
      @saved="(username) => { editingUserPolicy = null; void handleEntitySaved('Updated request access for \'' + username + '\'.'); }"
    />

    <BulkPlexImportModal
      :open="plexImportOpen"
      :profiles="profiles"
      :role-policies="requesterRolePolicies"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="plexImportOpen = false"
      @imported="(count) => handleEntitySaved(`Processed ${count} Plex user(s).`)"
    />

    <BulkJellyfinImportModal
      :open="jellyfinImportOpen"
      :profiles="profiles"
      :role-policies="requesterRolePolicies"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="jellyfinImportOpen = false"
      @imported="(count) => handleEntitySaved(`Processed ${count} Jellyfin / Emby user(s).`)"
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

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Confirm Deletion"
      :message="deleteTarget ? `Delete '${deleteTarget.label}'?` : null"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="deleteTarget = null; deleteError = null"
      @confirm="confirmDelete"
    />
  </div>
</template>

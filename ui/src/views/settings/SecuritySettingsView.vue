<script setup lang="ts">
/**
 * Security & Audit settings view (`/settings/security`).
 * Thin shell orchestrating API keys, active sessions, and audit log tabs via `useSecuritySettings`.
 */
import { CheckCircle2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import ApiKeyEditModal from '@/components/settings/security/ApiKeyEditModal.vue';
import SecurityApiKeysTab from '@/components/settings/security/SecurityApiKeysTab.vue';
import SecurityAuditLogTab from '@/components/settings/security/SecurityAuditLogTab.vue';
import SecuritySessionsTab from '@/components/settings/security/SecuritySessionsTab.vue';
import { useSecuritySettings } from '@/composables/useSecuritySettings';

const {
  router,
  activeTab,
  tabs,
  loading,
  error,
  feedback,
  apiKeys,
  sessions,
  auditLogs,
  knownUsers,
  revealedKey,
  editingKey,
  auditCategory,
  auditUserId,
  auditPage,
  auditPageSize,
  auditTotal,
  auditHasMore,
  deleteTarget,
  deleting,
  deleteError,
  canViewSettings,
  canManageUsers,
  availableScopes,
  otherSessionsCount,
  clearRevealedKey,
  requestDelete,
  closeDeleteModal,
  loadTab,
  onKeyCreated,
  onKeyUpdated,
  confirmDelete,
} = useSecuritySettings();
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Manage your account's scoped API keys and active sessions, and inspect the instance-wide security audit log.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Security sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <SecurityApiKeysTab
      v-if="activeTab === 'keys'"
      :api-keys="apiKeys"
      :loading="loading"
      :available-scopes="availableScopes"
      :can-view-settings="canViewSettings"
      :revealed-key="revealedKey"
      @created="onKeyCreated"
      @dismiss-revealed="clearRevealedKey"
      @edit="editingKey = $event"
      @revoke="requestDelete({ kind: 'key', id: String($event.id), label: $event.name })"
      @open-integrations="router?.push('/settings/integrations')"
      @error="error = $event"
    />

    <SecuritySessionsTab
      v-else-if="activeTab === 'sessions'"
      :sessions="sessions"
      :other-sessions-count="otherSessionsCount"
      :loading="loading"
      @revoke="requestDelete({ kind: 'session', id: $event.id, label: $event.ip_address || $event.id, isCurrent: $event.is_current })"
      @revoke-others="requestDelete({ kind: 'other_sessions', id: 'others', label: `${otherSessionsCount} other session(s)` })"
    />

    <SecurityAuditLogTab
      v-else
      :logs="auditLogs"
      :known-users="knownUsers"
      :can-manage-users="canManageUsers"
      :loading="loading"
      :total="auditTotal"
      :has-more="auditHasMore"
      :page="auditPage"
      :page-size="auditPageSize"
      :category="auditCategory"
      :user-id="auditUserId"
      @update:category="auditCategory = $event"
      @update:user-id="auditUserId = $event"
      @update:page="auditPage = $event"
      @update:page-size="auditPageSize = $event"
      @refresh="loadTab"
    />

    <ApiKeyEditModal
      :api-key="editingKey"
      :available-scopes="availableScopes"
      @close="editingKey = null"
      @saved="onKeyUpdated"
    />

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      :title="
        deleteTarget?.kind === 'key'
          ? 'Revoke API Key'
          : deleteTarget?.kind === 'other_sessions'
            ? 'Revoke All Other Sessions'
            : 'Revoke Session'
      "
      :message="
        deleteTarget
          ? deleteTarget.isCurrent
            ? `Revoke your current session (${deleteTarget.label})? You will be signed out immediately.`
            : `Revoke '${deleteTarget.label}'?`
          : null
      "
      confirm-label="Revoke"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>

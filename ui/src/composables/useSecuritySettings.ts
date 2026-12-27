/**
 * Composable owning state, RBAC gating, `loadSeq`-guarded fetching, audit pagination, and
 * revocation confirmations for `/settings/security` (`SecuritySettingsView.vue`).
 */
import { computed, onMounted, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { listUsers, type UserResponse } from '@/api/iam';
import {
  deleteApiKey,
  listApiKeys,
  listAuditLogs,
  listSessions,
  revokeOtherSessions,
  revokeSession,
  type ApiKeyResponse,
  type AuditLogResponse,
  type SessionResponse,
} from '@/api/security';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

export type AuditCategory =
  | ''
  | 'auth.'
  | 'account.'
  | 'api_key.'
  | 'iam.'
  | 'invites.'
  | 'requests.'
  | 'import_list.'
  | 'security.'
  | 'settings.'
  | 'integration.'
  | 'library.'
  | 'media.'
  | 'system.';

export interface SecurityDeleteTarget {
  kind: 'key' | 'session' | 'other_sessions';
  id: string;
  label: string;
  isCurrent?: boolean;
}

export function useSecuritySettings() {
  const auth = useAuthStore();
  const router = useRouter();
  const activeTab = ref<'keys' | 'sessions' | 'audit'>('keys');
  const loading = ref(true);
  const error = ref('');
  const feedback = ref('');

  const apiKeys = ref<ApiKeyResponse[]>([]);
  const sessions = ref<SessionResponse[]>([]);
  const auditLogs = ref<AuditLogResponse[]>([]);
  const knownUsers = ref<UserResponse[]>([]);
  const revealedKey = ref<string | null>(null);
  const revealedKeyId = ref<string | null>(null);
  const editingKey = ref<ApiKeyResponse | null>(null);

  const auditCategory = ref<AuditCategory>('');
  const auditUserId = ref('');
  const auditPage = ref(1);
  const auditPageSize = ref<25 | 50>(25);
  const auditTotal = ref(0);
  const auditHasMore = ref(false);
  let loadSeq = 0;

  const deleteTarget = ref<SecurityDeleteTarget | null>(null);
  const deleting = ref(false);
  const deleteError = ref<string | null>(null);

  const canViewAudit = computed(() => auth.hasPermission('system.audit'));
  const canViewSettings = computed(() => auth.hasPermission('system.settings'));
  const canManageUsers = computed(() => auth.hasPermission('system.users'));
  const availableScopes = computed(() =>
    auth.principal ? [...auth.principal.permissions].sort() : [],
  );
  const otherSessionsCount = computed(() => sessions.value.filter((s) => !s.is_current).length);

  const tabs = computed(() => [
    { id: 'keys', label: 'API Keys', count: apiKeys.value.length },
    { id: 'sessions', label: 'Active Sessions', count: sessions.value.length },
    ...(canViewAudit.value
      ? [{ id: 'audit', label: 'Audit Log', count: auditTotal.value || auditLogs.value.length }]
      : []),
  ]);

  function clearRevealedKey(): void {
    revealedKey.value = null;
    revealedKeyId.value = null;
  }

  function requestDelete(target: SecurityDeleteTarget): void {
    deleteError.value = null;
    deleteTarget.value = target;
  }

  function closeDeleteModal(): void {
    deleteTarget.value = null;
    deleteError.value = null;
  }

  async function loadTab(): Promise<void> {
    if (activeTab.value === 'audit' && !canViewAudit.value) {
      activeTab.value = 'keys';
      return;
    }
    const seq = ++loadSeq;
    const tab = activeTab.value;
    loading.value = true;
    error.value = '';
    try {
      if (tab === 'keys') {
        const list = await listApiKeys();
        if (seq !== loadSeq) return;
        apiKeys.value = list;
      } else if (tab === 'sessions') {
        const list = await listSessions();
        if (seq !== loadSeq) return;
        sessions.value = list;
      } else {
        if (canManageUsers.value && knownUsers.value.length === 0) {
          const users = await listUsers().catch(() => []);
          if (seq !== loadSeq) return;
          knownUsers.value = users;
        }
        const page = await listAuditLogs({
          page: auditPage.value,
          page_size: auditPageSize.value,
          event_type: auditCategory.value || undefined,
          user_id: auditUserId.value.trim() || undefined,
        });
        if (seq !== loadSeq) return;
        auditLogs.value = page.items;
        auditTotal.value = page.total;
        auditHasMore.value = page.has_more;
      }
    } catch (err) {
      if (seq !== loadSeq) return;
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load security data.';
    } finally {
      if (seq === loadSeq) {
        loading.value = false;
      }
    }
  }

  function onKeyCreated(key: ApiKeyResponse, rawKey: string): void {
    revealedKey.value = rawKey;
    revealedKeyId.value = String(key.id);
    error.value = '';
    feedback.value = '';
    void loadTab();
  }

  function onKeyUpdated(updated: ApiKeyResponse): void {
    apiKeys.value = apiKeys.value.map((k) => (String(k.id) === String(updated.id) ? updated : k));
    feedback.value = `Updated API key "${updated.name}".`;
    editingKey.value = null;
  }

  async function confirmDelete(): Promise<void> {
    if (!deleteTarget.value) return;
    deleting.value = true;
    deleteError.value = null;
    error.value = '';
    feedback.value = '';
    try {
      const target = deleteTarget.value;
      if (target.kind === 'key') {
        await deleteApiKey(target.id);
        if (revealedKeyId.value === target.id) {
          clearRevealedKey();
        }
        feedback.value = `Revoked API key "${target.label}".`;
      } else if (target.kind === 'session') {
        await revokeSession(target.id);
        if (target.isCurrent) {
          closeDeleteModal();
          await auth.logout();
          if (router) await router.replace({ path: '/login', query: { logged_out: '1' } });
          return;
        }
        feedback.value = 'Session revoked.';
      } else {
        const res = await revokeOtherSessions();
        feedback.value = `Revoked ${res.revoked} other session(s).`;
      }
      closeDeleteModal();
      await loadTab();
    } catch (err) {
      deleteError.value = err instanceof ApiClientError ? err.message : 'Revocation failed.';
    } finally {
      deleting.value = false;
    }
  }

  watch(activeTab, () => {
    clearRevealedKey();
    void loadTab();
  });
  watch([auditCategory, auditUserId, auditPageSize], () => {
    auditPage.value = 1;
    if (activeTab.value === 'audit') void loadTab();
  });
  onMounted(() => {
    void loadTab();
  });

  return {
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
    canViewAudit,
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
  };
}

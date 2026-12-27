/**
 * Composable owning paginated security audit log state, filtering, and RBAC-gated user lookups
 * for `/settings/system?tab=audit`.
 */
import { computed, ref, watch } from 'vue';
import { listUsers, type UserResponse } from '@/api/iam';
import { listAuditLogs, type AuditLogResponse } from '@/api/security';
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

export function useAuditLogTab(isActive: () => boolean) {
  const auth = useAuthStore();
  const auditLogs = ref<AuditLogResponse[]>([]);
  const knownUsers = ref<UserResponse[]>([]);
  const loading = ref(false);
  const error = ref('');

  const auditCategory = ref<AuditCategory>('');
  const auditUserId = ref('');
  const auditPage = ref(1);
  const auditPageSize = ref<25 | 50>(25);
  const auditTotal = ref(0);
  const auditHasMore = ref(false);
  let loadSeq = 0;

  const canViewAudit = computed(() => auth.hasPermission('system.audit'));
  const canManageUsers = computed(() => auth.hasPermission('system.users'));

  async function loadAudit(): Promise<void> {
    if (!canViewAudit.value) return;
    const seq = ++loadSeq;
    loading.value = true;
    error.value = '';
    try {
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
    } catch (err) {
      if (seq !== loadSeq) return;
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load audit log.';
    } finally {
      if (seq === loadSeq) {
        loading.value = false;
      }
    }
  }

  watch([auditCategory, auditUserId, auditPageSize], () => {
    auditPage.value = 1;
    if (isActive()) void loadAudit();
  });

  return {
    auditLogs,
    knownUsers,
    loading,
    error,
    auditCategory,
    auditUserId,
    auditPage,
    auditPageSize,
    auditTotal,
    auditHasMore,
    canViewAudit,
    canManageUsers,
    loadAudit,
  };
}

/**
 * Composable owning scoped API key state, one-time reveal handling, edit modal state, and
 * revocation confirmations for `/settings/integrations` (`API Keys` tab).
 */
import { computed, onMounted, ref } from 'vue';
import { deleteApiKey, listApiKeys, type ApiKeyResponse } from '@/api/security';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

export function useApiKeysTab() {
  const auth = useAuthStore();
  const apiKeys = ref<ApiKeyResponse[]>([]);
  const loading = ref(true);
  const error = ref('');
  const feedback = ref('');

  const revealedKey = ref<string | null>(null);
  const revealedKeyId = ref<string | null>(null);
  const editingKey = ref<ApiKeyResponse | null>(null);

  const revokeTarget = ref<ApiKeyResponse | null>(null);
  const revoking = ref(false);
  const revokeError = ref<string | null>(null);
  let loadSeq = 0;

  const canViewSettings = computed(() => auth.hasPermission('system.settings'));
  const availableScopes = computed(() =>
    auth.principal ? [...auth.principal.permissions].sort() : [],
  );

  function clearRevealedKey(): void {
    revealedKey.value = null;
    revealedKeyId.value = null;
  }

  function requestRevoke(key: ApiKeyResponse): void {
    revokeError.value = null;
    revokeTarget.value = key;
  }

  function closeRevokeModal(): void {
    revokeTarget.value = null;
    revokeError.value = null;
  }

  async function loadApiKeys(): Promise<void> {
    const seq = ++loadSeq;
    loading.value = true;
    error.value = '';
    try {
      const list = await listApiKeys();
      if (seq !== loadSeq) return;
      apiKeys.value = list;
    } catch (err) {
      if (seq !== loadSeq) return;
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load API keys.';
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
    void loadApiKeys();
  }

  function onKeyUpdated(updated: ApiKeyResponse): void {
    apiKeys.value = apiKeys.value.map((k) => (String(k.id) === String(updated.id) ? updated : k));
    feedback.value = `Updated API key "${updated.name}".`;
    editingKey.value = null;
  }

  async function confirmRevoke(): Promise<void> {
    if (!revokeTarget.value) return;
    const target = revokeTarget.value;
    revoking.value = true;
    revokeError.value = null;
    error.value = '';
    feedback.value = '';
    try {
      await deleteApiKey(String(target.id));
      if (revealedKeyId.value === String(target.id)) {
        clearRevealedKey();
      }
      closeRevokeModal();
      feedback.value = `Revoked API key "${target.name}".`;
      await loadApiKeys();
    } catch (err) {
      revokeError.value = err instanceof ApiClientError ? err.message : 'Revocation failed.';
    } finally {
      revoking.value = false;
    }
  }

  onMounted(() => {
    void loadApiKeys();
  });

  return {
    apiKeys,
    loading,
    error,
    feedback,
    revealedKey,
    editingKey,
    revokeTarget,
    revoking,
    revokeError,
    canViewSettings,
    availableScopes,
    clearRevealedKey,
    requestRevoke,
    closeRevokeModal,
    loadApiKeys,
    onKeyCreated,
    onKeyUpdated,
    confirmRevoke,
  };
}

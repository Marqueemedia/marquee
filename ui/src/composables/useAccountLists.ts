/**
 * Composable for personal per-user Import Lists (`My Lists`) and shared server list
 * Show/Hide preferences inside `ProfileView.vue` / `MyListsSection.vue`.
 *
 * Reuses the unified provider descriptors, hydration, and serialization from
 * `ui/src/lib/importListProviders.ts` while scoping every API call strictly to `/api/v1/account/lists*`.
 */
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import {
  browseAccountMdbListLists,
  createAccountList,
  deleteAccountList,
  getAccountListOAuthProviders,
  listAccountLists,
  setSharedListVisibility,
  syncAccountList,
  testAccountList,
  updateAccountList,
  type SharedImportListPreferenceResponse,
} from '@/api/accountLists';
import type {
  ImportListOAuthProvidersResponse,
  ImportListProviderType,
  ImportListResponse,
  MdbListSummary,
  TraktListSummary,
} from '@/api/importLists';
import type { OAuthAuthorizedPayload } from '@/composables/useImportListOAuth';
import { errorMessage } from '@/lib/api';
import {
  PERSONAL_IMPORT_LIST_PROVIDERS,
  createDefaultProviderConfigs,
  getImportListProvider,
  hydrateProviderConfig,
  serializeProviderConfig,
} from '@/lib/importListProviders';
import { useAuthStore } from '@/stores/auth';

export function useAccountLists(emit: {
  feedback: (msg: string) => void;
  error: (msg: string) => void;
}) {
  const auth = useAuthStore();

  const loading = ref(true);
  const saving = ref(false);
  const syncingId = ref<string | null>(null);
  const togglingSharedId = ref<string | null>(null);
  const togglingDiscoverId = ref<string | null>(null);
  const testing = ref(false);
  const modalError = ref('');
  const modalFeedback = ref('');

  const personalListsEnabled = ref(false);
  const maxPersonalLists = ref(15);
  const lists = ref<ImportListResponse[]>([]);
  const sharedLists = ref<SharedImportListPreferenceResponse[]>([]);
  const oauthProviders = ref<ImportListOAuthProvidersResponse>({
    plex: true,
    trakt: false,
    tmdb: false,
    simkl: false,
    anilist: false,
    myanimelist: false,
    mdblist: false,
  });

  const modalOpen = ref(false);
  const editingId = ref<string | null>(null);
  const editingHasSavedSecret = ref(false);
  const editingSavedPlexMode = ref<'token' | 'rss' | null>(null);
  const editingSavedFeedUrl = ref<string | null>(null);
  const editingSavedAuthHeader = ref<string | null>(null);
  const showSecrets = ref(false);
  const clearSecret = ref(false);
  const oauthGrantId = ref<string | null>(null);
  const oauthUsername = ref<string | null>(null);
  const browseLoading = ref(false);
  const browseError = ref('');
  const browseItems = ref<MdbListSummary[]>([]);
  const testPreview = ref<string[] | null>(null);

  const deleteTarget = ref<ImportListResponse | null>(null);
  const deleting = ref(false);
  const deleteError = ref('');

  const form = reactive({
    provider: 'trakt' as ImportListProviderType,
    name: '',
    enabled: true,
    action: 'browse_only' as 'browse_only' | 'create_request',
    media_filter: 'all' as ImportListResponse['media_filter'],
    configs: createDefaultProviderConfigs(),
    secret_override: '',
    show_on_discover: true,
    discover_sort_order: 100,
    min_rating: '' as string,
    min_year: '' as string,
    max_items_per_sync: 50,
    sync_interval_minutes: 720,
  });

  const activeProvider = computed(() => getImportListProvider(form.provider));
  const canCreateRequests = computed(() =>
    auth.hasAnyPermission(['requests.create', 'requests.manage']),
  );
  const atListCap = computed(() => lists.value.length >= maxPersonalLists.value);

  const modalTitle = computed(() =>
    editingId.value
      ? `Edit My ${activeProvider.value.label} List`
      : `Add My ${activeProvider.value.label} List`,
  );

  watch(clearSecret, (clearing) => {
    if (clearing) form.secret_override = '';
  });

  watch(
    () => form.secret_override,
    (next) => {
      if (next.trim().length > 0 && clearSecret.value) clearSecret.value = false;
    },
  );

  let browseSeq = 0;
  let testSeq = 0;
  let unmounted = false;

  onBeforeUnmount(() => {
    unmounted = true;
    browseSeq += 1;
    testSeq += 1;
  });

  async function loadAll(): Promise<void> {
    loading.value = true;
    try {
      const overview = await listAccountLists();
      if (unmounted) return;
      personalListsEnabled.value = overview.personal_lists_enabled;
      maxPersonalLists.value = overview.max_personal_lists;
      lists.value = overview.lists;
      sharedLists.value = overview.shared_lists;

      if (overview.personal_lists_enabled) {
        const caps = await getAccountListOAuthProviders().catch(() => ({
          plex: true,
          trakt: false,
          tmdb: false,
          simkl: false,
          anilist: false,
          myanimelist: false,
          mdblist: false,
        }));
        if (!unmounted) oauthProviders.value = caps;
      }
    } catch (err) {
      if (!unmounted) emit.error(errorMessage(err, 'Failed to load your lists.'));
    } finally {
      if (!unmounted) loading.value = false;
    }
  }

  function resetForm(): void {
    editingId.value = null;
    editingHasSavedSecret.value = false;
    editingSavedPlexMode.value = null;
    editingSavedFeedUrl.value = null;
    editingSavedAuthHeader.value = null;
    showSecrets.value = false;
    clearSecret.value = false;
    oauthGrantId.value = null;
    oauthUsername.value = null;
    form.provider = 'trakt';
    form.name = '';
    form.enabled = true;
    form.action = 'browse_only';
    form.media_filter = 'all';
    form.configs = createDefaultProviderConfigs();
    form.secret_override = '';
    form.show_on_discover = true;
    form.discover_sort_order = 100;
    form.min_rating = '';
    form.min_year = '';
    form.max_items_per_sync = 50;
    form.sync_interval_minutes = 720;
    testPreview.value = null;
    modalError.value = '';
    modalFeedback.value = '';
    browseError.value = '';
    browseItems.value = [];
    browseLoading.value = false;
    testing.value = false;
    browseSeq += 1;
    testSeq += 1;
  }

  function openCreate(): void {
    resetForm();
    modalOpen.value = true;
  }

  function openEdit(item: ImportListResponse): void {
    resetForm();
    editingId.value = item.id;
    editingHasSavedSecret.value = item.has_secret_override;
    form.provider = item.provider;
    form.name = item.name;
    form.enabled = item.enabled;
    form.action = item.action === 'create_request' ? 'create_request' : 'browse_only';
    form.media_filter = item.media_filter;
    hydrateProviderConfig(
      item.provider,
      (item.config ?? {}) as Record<string, unknown>,
      form.configs,
    );
    editingSavedPlexMode.value = item.provider === 'plex' ? form.configs.plex.mode : null;
    if (item.provider === 'custom_json' || item.provider === 'custom_rss') {
      editingSavedFeedUrl.value = form.configs[item.provider].url || null;
      editingSavedAuthHeader.value = form.configs[item.provider].auth_header_name || null;
    }
    form.show_on_discover = item.show_on_discover;
    form.discover_sort_order = item.discover_sort_order;
    form.min_rating = item.min_rating != null ? String(item.min_rating) : '';
    form.min_year = item.min_year != null ? String(item.min_year) : '';
    form.max_items_per_sync = item.max_items_per_sync;
    form.sync_interval_minutes = item.sync_interval_minutes;
    modalOpen.value = true;
  }

  function closeModal(): void {
    modalOpen.value = false;
    showSecrets.value = false;
    form.secret_override = '';
    clearSecret.value = false;
    testPreview.value = null;
    modalError.value = '';
    modalFeedback.value = '';
    browseLoading.value = false;
    testing.value = false;
    browseSeq += 1;
    testSeq += 1;
  }

  function selectProvider(provider: ImportListProviderType): void {
    if (form.provider === provider) return;
    form.provider = provider;
    form.secret_override = '';
    showSecrets.value = false;
    clearSecret.value = false;
    oauthGrantId.value = null;
    oauthUsername.value = null;
    testPreview.value = null;
    modalError.value = '';
    modalFeedback.value = '';
    browseError.value = '';
    browseItems.value = [];
    browseLoading.value = false;
    testing.value = false;
    browseSeq += 1;
    testSeq += 1;
  }

  function markEditingSecretPersisted(): void {
    editingHasSavedSecret.value = true;
    oauthGrantId.value = null;
    if (editingId.value) {
      const match = lists.value.find((row) => row.id === editingId.value);
      if (match) match.has_secret_override = true;
    }
  }

  function handleProviderOAuthAuthorized(payload: OAuthAuthorizedPayload): void {
    modalError.value = '';
    clearSecret.value = false;
    form.secret_override = '';
    oauthUsername.value = payload.username;
    if (payload.persisted) {
      markEditingSecretPersisted();
      modalFeedback.value = `${activeProvider.value.label} account connected and saved.`;
    } else {
      oauthGrantId.value = payload.grantId;
      modalFeedback.value = `${activeProvider.value.label} account connected. Click Save to finish.`;
    }
  }

  async function loadBrowse(scope: 'user' | 'top'): Promise<void> {
    const seq = ++browseSeq;
    browseLoading.value = true;
    browseError.value = '';
    try {
      const items = await browseAccountMdbListLists(scope, {
        grantId: oauthGrantId.value,
        savedListId: editingId.value,
        secretOverride: form.secret_override.trim() || null,
      });
      if (unmounted || seq !== browseSeq) return;
      browseItems.value = items;
    } catch (err) {
      if (unmounted || seq !== browseSeq) return;
      browseItems.value = [];
      browseError.value = errorMessage(
        err,
        'Could not load MDBList lists. Connect via OAuth or enter your MDBList API key.',
      );
    } finally {
      if (!unmounted && seq === browseSeq) browseLoading.value = false;
    }
  }

  function pickMdbList(summary: MdbListSummary): void {
    if (!form.name.trim()) form.name = summary.name;
    form.configs.mdblist.list_id = summary.id;
    form.configs.mdblist.url = summary.url ?? String(summary.id);
  }

  function pickTraktList(summary: TraktListSummary): void {
    if (!form.name.trim()) form.name = summary.name;
    form.configs.trakt.username = '';
    form.configs.trakt.list_slug = '';
    form.configs.trakt.url = summary.url;
  }

  function buildSecretFields() {
    const desc = activeProvider.value;
    if (!desc.supportsSecretOverride) {
      return {
        secret_override: undefined,
        clear_secret: undefined,
        oauth_grant_id: undefined,
      };
    }
    const wantsClear = editingHasSavedSecret.value && clearSecret.value;
    return {
      secret_override: wantsClear ? undefined : form.secret_override.trim() || undefined,
      clear_secret: wantsClear ? true : undefined,
      oauth_grant_id: desc.supportsOAuth ? oauthGrantId.value || undefined : undefined,
    };
  }

  async function handleTest(): Promise<void> {
    const seq = ++testSeq;
    testing.value = true;
    modalError.value = '';
    modalFeedback.value = '';
    testPreview.value = null;
    try {
      const secrets = buildSecretFields();
      const res = await testAccountList({
        provider: form.provider,
        config: serializeProviderConfig(form.provider, form.configs),
        secret_override: secrets.secret_override,
        clear_secret: secrets.clear_secret,
        oauth_grant_id: secrets.oauth_grant_id,
        saved_list_id: editingId.value ?? undefined,
      });
      if (unmounted || seq !== testSeq) return;
      testPreview.value = res.sample_titles;
      modalFeedback.value = `List reachable (${res.fetched_count} sample items fetched).`;
    } catch (err) {
      if (unmounted || seq !== testSeq) return;
      modalError.value = errorMessage(err, 'List test failed.');
    } finally {
      if (!unmounted && seq === testSeq) testing.value = false;
    }
  }

  async function handleSave(): Promise<void> {
    testSeq += 1;
    testing.value = false;
    saving.value = true;
    modalError.value = '';
    modalFeedback.value = '';
    try {
      const parsedSortOrder = Number(form.discover_sort_order);
      const secrets = buildSecretFields();
      const base = {
        name: form.name.trim(),
        enabled: form.enabled,
        action: form.action,
        media_filter: form.media_filter,
        config: serializeProviderConfig(form.provider, form.configs),
        secret_override: secrets.secret_override,
        oauth_grant_id: secrets.oauth_grant_id,
        show_on_discover: form.show_on_discover,
        discover_sort_order: Number.isFinite(parsedSortOrder) ? parsedSortOrder : 100,
        min_rating: form.min_rating.trim() ? Number(form.min_rating) : null,
        min_year: form.min_year.trim() ? Number(form.min_year) : null,
        max_items_per_sync: Math.min(100, Math.max(1, Number(form.max_items_per_sync) || 50)),
        sync_interval_minutes: Math.max(60, Number(form.sync_interval_minutes) || 720),
      };
      if (editingId.value) {
        await updateAccountList(editingId.value, { ...base, clear_secret: secrets.clear_secret });
        emit.feedback('Personal list updated.');
      } else {
        await createAccountList({ ...base, provider: form.provider });
        emit.feedback('Personal list created.');
      }
      closeModal();
      await loadAll();
    } catch (err) {
      modalError.value = errorMessage(err, 'Failed to save personal list.');
    } finally {
      saving.value = false;
    }
  }

  async function togglePersonalDiscover(item: ImportListResponse): Promise<void> {
    togglingDiscoverId.value = item.id;
    try {
      await updateAccountList(item.id, {
        name: item.name,
        enabled: item.enabled,
        action: item.action === 'create_request' ? 'create_request' : 'browse_only',
        media_filter: item.media_filter,
        config: item.config,
        show_on_discover: !item.show_on_discover,
        discover_sort_order: item.discover_sort_order,
        min_rating: item.min_rating ?? null,
        min_year: item.min_year ?? null,
        max_items_per_sync: Math.min(100, item.max_items_per_sync),
        sync_interval_minutes: Math.max(60, item.sync_interval_minutes),
      });
      await loadAll();
    } catch (err) {
      emit.error(errorMessage(err, 'Failed to update list visibility.'));
    } finally {
      togglingDiscoverId.value = null;
    }
  }

  async function toggleSharedVisibility(item: SharedImportListPreferenceResponse): Promise<void> {
    togglingSharedId.value = item.id;
    try {
      const nextHidden = !item.hidden;
      await setSharedListVisibility(item.id, nextHidden);
      item.hidden = nextHidden;
      emit.feedback(nextHidden ? `Hidden '${item.name}' from your Discover page.` : `Showing '${item.name}' on your Discover page.`);
    } catch (err) {
      emit.error(errorMessage(err, 'Failed to update shared list visibility.'));
    } finally {
      togglingSharedId.value = null;
    }
  }

  async function handleSyncOne(item: ImportListResponse): Promise<void> {
    syncingId.value = item.id;
    try {
      await syncAccountList(item.id);
      emit.feedback(`Sync queued for '${item.name}'.`);
    } catch (err) {
      emit.error(errorMessage(err, 'Failed to queue sync.'));
    } finally {
      syncingId.value = null;
    }
  }

  function requestDelete(item: ImportListResponse): void {
    deleteError.value = '';
    deleteTarget.value = item;
  }

  async function confirmDelete(): Promise<void> {
    if (!deleteTarget.value) return;
    deleting.value = true;
    deleteError.value = '';
    try {
      await deleteAccountList(deleteTarget.value.id);
      emit.feedback(`Deleted '${deleteTarget.value.name}'.`);
      deleteTarget.value = null;
      await loadAll();
    } catch (err) {
      deleteError.value = errorMessage(err, 'Failed to delete personal list.');
    } finally {
      deleting.value = false;
    }
  }

  function actionLabel(action: ImportListResponse['action']): string {
    if (action === 'create_request') return 'Auto-Request';
    return 'Browse Only';
  }

  function providerBadge(provider: ImportListProviderType): string {
    return getImportListProvider(provider).badge;
  }

  return {
    providers: PERSONAL_IMPORT_LIST_PROVIDERS,
    activeProvider,
    loading,
    saving,
    syncingId,
    togglingSharedId,
    togglingDiscoverId,
    testing,
    modalError,
    modalFeedback,
    personalListsEnabled,
    maxPersonalLists,
    lists,
    sharedLists,
    oauthProviders,
    modalOpen,
    editingId,
    editingHasSavedSecret,
    editingSavedPlexMode,
    editingSavedFeedUrl,
    editingSavedAuthHeader,
    showSecrets,
    clearSecret,
    oauthGrantId,
    oauthUsername,
    browseLoading,
    browseError,
    browseItems,
    testPreview,
    deleteTarget,
    deleting,
    deleteError,
    form,
    canCreateRequests,
    atListCap,
    modalTitle,
    loadAll,
    openCreate,
    openEdit,
    closeModal,
    selectProvider,
    markEditingSecretPersisted,
    handleProviderOAuthAuthorized,
    loadBrowse,
    pickMdbList,
    pickTraktList,
    handleTest,
    handleSave,
    togglePersonalDiscover,
    toggleSharedVisibility,
    handleSyncOne,
    requestDelete,
    confirmDelete,
    actionLabel,
    providerBadge,
  };
}

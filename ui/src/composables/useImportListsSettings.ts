/**
 * Composable for Import Lists settings state, CRUD, test/browse workflows, and modal form logic.
 *
 * Delegates provider metadata, hydration, and strict active-provider serialization to
 * `ui/src/lib/importListProviders.ts` while preserving advanced API fields (`root_folder_id`,
 * `request_user_id`, `tag_ids`) across edits.
 */
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import { listUsers, type UserResponse } from '@/api/iam';
import {
  applyImportListMultiUserSharing,
  browseMdbListLists,
  createImportList,
  deleteImportList,
  getImportListMultiUserStatus,
  getImportListOAuthProviders,
  listImportLists,
  syncAllImportLists,
  syncImportList,
  testImportList,
  updateImportList,
  type ImportListOAuthProvidersResponse,
  type ImportListProviderType,
  type ImportListResponse,
  type MdbListSummary,
  type MultiUserImportListStatusResponse,
  type MultiUserSharingMode,
  type TraktListSummary,
} from '@/api/importLists';
import type { OAuthAuthorizedPayload } from '@/composables/useImportListOAuth';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { errorMessage } from '@/lib/api';
import {
  IMPORT_LIST_PROVIDERS,
  createDefaultProviderConfigs,
  getImportListProvider,
  hydrateProviderConfig,
  serializeProviderConfig,
} from '@/lib/importListProviders';
import { useAuthStore } from '@/stores/auth';

export function useImportListsSettings() {
  const auth = useAuthStore();

  const loading = ref(true);
  const saving = ref(false);
  const syncingAll = ref(false);
  const syncingId = ref<string | null>(null);
  const testing = ref(false);
  const error = ref('');
  const modalError = ref('');
  const modalFeedback = ref('');
  const feedback = ref('');

  const lists = ref<ImportListResponse[]>([]);
  const libraries = ref<LibraryResponse[]>([]);
  const profiles = ref<QualityProfileResponse[]>([]);
  const users = ref<UserResponse[]>([]);
  const multiUserStatus = ref<MultiUserImportListStatusResponse>({
    show_banner: false,
    total_active_users: 1,
    non_admin_active_users: 0,
    max_personal_lists_per_user: 15,
  });
  const applyingSharingMode = ref(false);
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
    provider: 'mdblist' as ImportListProviderType,
    name: '',
    enabled: true,
    action: 'browse_only' as ImportListResponse['action'],
    media_filter: 'all' as ImportListResponse['media_filter'],
    configs: createDefaultProviderConfigs(),
    secret_override: '',
    show_on_discover: true,
    discover_sort_order: 100,
    shared_with_users: false,
    target_library_id: '' as string,
    quality_profile_id: '' as string,
    root_folder_id: null as string | null,
    request_user_id: '' as string,
    tag_ids: [] as string[],
    monitored: true,
    search_on_add: false,
    min_rating: '' as string,
    min_year: '' as string,
    max_items_per_sync: 50,
    sync_interval_minutes: 720,
    sync_level: 'disabled' as ImportListResponse['sync_level'],
  });

  const activeProvider = computed(() => getImportListProvider(form.provider));

  const providerFixedMediaType = computed<'movie' | 'anime' | null>(() => {
    if (form.provider === 'letterboxd') return 'movie';
    if (form.provider === 'anilist' || form.provider === 'myanimelist') return 'anime';
    return null;
  });

  const effectiveMediaScope = computed<'any' | 'movie' | 'series' | 'anime'>(() => {
    if (providerFixedMediaType.value) return providerFixedMediaType.value;
    return form.media_filter === 'all' ? 'any' : form.media_filter;
  });

  const compatibleLibraries = computed(() => {
    const scope = effectiveMediaScope.value;
    if (scope === 'any') return libraries.value;
    return libraries.value.filter(
      (lib) => lib.media_type === scope || String(lib.id) === String(form.target_library_id),
    );
  });

  const compatibleProfiles = computed(() => {
    const selectedLib = form.target_library_id
      ? libraries.value.find((l) => String(l.id) === String(form.target_library_id))
      : null;
    const scope = selectedLib?.media_type ?? effectiveMediaScope.value;
    if (scope === 'any') return profiles.value;
    return profiles.value.filter(
      (p) =>
        p.media_type === 'any' ||
        p.media_type === scope ||
        String(p.id) === String(form.quality_profile_id),
    );
  });

  let hydratingEdit = false;

  const modalTitle = computed(() =>
    editingId.value
      ? `Edit ${activeProvider.value.label} Import List`
      : `Add ${activeProvider.value.label} Import List`,
  );

  const canListUsers = computed(() => auth.hasPermission('system.users'));

  interface RequestUserOption {
    id: string;
    label: string;
  }

  const requestUserOptions = computed<RequestUserOption[]>(() => {
    const options: RequestUserOption[] = [];
    const seen = new Set<string>();

    for (const u of users.value) {
      if (u.disabled && u.id !== form.request_user_id) continue;
      seen.add(u.id);
      const suffix = u.disabled
        ? ' (Disabled)'
        : u.id === auth.principal?.user_id
          ? ' (You)'
          : '';
      options.push({ id: u.id, label: `${u.username}${suffix}` });
    }

    if (auth.principal && !seen.has(auth.principal.user_id)) {
      seen.add(auth.principal.user_id);
      options.unshift({
        id: auth.principal.user_id,
        label: `${auth.principal.username} (You)`,
      });
    }

    if (form.request_user_id && !seen.has(form.request_user_id)) {
      options.push({
        id: form.request_user_id,
        label: `Current user (${form.request_user_id.slice(0, 8)}…)`,
      });
    }

    return options;
  });

  watch(
    () => form.action,
    (nextAction) => {
      if (nextAction === 'create_request' && !form.request_user_id) {
        form.request_user_id = auth.principal?.user_id ?? requestUserOptions.value[0]?.id ?? '';
      }
    },
  );

  watch(
    () => [form.provider, form.media_filter, form.target_library_id] as const,
    () => {
      if (!modalOpen.value || hydratingEdit) return;
      const scope = effectiveMediaScope.value;
      if (form.target_library_id && scope !== 'any') {
        const lib = libraries.value.find((l) => String(l.id) === String(form.target_library_id));
        if (lib && lib.media_type && lib.media_type !== scope) {
          form.target_library_id = '';
          form.root_folder_id = null;
        }
      }
      if (form.quality_profile_id) {
        const selectedLib = form.target_library_id
          ? libraries.value.find((l) => String(l.id) === String(form.target_library_id))
          : null;
        const profScope = selectedLib?.media_type ?? scope;
        if (profScope !== 'any') {
          const prof = profiles.value.find((p) => String(p.id) === String(form.quality_profile_id));
          if (prof && prof.media_type && prof.media_type !== 'any' && prof.media_type !== profScope) {
            form.quality_profile_id = '';
          }
        }
      }
    },
    { flush: 'sync' },
  );

  watch(clearSecret, (clearing) => {
    if (clearing) {
      form.secret_override = '';
    }
  });

  watch(
    () => form.secret_override,
    (nextSecret) => {
      if (nextSecret.trim().length > 0 && clearSecret.value) {
        clearSecret.value = false;
      }
    },
  );

  async function loadAll(): Promise<void> {
    loading.value = true;
    error.value = '';
    try {
      const [listData, libData, profData, userData, oauthCaps, muStatus] = await Promise.all([
        listImportLists(),
        listLibraries().catch(() => [] as LibraryResponse[]),
        listQualityProfiles().catch(() => [] as QualityProfileResponse[]),
        canListUsers.value ? listUsers().catch(() => [] as UserResponse[]) : Promise.resolve([]),
        getImportListOAuthProviders().catch(() => ({
          plex: true,
          trakt: false,
          tmdb: false,
          simkl: false,
          anilist: false,
          myanimelist: false,
          mdblist: false,
        })),
        getImportListMultiUserStatus().catch(() => ({
          show_banner: false,
          total_active_users: 1,
          non_admin_active_users: 0,
          max_personal_lists_per_user: 15,
        })),
      ]);
      lists.value = listData;
      libraries.value = libData;
      profiles.value = profData;
      users.value = userData;
      oauthProviders.value = oauthCaps;
      multiUserStatus.value = muStatus;
    } catch (err) {
      error.value = errorMessage(err, 'Failed to load import lists.');
    } finally {
      loading.value = false;
    }
  }

  async function applySharingMode(mode: MultiUserSharingMode): Promise<void> {
    applyingSharingMode.value = true;
    error.value = '';
    feedback.value = '';
    try {
      multiUserStatus.value = await applyImportListMultiUserSharing(mode);
      if (mode === 'share_all') {
        feedback.value = 'All global Import Lists are now shared with users.';
      } else if (mode === 'admin_only') {
        feedback.value = 'All global Import Lists are kept private (Admin only).';
      } else if (mode === 'per_list') {
        feedback.value = 'Use Edit on each list to toggle Shared with all users individually.';
      }
      await loadAll();
    } catch (err) {
      error.value = errorMessage(err, 'Failed to update multi-user sharing preference.');
    } finally {
      applyingSharingMode.value = false;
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
    form.provider = 'mdblist';
    form.name = '';
    form.enabled = true;
    form.action = 'browse_only';
    form.media_filter = 'all';
    form.configs = createDefaultProviderConfigs();
    form.secret_override = '';
    form.show_on_discover = true;
    form.discover_sort_order = 100;
    form.shared_with_users = false;
    form.target_library_id = '';
    form.quality_profile_id = '';
    form.root_folder_id = null;
    form.request_user_id = '';
    form.tag_ids = [];
    form.monitored = true;
    form.search_on_add = false;
    form.min_rating = '';
    form.min_year = '';
    form.max_items_per_sync = 50;
    form.sync_interval_minutes = 720;
    form.sync_level = 'disabled';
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
    if (provider === 'letterboxd') {
      form.media_filter = 'movie';
    } else if (provider === 'anilist' || provider === 'myanimelist') {
      form.media_filter = 'anime';
    } else if (form.media_filter === 'movie' || form.media_filter === 'anime') {
      // Keep user's explicit choice unless leaving a single-media provider with no edits.
    }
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

  function openCreate(): void {
    resetForm();
    modalOpen.value = true;
  }

  function openEdit(item: ImportListResponse): void {
    hydratingEdit = true;
    try {
      resetForm();
      editingId.value = item.id;
      editingHasSavedSecret.value = item.has_secret_override;
      form.provider = item.provider;
      form.name = item.name;
      form.enabled = item.enabled;
      form.action = item.action;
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
    form.shared_with_users = item.shared_with_users;
    form.target_library_id = item.target_library_id ?? '';
    form.quality_profile_id = item.quality_profile_id ?? '';
    form.root_folder_id = item.root_folder_id ?? null;
    form.request_user_id = item.request_user_id ?? '';
    form.tag_ids = Array.isArray(item.tag_ids) ? [...item.tag_ids] : [];
    form.monitored = item.monitored;
    form.search_on_add = item.search_on_add;
    form.min_rating = item.min_rating != null ? String(item.min_rating) : '';
    form.min_year = item.min_year != null ? String(item.min_year) : '';
      form.max_items_per_sync = item.max_items_per_sync;
      form.sync_interval_minutes = item.sync_interval_minutes;
      form.sync_level = item.sync_level ?? 'disabled';
      modalOpen.value = true;
    } finally {
      hydratingEdit = false;
    }
  }

  function markEditingSecretPersisted(): void {
    editingHasSavedSecret.value = true;
    oauthGrantId.value = null;
    if (editingId.value) {
      const match = lists.value.find((row) => row.id === editingId.value);
      if (match) {
        match.has_secret_override = true;
      }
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

  let browseSeq = 0;
  let testSeq = 0;
  let unmounted = false;

  onBeforeUnmount(() => {
    unmounted = true;
    browseSeq += 1;
    testSeq += 1;
  });

  async function loadBrowse(scope: 'user' | 'top'): Promise<void> {
    const seq = ++browseSeq;
    browseLoading.value = true;
    browseError.value = '';
    try {
      const items = await browseMdbListLists(scope, {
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
        'Could not load MDBList lists. Connect MDBList via OAuth or enter an MDBList API key.',
      );
    } finally {
      if (!unmounted && seq === browseSeq) {
        browseLoading.value = false;
      }
    }
  }

  function pickMdbList(summary: MdbListSummary): void {
    if (!form.name.trim()) {
      form.name = summary.name;
    }
    form.configs.mdblist.list_id = summary.id;
    form.configs.mdblist.url = summary.url ?? String(summary.id);
  }

  function pickTraktList(summary: TraktListSummary): void {
    if (!form.name.trim()) {
      form.name = summary.name;
    }
    form.configs.trakt.username = '';
    form.configs.trakt.list_slug = '';
    form.configs.trakt.url = summary.url;
  }

  function buildSecretFields(): {
    secret_override: string | undefined;
    clear_secret: boolean | undefined;
    oauth_grant_id: string | undefined;
  } {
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
      const res = await testImportList({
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
      modalError.value = errorMessage(err, 'Import list test failed.');
    } finally {
      if (!unmounted && seq === testSeq) {
        testing.value = false;
      }
    }
  }

  async function handleSave(): Promise<void> {
    testSeq += 1;
    testing.value = false;
    saving.value = true;
    modalError.value = '';
    modalFeedback.value = '';
    feedback.value = '';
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
        shared_with_users: form.shared_with_users,
        target_library_id: form.target_library_id || null,
        quality_profile_id: form.quality_profile_id || null,
        root_folder_id: form.root_folder_id || null,
        monitored: form.monitored,
        search_on_add: form.search_on_add,
        min_rating: form.min_rating.trim() ? Number(form.min_rating) : null,
        min_year: form.min_year.trim() ? Number(form.min_year) : null,
        max_items_per_sync: Number(form.max_items_per_sync) || 50,
        sync_interval_minutes: Number(form.sync_interval_minutes) || 720,
        sync_level: form.action === 'add_to_library' ? form.sync_level : 'disabled',
        request_user_id:
          form.action === 'create_request'
            ? form.request_user_id || auth.principal?.user_id || null
            : null,
        tag_ids: [...form.tag_ids],
      };
      if (editingId.value) {
        await updateImportList(editingId.value, {
          ...base,
          clear_secret: secrets.clear_secret,
        });
        feedback.value = 'Import list updated.';
      } else {
        await createImportList({ ...base, provider: form.provider });
        feedback.value = 'Import list created.';
      }
      closeModal();
      await loadAll();
    } catch (err) {
      modalError.value = errorMessage(err, 'Failed to save import list.');
    } finally {
      saving.value = false;
    }
  }

  function requestDelete(item: ImportListResponse): void {
    deleteError.value = '';
    deleteTarget.value = item;
  }

  async function confirmDelete(): Promise<void> {
    const target = deleteTarget.value;
    if (!target) return;
    deleting.value = true;
    deleteError.value = '';
    error.value = '';
    try {
      await deleteImportList(target.id);
      deleteTarget.value = null;
      feedback.value = `Deleted import list "${target.name}".`;
      await loadAll();
    } catch (err) {
      deleteError.value = errorMessage(err, 'Failed to delete import list.');
    } finally {
      deleting.value = false;
    }
  }

  async function handleSyncOne(item: ImportListResponse): Promise<void> {
    syncingId.value = item.id;
    error.value = '';
    try {
      const res = await syncImportList(item.id);
      feedback.value = `Sync queued for "${item.name}" (job #${res.job_id}).`;
    } catch (err) {
      error.value = errorMessage(err, 'Failed to queue import list sync.');
    } finally {
      syncingId.value = null;
    }
  }

  async function handleSyncAll(): Promise<void> {
    syncingAll.value = true;
    error.value = '';
    try {
      const res = await syncAllImportLists();
      feedback.value = `Import list sweep queued (job #${res.job_id}).`;
    } catch (err) {
      error.value = errorMessage(err, 'Failed to queue import list sweep.');
    } finally {
      syncingAll.value = false;
    }
  }

  function actionLabel(action: ImportListResponse['action']): string {
    if (action === 'add_to_library') return 'Add to Library';
    if (action === 'create_request') return 'Create Request';
    return 'Browse Only';
  }

  function providerBadge(provider: ImportListProviderType): string {
    return getImportListProvider(provider).badge;
  }

  onMounted(() => void loadAll());

  return {
    providers: IMPORT_LIST_PROVIDERS,
    activeProvider,
    loading,
    saving,
    syncingAll,
    syncingId,
    testing,
    error,
    modalError,
    modalFeedback,
    feedback,
    lists,
    libraries,
    profiles,
    compatibleLibraries,
    compatibleProfiles,
    providerFixedMediaType,
    multiUserStatus,
    applyingSharingMode,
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
    modalTitle,
    requestUserOptions,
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
    requestDelete,
    confirmDelete,
    handleSyncOne,
    handleSyncAll,
    applySharingMode,
    actionLabel,
    providerBadge,
  };
}

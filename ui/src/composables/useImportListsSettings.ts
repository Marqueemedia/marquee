/**
 * Composable for Import Lists settings state, CRUD, test/browse workflows, and modal form logic.
 *
 * Extracted from `ImportListsSettingsView.vue` so the view stays focused on layout orchestration
 * while preserving advanced API fields (`root_folder_id`, `request_user_id`, `tag_ids`) across edits.
 */
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import type { TraktFormState } from '@/components/settings/TraktImportListFields.vue';
import { listUsers, type UserResponse } from '@/api/iam';
import {
  browseMdbListLists,
  createImportList,
  deleteImportList,
  listImportLists,
  syncAllImportLists,
  syncImportList,
  testImportList,
  updateImportList,
  type ImportListResponse,
  type MdbListSummary,
  type TraktListSummary,
} from '@/api/importLists';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { errorMessage } from '@/lib/api';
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
  const feedback = ref('');

  const lists = ref<ImportListResponse[]>([]);
  const libraries = ref<LibraryResponse[]>([]);
  const profiles = ref<QualityProfileResponse[]>([]);
  const users = ref<UserResponse[]>([]);

  const modalOpen = ref(false);
  const editingId = ref<string | null>(null);
  const editingHasSavedSecret = ref(false);
  const traktOAuthGrantId = ref<string | null>(null);
  const traktOAuthUsername = ref<string | null>(null);
  const browseScope = ref<'user' | 'top'>('user');
  const browseLoading = ref(false);
  const browseError = ref('');
  const browseItems = ref<MdbListSummary[]>([]);
  const testPreview = ref<string[] | null>(null);

  const deleteTarget = ref<ImportListResponse | null>(null);
  const deleting = ref(false);
  const deleteError = ref('');

  const form = reactive({
    provider: 'mdblist' as 'mdblist' | 'trakt',
    name: '',
    enabled: true,
    action: 'browse_only' as 'browse_only' | 'add_to_library' | 'create_request',
    media_filter: 'all' as 'all' | 'movie' | 'series' | 'anime',
    mdblist_url: '',
    mdblist_list_id: null as number | null,
    mdblist_limit: 200,
    trakt: {
      list_kind: 'chart',
      chart: 'trending',
      period: 'weekly',
      user_feed: 'watchlist',
      media_scope: 'all',
      username: '',
      list_slug: '',
      url: '',
      genres: '',
      years: '',
      rating: '',
      languages: '',
      certifications: '',
      limit: 100,
    } as TraktFormState,
    secret_override: '',
    show_on_discover: true,
    discover_sort_order: 100,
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
  });

  const modalTitle = computed(() =>
    editingId.value
      ? `Edit ${form.provider === 'trakt' ? 'Trakt' : 'MDBList'} Import List`
      : form.provider === 'trakt'
        ? 'Add Trakt Import List'
        : 'Add MDBList Import List',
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

  async function loadAll(): Promise<void> {
    loading.value = true;
    error.value = '';
    try {
      const [listData, libData, profData, userData] = await Promise.all([
        listImportLists(),
        listLibraries().catch(() => [] as LibraryResponse[]),
        listQualityProfiles().catch(() => [] as QualityProfileResponse[]),
        canListUsers.value ? listUsers().catch(() => [] as UserResponse[]) : Promise.resolve([]),
      ]);
      lists.value = listData;
      libraries.value = libData;
      profiles.value = profData;
      users.value = userData;
    } catch (err) {
      error.value = errorMessage(err, 'Failed to load import lists.');
    } finally {
      loading.value = false;
    }
  }

  function resetForm(): void {
    editingId.value = null;
    editingHasSavedSecret.value = false;
    traktOAuthGrantId.value = null;
    traktOAuthUsername.value = null;
    form.provider = 'mdblist';
    form.name = '';
    form.enabled = true;
    form.action = 'browse_only';
    form.media_filter = 'all';
    form.mdblist_url = '';
    form.mdblist_list_id = null;
    form.mdblist_limit = 200;
    form.trakt.list_kind = 'chart';
    form.trakt.chart = 'trending';
    form.trakt.period = 'weekly';
    form.trakt.user_feed = 'watchlist';
    form.trakt.media_scope = 'all';
    form.trakt.username = '';
    form.trakt.list_slug = '';
    form.trakt.url = '';
    form.trakt.genres = '';
    form.trakt.years = '';
    form.trakt.rating = '';
    form.trakt.languages = '';
    form.trakt.certifications = '';
    form.trakt.limit = 100;
    form.secret_override = '';
    form.show_on_discover = true;
    form.discover_sort_order = 100;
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
    testPreview.value = null;
    modalError.value = '';
    browseError.value = '';
    browseItems.value = [];
  }

  function closeModal(): void {
    modalOpen.value = false;
    modalError.value = '';
  }

  function selectProvider(provider: 'mdblist' | 'trakt'): void {
    if (form.provider === provider) return;
    form.provider = provider;
    testPreview.value = null;
    modalError.value = '';
    browseError.value = '';
    browseItems.value = [];
    browseSeq += 1;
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
    form.action = item.action;
    form.media_filter = item.media_filter;
    const cfg = (item.config ?? {}) as Record<string, unknown>;
    if (item.provider === 'trakt') {
      const lk = typeof cfg.list_kind === 'string' ? cfg.list_kind : 'chart';
      form.trakt.list_kind = lk === 'custom_list' || lk === 'user' ? lk : 'chart';
      if (typeof cfg.chart === 'string') form.trakt.chart = cfg.chart as TraktFormState['chart'];
      if (typeof cfg.period === 'string') form.trakt.period = cfg.period as TraktFormState['period'];
      if (typeof cfg.user_feed === 'string') {
        form.trakt.user_feed = cfg.user_feed as TraktFormState['user_feed'];
      }
      if (typeof cfg.media_scope === 'string') {
        form.trakt.media_scope = cfg.media_scope as TraktFormState['media_scope'];
      }
      const cfgUrl = typeof cfg.url === 'string' ? cfg.url.trim() : '';
      const cfgUser = typeof cfg.username === 'string' ? cfg.username.trim() : '';
      const cfgSlug = typeof cfg.list_slug === 'string' ? cfg.list_slug.trim() : '';
      form.trakt.username = cfgUser;
      form.trakt.list_slug = cfgSlug;
      form.trakt.url = cfgUrl
        ? cfgUrl
        : cfgUser && cfgSlug
          ? `https://trakt.tv/users/${cfgUser}/lists/${cfgSlug}`
          : '';
      form.trakt.genres = typeof cfg.genres === 'string' ? cfg.genres : '';
      form.trakt.years = typeof cfg.years === 'string' ? cfg.years : '';
      form.trakt.rating = typeof cfg.rating === 'string' ? cfg.rating : '';
      form.trakt.languages = typeof cfg.languages === 'string' ? cfg.languages : '';
      form.trakt.certifications = typeof cfg.certifications === 'string' ? cfg.certifications : '';
      form.trakt.limit = typeof cfg.limit === 'number' ? cfg.limit : 100;
    } else {
      form.mdblist_list_id = typeof cfg.list_id === 'number' ? cfg.list_id : null;
      const cfgUrl = typeof cfg.url === 'string' ? cfg.url.trim() : '';
      const cfgUser = typeof cfg.username === 'string' ? cfg.username.trim() : '';
      const cfgSlug = typeof cfg.slug === 'string' ? cfg.slug.trim() : '';
      form.mdblist_url = cfgUrl
        ? cfgUrl
        : cfgUser && cfgSlug
          ? `https://mdblist.com/lists/${cfgUser}/${cfgSlug}`
          : form.mdblist_list_id
            ? String(form.mdblist_list_id)
            : '';
      form.mdblist_limit = typeof cfg.limit === 'number' ? cfg.limit : 200;
    }
    form.show_on_discover = item.show_on_discover;
    form.discover_sort_order = item.discover_sort_order;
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
    modalOpen.value = true;
  }

  let browseSeq = 0;
  let unmounted = false;

  onBeforeUnmount(() => {
    unmounted = true;
    browseSeq += 1;
  });

  async function loadBrowse(scope: 'user' | 'top'): Promise<void> {
    const seq = ++browseSeq;
    browseScope.value = scope;
    browseLoading.value = true;
    browseError.value = '';
    try {
      const items = await browseMdbListLists(scope);
      if (unmounted || seq !== browseSeq) return;
      browseItems.value = items;
    } catch (err) {
      if (unmounted || seq !== browseSeq) return;
      browseItems.value = [];
      browseError.value = errorMessage(
        err,
        'Could not load MDBList lists. Make sure your MDBList API key is saved in Settings → Metadata.',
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
    form.mdblist_list_id = summary.id;
    form.mdblist_url = summary.url ?? String(summary.id);
  }

  function pickTraktList(summary: TraktListSummary): void {
    if (!form.name.trim()) {
      form.name = summary.name;
    }
    form.trakt.username = summary.username;
    form.trakt.list_slug = summary.slug;
    form.trakt.url = summary.url;
  }

  function buildConfigJson(): Record<string, unknown> {
    if (form.provider === 'trakt') {
      const t = form.trakt;
      const cfg: Record<string, unknown> = {
        list_kind: t.list_kind,
        media_scope: t.media_scope,
        limit: Number(t.limit) || 100,
      };
      if (t.list_kind === 'chart') {
        cfg.chart = t.chart;
        if (t.chart === 'watched' || t.chart === 'collected' || t.chart === 'favorited') {
          cfg.period = t.period;
        }
        if (t.genres.trim()) cfg.genres = t.genres.trim();
        if (t.years.trim()) cfg.years = t.years.trim();
        if (t.rating.trim()) cfg.rating = t.rating.trim();
        if (t.languages.trim()) cfg.languages = t.languages.trim();
        if (t.certifications.trim()) cfg.certifications = t.certifications.trim();
      } else if (t.list_kind === 'custom_list') {
        if (t.url.trim()) {
          cfg.url = t.url.trim();
        } else {
          if (t.username.trim()) cfg.username = t.username.trim();
          if (t.list_slug.trim()) cfg.list_slug = t.list_slug.trim();
        }
      } else {
        cfg.user_feed = t.user_feed;
        if (t.user_feed !== 'recommendations' && t.username.trim()) {
          cfg.username = t.username.trim();
        }
      }
      return cfg;
    }

    const cfg: Record<string, unknown> = {
      limit: Number(form.mdblist_limit) || 200,
    };
    const trimmedUrl = form.mdblist_url.trim();
    if (trimmedUrl) {
      const asNum = Number(trimmedUrl);
      if (Number.isInteger(asNum) && asNum > 0 && String(asNum) === trimmedUrl) {
        cfg.list_id = asNum;
      } else {
        cfg.url = trimmedUrl;
      }
    } else if (form.mdblist_list_id) {
      cfg.list_id = form.mdblist_list_id;
    }
    return cfg;
  }

  async function handleTest(): Promise<void> {
    testing.value = true;
    modalError.value = '';
    testPreview.value = null;
    try {
      const res = await testImportList({
        provider: form.provider,
        config: buildConfigJson(),
        secret_override: form.secret_override.trim() || undefined,
        trakt_oauth_grant_id: form.provider === 'trakt' ? traktOAuthGrantId.value || undefined : undefined,
        saved_list_id: editingId.value ?? undefined,
      });
      testPreview.value = res.sample_titles;
      feedback.value = `List reachable (${res.fetched_count} sample items fetched).`;
    } catch (err) {
      modalError.value = errorMessage(err, 'Import list test failed.');
    } finally {
      testing.value = false;
    }
  }

  async function handleSave(): Promise<void> {
    saving.value = true;
    modalError.value = '';
    feedback.value = '';
    try {
      const parsedSortOrder = Number(form.discover_sort_order);
      const common = {
        name: form.name.trim(),
        enabled: form.enabled,
        action: form.action,
        media_filter: form.media_filter,
        config: buildConfigJson(),
        secret_override: form.secret_override.trim() || undefined,
        trakt_oauth_grant_id: form.provider === 'trakt' ? traktOAuthGrantId.value || undefined : undefined,
        show_on_discover: form.show_on_discover,
        discover_sort_order: Number.isFinite(parsedSortOrder) ? parsedSortOrder : 100,
        target_library_id: form.target_library_id || null,
        quality_profile_id: form.quality_profile_id || null,
        root_folder_id: form.root_folder_id || null,
        monitored: form.monitored,
        search_on_add: form.search_on_add,
        min_rating: form.min_rating.trim() ? Number(form.min_rating) : null,
        min_year: form.min_year.trim() ? Number(form.min_year) : null,
        max_items_per_sync: Number(form.max_items_per_sync) || 50,
        sync_interval_minutes: Number(form.sync_interval_minutes) || 720,
        request_user_id:
          form.action === 'create_request'
            ? form.request_user_id || auth.principal?.user_id || null
            : form.request_user_id || null,
        tag_ids: [...form.tag_ids],
      };
      if (editingId.value) {
        await updateImportList(editingId.value, common);
        feedback.value = 'Import list updated.';
      } else {
        await createImportList({ ...common, provider: form.provider });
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

  onMounted(() => void loadAll());

  return {
    loading,
    saving,
    syncingAll,
    syncingId,
    testing,
    error,
    modalError,
    feedback,
    lists,
    libraries,
    profiles,
    modalOpen,
    editingId,
    editingHasSavedSecret,
    traktOAuthGrantId,
    traktOAuthUsername,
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
    loadBrowse,
    pickMdbList,
    pickTraktList,
    handleTest,
    handleSave,
    requestDelete,
    confirmDelete,
    handleSyncOne,
    handleSyncAll,
    actionLabel,
  };
}

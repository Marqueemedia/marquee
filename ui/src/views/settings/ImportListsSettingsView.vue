<script setup lang="ts">
/**
 * Import Lists Settings view (MDBList and Trakt subscriptions for Discover shelves, direct library
 * additions, and delegated media requests).
 *
 * Owns list CRUD, test/browse workflows, delete confirmation modal, and form state.
 * Preserves advanced fields (`root_folder_id`, `request_user_id`, `tag_ids`) across edits so
 * saving from the UI never silently wipes API-configured fields.
 * RBAC: requires `system.settings` (route guard); conditionally loads `listUsers()` when the
 * caller also holds `system.users`, falling back to self-delegation for `create_request`.
 */
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import {
  CheckCircle2,
  Compass,
  FlaskConical,
  ListPlus,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Trash2,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import TraktImportListFields, {
  type TraktFormState,
} from '@/components/settings/TraktImportListFields.vue';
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
</script>

<template>
  <div class="space-y-4 max-w-4xl min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <p class="text-sm text-muted">
        Subscribe to MDBList and Trakt lists for automated library additions, delegated requests, or custom browseable shelves on Discover.
      </p>
      <div class="flex flex-wrap items-center gap-2">
        <button type="button" class="btn btn-sm" :disabled="syncingAll" @click="handleSyncAll">
          <Loader2 v-if="syncingAll" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Sync Due</span>
        </button>
        <button type="button" class="btn btn-primary btn-sm" @click="openCreate">
          <Plus class="h-3.5 w-3.5" />
          <span>Add Import List</span>
        </button>
      </div>
    </div>

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading import lists…</div>

    <div
      v-else-if="lists.length === 0"
      class="rounded-ui border border-border bg-card p-8 text-center space-y-2"
    >
      <ListPlus class="h-7 w-7 mx-auto text-muted" />
      <p class="text-sm font-medium text-fg">No import lists configured yet</p>
      <p class="text-xs text-muted max-w-md mx-auto">
        Configure your MDBList API key or Trakt Client ID in Settings → Metadata, then add dynamic or static lists here to sync or pin them as Discover shelves.
      </p>
    </div>

    <div v-else class="space-y-2.5">
      <article
        v-for="item in lists"
        :key="item.id"
        class="rounded-ui border border-border bg-card p-4 flex flex-wrap items-start justify-between gap-3"
      >
        <div class="min-w-0 flex-1 space-y-1">
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="text-sm font-semibold text-fg">{{ item.name }}</span>
            <span class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-obi text-muted uppercase">
              {{ item.provider }}
            </span>
            <span class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-accent/15 text-accent">
              {{ actionLabel(item.action) }}
            </span>
            <span
              v-if="item.show_on_discover"
              class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-ok-soft text-ok"
            >
              <Compass class="h-3 w-3" />
              Discover Shelf
            </span>
            <span
              v-if="!item.enabled"
              class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-obi text-muted"
            >
              Disabled
            </span>
          </div>
          <p class="text-xs text-muted font-mono break-words">
            {{ item.last_item_count }} cached items ·
            {{ item.last_synced_at ? `Last synced ${new Date(item.last_synced_at).toLocaleString()}` : 'Never synced' }}
            <span v-if="item.last_sync_status === 'error'" class="text-err"> · Error: {{ item.last_sync_error }}</span>
            <span v-else-if="item.last_sync_status === 'partial'" class="text-warn">
              · Partial: {{ item.last_sync_error || 'Some items failed during sync' }}
            </span>
          </p>
        </div>

        <div class="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="syncingId === item.id"
            @click="handleSyncOne(item)"
          >
            <Loader2 v-if="syncingId === item.id" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span>Sync</span>
          </button>
          <button type="button" class="btn btn-sm" @click="openEdit(item)">
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
          <button
            type="button"
            class="btn btn-sm text-err"
            :aria-label="`Delete import list ${item.name}`"
            title="Delete import list"
            @click="requestDelete(item)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </article>
    </div>

    <!-- Create / Edit Modal -->
    <ArchitecturalModal
      :open="modalOpen"
      :title="modalTitle"
      size="lg"
      :busy="saving"
      @close="closeModal"
    >
      <form class="space-y-4" @submit.prevent="handleSave">
        <p v-if="modalError" class="alert alert-err" role="alert">{{ modalError }}</p>

        <!-- Provider Selector (when creating) -->
        <div v-if="!editingId" class="space-y-1">
          <span class="micro-label">Provider</span>
          <div class="grid grid-cols-2 gap-2">
            <button
              type="button"
              class="btn btn-sm justify-center"
              :class="form.provider === 'mdblist' ? 'btn-primary' : ''"
              @click="selectProvider('mdblist')"
            >
              MDBList
            </button>
            <button
              type="button"
              class="btn btn-sm justify-center"
              :class="form.provider === 'trakt' ? 'btn-primary' : ''"
              @click="selectProvider('trakt')"
            >
              Trakt
            </button>
          </div>
        </div>

          <!-- MDBList Picker & Target -->
          <template v-if="form.provider === 'mdblist'">
            <div class="rounded-ui border border-border bg-bg p-3 space-y-2">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <span class="micro-label">PICK FROM MDBLIST (OPTIONAL)</span>
                <div class="flex items-center gap-1.5">
                  <button
                    type="button"
                    class="btn btn-sm"
                    :disabled="browseLoading"
                    @click="loadBrowse('user')"
                  >
                    My Lists
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm"
                    :disabled="browseLoading"
                    @click="loadBrowse('top')"
                  >
                    Top Public Lists
                  </button>
                </div>
              </div>
              <p v-if="browseError" class="text-xs text-err">{{ browseError }}</p>
              <div v-if="browseLoading" class="text-xs font-mono text-muted py-2">Loading MDBList lists…</div>
              <div
                v-else-if="browseItems.length > 0"
                class="max-h-36 overflow-y-auto divide-y divide-border/50 border border-border/60 rounded-ui"
              >
                <button
                  v-for="m in browseItems"
                  :key="m.id"
                  type="button"
                  class="w-full text-left px-3 py-1.5 hover:bg-obi/70 flex items-center justify-between gap-2 text-xs"
                  @click="pickMdbList(m)"
                >
                  <span class="truncate font-medium text-fg">{{ m.name }}</span>
                  <span class="font-mono text-[11px] text-muted shrink-0">
                    {{ m.item_count ?? '?' }} items
                  </span>
                </button>
              </div>
            </div>

            <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
              <label class="block space-y-1">
                <span class="micro-label">Name</span>
                <input v-model="form.name" required class="field text-base sm:text-sm" placeholder="Top Sci-Fi Movies" />
              </label>
              <label class="block space-y-1">
                <span class="micro-label">MDBList URL, Slug, or ID</span>
                <input
                  v-model="form.mdblist_url"
                  required
                  class="field text-base sm:text-sm font-mono"
                  placeholder="https://mdblist.com/lists/user/slug or 12345"
                />
              </label>
            </div>
          </template>

          <!-- Trakt Configuration -->
          <template v-else>
            <label class="block space-y-1">
              <span class="micro-label">Name</span>
              <input v-model="form.name" required class="field text-base sm:text-sm" placeholder="Trakt Trending Movies" />
            </label>
            <TraktImportListFields
              v-model:trakt="form.trakt"
              :saved-list-id="editingId"
              :has-saved-oauth="editingHasSavedSecret"
              :oauth-grant-id="traktOAuthGrantId"
              :oauth-username="traktOAuthUsername"
              @update:oauth-grant-id="traktOAuthGrantId = $event"
              @update:oauth-username="traktOAuthUsername = $event"
              @oauth-persisted="editingHasSavedSecret = true; traktOAuthGrantId = null"
              @pick-list="pickTraktList"
              @error="modalError = $event"
            />
          </template>

          <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
            <label class="block space-y-1">
              <span class="micro-label">Sync Action</span>
              <select v-model="form.action" class="field text-base sm:text-sm">
                <option value="browse_only">Browse Only (Discover Shelf)</option>
                <option value="add_to_library">Add to Library</option>
                <option value="create_request">Create Request</option>
              </select>
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Media Filter</span>
              <select v-model="form.media_filter" class="field text-base sm:text-sm">
                <option value="all">All</option>
                <option value="movie">Movies Only</option>
                <option value="series">Series Only</option>
                <option value="anime">Anime Only</option>
              </select>
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Max Additions / Sync</span>
              <input
                v-model.number="form.max_items_per_sync"
                type="number"
                min="1"
                max="500"
                class="field text-base sm:text-sm font-mono"
              />
            </label>
          </div>

          <div
            v-if="form.action === 'add_to_library' || form.action === 'create_request'"
            class="grid grid-cols-1 sm:grid-cols-2 gap-3"
          >
            <label class="block space-y-1">
              <span class="micro-label">Target Library (blank = Routing Rules)</span>
              <select v-model="form.target_library_id" class="field text-base sm:text-sm">
                <option value="">Auto (Library Routing Rules)</option>
                <option v-for="lib in libraries" :key="lib.id" :value="lib.id">
                  {{ lib.name }} ({{ lib.media_type }})
                </option>
              </select>
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Quality Profile</span>
              <select v-model="form.quality_profile_id" class="field text-base sm:text-sm">
                <option value="">{{ form.action === 'create_request' ? 'Requester Default' : 'Library Default' }}</option>
                <option v-for="p in profiles" :key="p.id" :value="p.id">{{ p.name }}</option>
              </select>
            </label>
            <label
              v-if="form.action === 'create_request'"
              class="block space-y-1 sm:col-span-2"
            >
              <span class="micro-label">Request As User</span>
              <select
                v-model="form.request_user_id"
                required
                class="field text-base sm:text-sm"
              >
                <option value="" disabled>Select requester account…</option>
                <option v-for="opt in requestUserOptions" :key="opt.id" :value="opt.id">
                  {{ opt.label }}
                </option>
              </select>
            </label>
          </div>

          <div class="flex flex-wrap gap-4">
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.enabled" type="checkbox" class="accent-[var(--accent)]" />
              <span>Enabled</span>
            </label>
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.show_on_discover" type="checkbox" class="accent-[var(--accent)]" />
              <span>Show on Discover</span>
            </label>
            <label
              v-if="form.action === 'add_to_library'"
              class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer"
            >
              <input v-model="form.monitored" type="checkbox" class="accent-[var(--accent)]" />
              <span>Monitor Added Items</span>
            </label>
            <label
              v-if="form.action === 'add_to_library'"
              class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer"
            >
              <input v-model="form.search_on_add" type="checkbox" class="accent-[var(--accent)]" />
              <span>Search on Add</span>
            </label>
          </div>

          <div v-if="testPreview && testPreview.length > 0" class="rounded-ui border border-ok/40 bg-ok-soft p-2.5 text-xs text-ok">
            <span class="font-semibold">Sample titles:</span> {{ testPreview.join(' · ') }}
          </div>

          <footer class="flex flex-wrap items-center justify-between gap-2 pt-3 border-t border-border">
            <button type="button" class="btn btn-sm" :disabled="testing" @click="handleTest">
              <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
              <FlaskConical v-else class="h-3.5 w-3.5" />
              <span>Test List</span>
            </button>
            <div class="flex items-center gap-2">
              <button type="button" class="btn btn-sm" @click="closeModal">Cancel</button>
              <button type="submit" class="btn btn-primary btn-sm" :disabled="saving">
                <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
                <span>{{ editingId ? 'Save Changes' : 'Create List' }}</span>
              </button>
            </div>
          </footer>
        </form>
    </ArchitecturalModal>

    <ConfirmModal
      :open="deleteTarget !== null"
      title="Delete Import List"
      :message="
        deleteTarget
          ? `Delete import list '${deleteTarget.name}'? Cached Discover shelf items for this list will also be removed.`
          : null
      "
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError || null"
      @close="deleteTarget = null"
      @confirm="confirmDelete"
    />
  </div>
</template>

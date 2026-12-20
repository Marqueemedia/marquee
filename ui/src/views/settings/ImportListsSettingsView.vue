<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue';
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
  X,
} from 'lucide-vue-next';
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
} from '@/api/importLists';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { errorMessage } from '@/lib/api';

const loading = ref(true);
const saving = ref(false);
const syncingAll = ref(false);
const syncingId = ref<string | null>(null);
const testing = ref(false);
const error = ref('');
const feedback = ref('');

const lists = ref<ImportListResponse[]>([]);
const libraries = ref<LibraryResponse[]>([]);
const profiles = ref<QualityProfileResponse[]>([]);

const modalOpen = ref(false);
const editingId = ref<string | null>(null);
const browseScope = ref<'user' | 'top'>('user');
const browseLoading = ref(false);
const browseError = ref('');
const browseItems = ref<MdbListSummary[]>([]);
const testPreview = ref<string[] | null>(null);

const form = reactive({
  name: '',
  enabled: true,
  action: 'browse_only' as 'browse_only' | 'add_to_library' | 'create_request',
  media_filter: 'all' as 'all' | 'movie' | 'series' | 'anime',
  mdblist_url: '',
  mdblist_list_id: null as number | null,
  mdblist_limit: 200,
  secret_override: '',
  show_on_discover: true,
  discover_sort_order: 100,
  target_library_id: '' as string,
  quality_profile_id: '' as string,
  monitored: true,
  search_on_add: false,
  min_rating: '' as string,
  min_year: '' as string,
  max_items_per_sync: 50,
  sync_interval_minutes: 720,
});

const modalTitle = computed(() =>
  editingId.value ? 'Edit Import List' : 'Add MDBList Import List',
);

async function loadAll(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [listData, libData, profData] = await Promise.all([
      listImportLists(),
      listLibraries().catch(() => [] as LibraryResponse[]),
      listQualityProfiles().catch(() => [] as QualityProfileResponse[]),
    ]);
    lists.value = listData;
    libraries.value = libData;
    profiles.value = profData;
  } catch (err) {
    error.value = errorMessage(err, 'Failed to load import lists.');
  } finally {
    loading.value = false;
  }
}

function resetForm(): void {
  editingId.value = null;
  form.name = '';
  form.enabled = true;
  form.action = 'browse_only';
  form.media_filter = 'all';
  form.mdblist_url = '';
  form.mdblist_list_id = null;
  form.mdblist_limit = 200;
  form.secret_override = '';
  form.show_on_discover = true;
  form.discover_sort_order = 100;
  form.target_library_id = '';
  form.quality_profile_id = '';
  form.monitored = true;
  form.search_on_add = false;
  form.min_rating = '';
  form.min_year = '';
  form.max_items_per_sync = 50;
  form.sync_interval_minutes = 720;
  testPreview.value = null;
  browseError.value = '';
}

function openCreate(): void {
  resetForm();
  modalOpen.value = true;
}

function openEdit(item: ImportListResponse): void {
  resetForm();
  editingId.value = item.id;
  form.name = item.name;
  form.enabled = item.enabled;
  form.action = item.action;
  form.media_filter = item.media_filter;
  const cfg = (item.config ?? {}) as Record<string, unknown>;
  form.mdblist_list_id = typeof cfg.list_id === 'number' ? cfg.list_id : null;
  form.mdblist_url =
    typeof cfg.url === 'string'
      ? cfg.url
      : form.mdblist_list_id
        ? String(form.mdblist_list_id)
        : '';
  form.mdblist_limit = typeof cfg.limit === 'number' ? cfg.limit : 200;
  form.show_on_discover = item.show_on_discover;
  form.discover_sort_order = item.discover_sort_order;
  form.target_library_id = item.target_library_id ?? '';
  form.quality_profile_id = item.quality_profile_id ?? '';
  form.monitored = item.monitored;
  form.search_on_add = item.search_on_add;
  form.min_rating = item.min_rating != null ? String(item.min_rating) : '';
  form.min_year = item.min_year != null ? String(item.min_year) : '';
  form.max_items_per_sync = item.max_items_per_sync;
  form.sync_interval_minutes = item.sync_interval_minutes;
  modalOpen.value = true;
}

async function loadBrowse(scope: 'user' | 'top'): Promise<void> {
  browseScope.value = scope;
  browseLoading.value = true;
  browseError.value = '';
  try {
    browseItems.value = await browseMdbListLists(scope);
  } catch (err) {
    browseItems.value = [];
    browseError.value = errorMessage(
      err,
      'Could not load MDBList lists. Make sure your MDBList API key is saved in Settings → Metadata.',
    );
  } finally {
    browseLoading.value = false;
  }
}

function pickMdbList(summary: MdbListSummary): void {
  if (!form.name.trim()) {
    form.name = summary.name;
  }
  form.mdblist_list_id = summary.id;
  form.mdblist_url = summary.url ?? String(summary.id);
}

function buildConfigJson(): Record<string, unknown> {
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
  error.value = '';
  testPreview.value = null;
  try {
    const res = await testImportList({
      provider: 'mdblist',
      config: buildConfigJson(),
      secret_override: form.secret_override.trim() || undefined,
      saved_list_id: editingId.value ?? undefined,
    });
    testPreview.value = res.sample_titles;
    feedback.value = `List reachable (${res.fetched_count} sample items fetched).`;
  } catch (err) {
    error.value = errorMessage(err, 'Import list test failed.');
  } finally {
    testing.value = false;
  }
}

async function handleSave(): Promise<void> {
  saving.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const common = {
      name: form.name.trim(),
      enabled: form.enabled,
      action: form.action,
      media_filter: form.media_filter,
      config: buildConfigJson(),
      secret_override: form.secret_override.trim() || undefined,
      show_on_discover: form.show_on_discover,
      discover_sort_order: Number(form.discover_sort_order) || 100,
      target_library_id: form.target_library_id || null,
      quality_profile_id: form.quality_profile_id || null,
      root_folder_id: null,
      monitored: form.monitored,
      search_on_add: form.search_on_add,
      min_rating: form.min_rating.trim() ? Number(form.min_rating) : null,
      min_year: form.min_year.trim() ? Number(form.min_year) : null,
      max_items_per_sync: Number(form.max_items_per_sync) || 50,
      sync_interval_minutes: Number(form.sync_interval_minutes) || 720,
      request_user_id: null,
      tag_ids: [] as string[],
    };
    if (editingId.value) {
      await updateImportList(editingId.value, common);
      feedback.value = 'Import list updated.';
    } else {
      await createImportList({ ...common, provider: 'mdblist' });
      feedback.value = 'Import list created.';
    }
    modalOpen.value = false;
    await loadAll();
  } catch (err) {
    error.value = errorMessage(err, 'Failed to save import list.');
  } finally {
    saving.value = false;
  }
}

async function handleDelete(item: ImportListResponse): Promise<void> {
  error.value = '';
  try {
    await deleteImportList(item.id);
    feedback.value = `Deleted import list "${item.name}".`;
    await loadAll();
  } catch (err) {
    error.value = errorMessage(err, 'Failed to delete import list.');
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
        Subscribe to MDBList lists for automated library additions or custom browseable shelves on Discover.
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
        Configure your MDBList API key in Settings → Metadata, then add dynamic or static lists here to sync or pin them as Discover shelves.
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
          <p class="text-xs text-muted font-mono">
            {{ item.last_item_count }} cached items ·
            {{ item.last_synced_at ? `Last synced ${new Date(item.last_synced_at).toLocaleString()}` : 'Never synced' }}
            <span v-if="item.last_sync_status === 'error'" class="text-err"> · Error: {{ item.last_sync_error }}</span>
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
          <button type="button" class="btn btn-sm text-err" @click="handleDelete(item)">
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </article>
    </div>

    <!-- Create / Edit Modal -->
    <div
      v-if="modalOpen"
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-3"
      role="dialog"
      aria-modal="true"
    >
      <div class="w-full max-w-2xl max-h-[90dvh] overflow-y-auto rounded-ui border border-border bg-card shadow-xl">
        <header class="flex items-center justify-between border-b border-border bg-obi px-4 py-3">
          <span class="text-sm font-semibold text-fg">{{ modalTitle }}</span>
          <button type="button" class="btn btn-sm" @click="modalOpen = false">
            <X class="h-4 w-4" />
          </button>
        </header>

        <form class="p-4 space-y-4" @submit.prevent="handleSave">
          <!-- MDBList Picker -->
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

          <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
            <label class="block space-y-1">
              <span class="micro-label">Sync Action</span>
              <select v-model="form.action" class="field text-base sm:text-sm">
                <option value="browse_only">Browse Only (Discover Shelf)</option>
                <option value="add_to_library">Add to Library</option>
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

          <div v-if="form.action === 'add_to_library'" class="grid grid-cols-1 sm:grid-cols-2 gap-3">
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
                <option value="">Library Default</option>
                <option v-for="p in profiles" :key="p.id" :value="p.id">{{ p.name }}</option>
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
              <button type="button" class="btn btn-sm" @click="modalOpen = false">Cancel</button>
              <button type="submit" class="btn btn-primary btn-sm" :disabled="saving">
                <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
                <span>{{ editingId ? 'Save Changes' : 'Create List' }}</span>
              </button>
            </div>
          </footer>
        </form>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * Import Lists & Exclusions Settings view (MDBList, Trakt, TMDB, Plex, Letterboxd, Custom JSON,
 * and Custom RSS subscriptions plus TMDB/TVDB import exclusions).
 *
 * Layout orchestration only; list CRUD, test/browse workflows, and form state live in
 * `useImportListsSettings.ts`, with provider-specific fields modularized under
 * `components/settings/import-lists/`. Route requires `system.settings`.
 */
import { computed, onMounted, ref } from 'vue';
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
import PageTabs from '@/components/primitives/PageTabs.vue';
import ImportExclusionsTab from '@/components/settings/media-management/ImportExclusionsTab.vue';
import AniListImportListFields from '@/components/settings/import-lists/AniListImportListFields.vue';
import CustomJsonImportListFields from '@/components/settings/import-lists/CustomJsonImportListFields.vue';
import CustomRssImportListFields from '@/components/settings/import-lists/CustomRssImportListFields.vue';
import LetterboxdImportListFields from '@/components/settings/import-lists/LetterboxdImportListFields.vue';
import MdbListImportListFields from '@/components/settings/import-lists/MdbListImportListFields.vue';
import MyAnimeListImportListFields from '@/components/settings/import-lists/MyAnimeListImportListFields.vue';
import PlexImportListFields from '@/components/settings/import-lists/PlexImportListFields.vue';
import SimklImportListFields from '@/components/settings/import-lists/SimklImportListFields.vue';
import TmdbImportListFields from '@/components/settings/import-lists/TmdbImportListFields.vue';
import TraktImportListFields from '@/components/settings/import-lists/TraktImportListFields.vue';
import { listImportExclusions, type ImportExclusionResponse } from '@/api/mediaManagement';
import { useImportListsSettings } from '@/composables/useImportListsSettings';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { qualityProfileOptionLabel } from '@/lib/quality';

const {
  providers,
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
} = useImportListsSettings();

const IMPORT_LIST_TAB_IDS = ['lists', 'exclusions'] as const;
const activeTab = useSettingsTab<'lists' | 'exclusions'>(() => IMPORT_LIST_TAB_IDS, 'lists');
const exclusions = ref<ImportExclusionResponse[]>([]);

const tabs = computed(() => [
  { id: 'lists', label: 'Import Lists', count: lists.value.length },
  { id: 'exclusions', label: 'Import Exclusions', count: exclusions.value.length },
]);

async function loadExclusions(): Promise<void> {
  try {
    const res = await listImportExclusions({ page: 1, page_size: 100 });
    exclusions.value = res.items;
  } catch {
    // Non-fatal; list tab stays usable even if exclusions fetch fails.
  }
}

onMounted(() => {
  void loadExclusions();
});

const formEl = ref<HTMLFormElement | null>(null);

function requestSave(): void {
  if (formEl.value && !formEl.value.reportValidity()) return;
  void handleSave();
}
</script>

<template>
  <div class="space-y-4 min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <p class="text-sm text-muted">
        Subscribe to MDBList, Trakt, TMDB, Plex, Letterboxd, Custom JSON, and RSS lists for automated library additions, delegated requests, or Discover shelves, and manage import exclusions.
      </p>
      <div v-if="activeTab === 'lists'" class="flex flex-wrap items-center gap-2">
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

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Import lists sections" />

    <div
      v-if="activeTab === 'lists' && multiUserStatus.show_banner"
      data-testid="multi-user-sharing-banner"
      class="rounded-ui border border-accent/40 bg-accent/10 p-4 space-y-3"
      role="region"
      aria-label="Multi-user Import List sharing"
    >
      <div class="space-y-1">
        <p class="text-sm font-semibold text-fg">
          You now have multiple users — how should your global Import Lists be shared?
        </p>
        <p class="text-xs text-muted">
          For privacy, global lists are currently hidden from non-admin users until you choose. Users can also connect their own lists under Profile → My Lists.
        </p>
      </div>
      <div class="flex flex-wrap gap-2">
        <button
          type="button"
          class="btn btn-primary btn-sm"
          :disabled="applyingSharingMode"
          @click="applySharingMode('share_all')"
        >
          Share all with everyone
        </button>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="applyingSharingMode"
          @click="applySharingMode('admin_only')"
        >
          Keep private (Admin only)
        </button>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="applyingSharingMode"
          @click="applySharingMode('per_list')"
        >
          Choose per list
        </button>
      </div>
    </div>

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono min-w-0"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span class="min-w-0 break-words [overflow-wrap:anywhere]">{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err break-words [overflow-wrap:anywhere]" role="alert">{{ error }}</p>

    <ImportExclusionsTab
      v-if="activeTab === 'exclusions'"
      v-model:exclusions="exclusions"
      @feedback="error = ''; feedback = $event"
      @error="feedback = ''; error = $event"
    />

    <div v-else-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading import lists…</div>

    <div
      v-else-if="lists.length === 0"
      class="rounded-ui border border-border bg-card p-8 text-center space-y-2"
    >
      <ListPlus class="h-7 w-7 mx-auto text-muted" />
      <p class="text-sm font-medium text-fg">No import lists configured yet</p>
      <p class="text-xs text-muted max-w-md mx-auto">
        Add TMDB charts, MDBList or Trakt lists, Letterboxd RSS feeds, system-wide Plex watchlists, or Custom JSON/RSS feeds.
      </p>
    </div>

    <div v-else class="space-y-2.5">
      <article
        v-for="item in lists"
        :key="item.id"
        class="rounded-ui border border-border bg-card p-4 flex flex-wrap items-start justify-between gap-3"
      >
        <div class="min-w-0 flex-1 space-y-1">
          <div class="flex flex-wrap items-center gap-1.5 min-w-0">
            <span class="text-sm font-semibold text-fg min-w-0 break-words [overflow-wrap:anywhere]">{{ item.name }}</span>
            <span class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-obi text-muted uppercase">
              {{ providerBadge(item.provider) }}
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
              v-if="multiUserStatus.total_active_users > 1"
              class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
              :class="item.shared_with_users ? 'bg-accent/15 text-accent' : 'bg-obi text-muted'"
            >
              {{ item.shared_with_users ? 'Shared' : 'Admin only' }}
            </span>
            <span
              v-if="!item.enabled"
              class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-obi text-muted"
            >
              Disabled
            </span>
          </div>
          <p class="text-xs text-muted font-mono break-words [overflow-wrap:anywhere]">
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
      <form ref="formEl" class="space-y-4" @submit.prevent="handleSave">
        <p v-if="modalError" class="alert alert-err break-words [overflow-wrap:anywhere]" role="alert">{{ modalError }}</p>
        <div
          v-if="modalFeedback"
          class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono min-w-0"
          role="status"
        >
          <CheckCircle2 class="h-4 w-4 shrink-0" />
          <span class="min-w-0 break-words [overflow-wrap:anywhere]">{{ modalFeedback }}</span>
        </div>

        <!-- Provider Selector (when creating) -->
        <div v-if="!editingId" class="space-y-1.5">
          <span class="micro-label">Provider</span>
          <div class="grid grid-cols-2 sm:grid-cols-4 gap-1.5">
            <button
              v-for="p in providers"
              :key="p.id"
              type="button"
              class="btn btn-sm justify-center"
              :class="form.provider === p.id ? 'btn-primary' : ''"
              :aria-pressed="form.provider === p.id"
              :data-provider="p.id"
              @click="selectProvider(p.id)"
            >
              {{ p.label }}
            </button>
          </div>
          <p class="text-[11px] text-muted">{{ activeProvider.description }}</p>
        </div>

        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input
            v-model="form.name"
            required
            class="field text-base sm:text-sm"
            :placeholder="activeProvider.namePlaceholder"
          />
        </label>

        <!-- Active Provider Fields -->
        <MdbListImportListFields
          v-if="form.provider === 'mdblist'"
          v-model:mdblist="form.configs.mdblist"
          v-model:secret-override="form.secret_override"
          v-model:show-secrets="showSecrets"
          v-model:clear-secret="clearSecret"
          :has-saved-secret="editingHasSavedSecret"
          :oauth-available="oauthProviders.mdblist"
          :saved-list-id="editingId"
          :oauth-grant-id="oauthGrantId"
          :browse-loading="browseLoading"
          :browse-error="browseError"
          :browse-items="browseItems"
          @browse="loadBrowse"
          @pick="pickMdbList"
          @authorized="handleProviderOAuthAuthorized"
          @error="modalError = $event"
        />

        <TraktImportListFields
          v-else-if="form.provider === 'trakt'"
          v-model:trakt="form.configs.trakt"
          :saved-list-id="editingId"
          :has-saved-oauth="editingHasSavedSecret"
          :oauth-available="oauthProviders.trakt"
          :oauth-grant-id="oauthGrantId"
          :oauth-username="oauthUsername"
          @update:oauth-grant-id="oauthGrantId = $event"
          @update:oauth-username="oauthUsername = $event"
          @oauth-persisted="markEditingSecretPersisted"
          @pick-list="pickTraktList"
          @error="modalError = $event"
        />

        <TmdbImportListFields
          v-else-if="form.provider === 'tmdb'"
          v-model:tmdb="form.configs.tmdb"
          :oauth-available="oauthProviders.tmdb"
          :saved-list-id="editingId"
          :has-saved-secret="editingHasSavedSecret"
          :oauth-grant-id="oauthGrantId"
          @authorized="handleProviderOAuthAuthorized"
          @error="modalError = $event"
        />

        <PlexImportListFields
          v-else-if="form.provider === 'plex'"
          v-model:plex="form.configs.plex"
          v-model:secret-override="form.secret_override"
          v-model:show-secrets="showSecrets"
          v-model:clear-secret="clearSecret"
          :has-saved-secret="editingHasSavedSecret"
          :saved-mode="editingSavedPlexMode"
          :is-enabled="form.enabled"
          :saved-list-id="editingId"
          :oauth-grant-id="oauthGrantId"
          :oauth-username="oauthUsername"
          @authorized="handleProviderOAuthAuthorized"
          @error="modalError = $event"
        />

        <SimklImportListFields
          v-else-if="form.provider === 'simkl'"
          v-model:simkl="form.configs.simkl"
          :oauth-available="oauthProviders.simkl"
          :saved-list-id="editingId"
          :has-saved-secret="editingHasSavedSecret"
          :oauth-grant-id="oauthGrantId"
          @authorized="handleProviderOAuthAuthorized"
          @error="modalError = $event"
        />

        <AniListImportListFields
          v-else-if="form.provider === 'anilist'"
          v-model:anilist="form.configs.anilist"
          :oauth-available="oauthProviders.anilist"
          :saved-list-id="editingId"
          :has-saved-secret="editingHasSavedSecret"
          :oauth-grant-id="oauthGrantId"
          @authorized="handleProviderOAuthAuthorized"
          @error="modalError = $event"
        />

        <MyAnimeListImportListFields
          v-else-if="form.provider === 'myanimelist'"
          v-model:myanimelist="form.configs.myanimelist"
          :oauth-available="oauthProviders.myanimelist"
          :saved-list-id="editingId"
          :has-saved-secret="editingHasSavedSecret"
          :oauth-grant-id="oauthGrantId"
          @authorized="handleProviderOAuthAuthorized"
          @error="modalError = $event"
        />

        <LetterboxdImportListFields
          v-else-if="form.provider === 'letterboxd'"
          v-model:letterboxd="form.configs.letterboxd"
        />

        <CustomJsonImportListFields
          v-else-if="form.provider === 'custom_json'"
          v-model:feed="form.configs.custom_json"
          v-model:secret-override="form.secret_override"
          v-model:show-secrets="showSecrets"
          v-model:clear-secret="clearSecret"
          :has-saved-secret="editingHasSavedSecret"
          :saved-url="editingSavedFeedUrl"
          :saved-auth-header="editingSavedAuthHeader"
        />

        <CustomRssImportListFields
          v-else
          v-model:feed="form.configs.custom_rss"
          v-model:secret-override="form.secret_override"
          v-model:show-secrets="showSecrets"
          v-model:clear-secret="clearSecret"
          :has-saved-secret="editingHasSavedSecret"
          :saved-url="editingSavedFeedUrl"
          :saved-auth-header="editingSavedAuthHeader"
        />

        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Sync Action</span>
            <select v-model="form.action" data-field="action" class="field text-base sm:text-sm">
              <option value="browse_only">Browse Only (Discover Shelf)</option>
              <option value="add_to_library">Add to Library</option>
              <option value="create_request">Create Request</option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Media Filter</span>
            <select
              v-model="form.media_filter"
              :disabled="Boolean(providerFixedMediaType)"
              class="field text-base sm:text-sm"
            >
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
              <option v-for="lib in compatibleLibraries" :key="lib.id" :value="lib.id">
                {{ lib.name }} ({{ lib.media_type }})
              </option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Quality Profile</span>
            <select v-model="form.quality_profile_id" class="field text-base sm:text-sm">
              <option value="">{{ form.action === 'create_request' ? 'Requester Default' : 'Library Default' }}</option>
              <option v-for="p in compatibleProfiles" :key="p.id" :value="p.id">
                {{ qualityProfileOptionLabel(p) }}
              </option>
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
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.shared_with_users" type="checkbox" class="accent-[var(--accent)]" />
            <span>Share with all users</span>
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

        <label v-if="form.action === 'add_to_library'" class="block space-y-1">
          <span class="micro-label">Sync Level (Cleanup When Items Drop From List)</span>
          <select v-model="form.sync_level" data-field="sync_level" class="field text-base sm:text-sm">
            <option value="disabled">Disabled (Do Nothing)</option>
            <option value="log_only">Log Only</option>
            <option value="unmonitor">Unmonitor Removed Items</option>
            <option value="remove_and_keep_files">Remove from Library (Keep Files)</option>
          </select>
          <span class="block text-[11px] text-muted">
            Only applies to titles added by this list; empty upstream responses never trigger cleanup and files on disk are always preserved.
          </span>
        </label>

        <div v-if="testPreview && testPreview.length > 0" class="rounded-ui border border-ok/40 bg-ok-soft p-2.5 text-xs text-ok break-words [overflow-wrap:anywhere]">
          <span class="font-semibold">Sample titles:</span> {{ testPreview.join(' · ') }}
        </div>
      </form>

      <template #footer>
        <div class="flex flex-wrap items-center justify-between gap-2 w-full">
          <button type="button" class="btn btn-sm" :disabled="testing || saving" @click="handleTest">
            <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
            <FlaskConical v-else class="h-3.5 w-3.5" />
            <span>Test List</span>
          </button>
          <div class="flex items-center gap-2">
            <button type="button" class="btn btn-sm" :disabled="saving" @click="closeModal">Cancel</button>
            <button type="button" class="btn btn-primary btn-sm" :disabled="saving" @click="requestSave">
              <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
              <span>{{ editingId ? 'Save Changes' : 'Create List' }}</span>
            </button>
          </div>
        </div>
      </template>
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

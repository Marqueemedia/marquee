<script setup lang="ts">
/**
 * Import Lists Settings view (MDBList and Trakt subscriptions for Discover shelves, direct library
 * additions, and delegated media requests).
 *
 * Layout orchestration only; list CRUD, test/browse workflows, and form state live in
 * `useImportListsSettings.ts`. Route requires `system.settings`.
 */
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
import TraktImportListFields from '@/components/settings/TraktImportListFields.vue';
import { useImportListsSettings } from '@/composables/useImportListsSettings';

const {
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
} = useImportListsSettings();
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

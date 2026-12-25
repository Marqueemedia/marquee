<script setup lang="ts">
/**
 * Unified personal **My Lists** & **Shared Server Lists** section for `ProfileView.vue`.
 *
 * Folds personal watchlists (Plex, Trakt, MDBList) together with all 10 Import List providers
 * using `oauth-scope="account"`, enforcing the per-user cap (default 15) and omitting admin-only
 * library/tag controls. Also lets any signed-in user Show/Hide shared server lists on Discover.
 */
import { onMounted, ref } from 'vue';
import {
  CheckCircle2,
  Compass,
  Eye,
  EyeOff,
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
import { useAccountLists } from '@/composables/useAccountLists';

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
}>();

const {
  providers,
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
} = useAccountLists({
  feedback: (msg) => emit('feedback', msg),
  error: (msg) => emit('error', msg),
});

const formEl = ref<HTMLFormElement | null>(null);

function requestSave(): void {
  if (formEl.value && !formEl.value.reportValidity()) return;
  void handleSave();
}

onMounted(() => void loadAll());
</script>

<template>
  <div class="space-y-4">
    <!-- Personal My Lists -->
    <section
      v-if="personalListsEnabled || loading"
      class="border border-border bg-card rounded-ui overflow-hidden"
    >
      <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
        <div class="flex items-center gap-2 min-w-0">
          <ListPlus class="h-3.5 w-3.5 text-muted shrink-0" />
          <h3 class="micro-label">MY LISTS &amp; WATCHLISTS</h3>
          <span
            v-if="!loading"
            data-testid="personal-list-count"
            class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip bg-chip text-muted"
          >
            {{ lists.length }} / {{ maxPersonalLists }}
          </span>
        </div>
        <button
          v-if="!loading"
          type="button"
          class="btn btn-primary btn-sm"
          :disabled="atListCap"
          @click="openCreate"
        >
          <Plus class="h-3.5 w-3.5" />
          <span>Add List</span>
        </button>
      </div>

      <div class="p-4 space-y-3">
        <p class="text-xs text-muted">
          Connect your personal watchlists and curated lists from Trakt, MDBList, Plex, TMDB, Simkl, AniList, MyAnimeList, Letterboxd, or RSS/JSON. Your personal lists are strictly private to you.
        </p>

        <div v-if="loading" class="py-6 text-center text-xs font-mono text-muted">Loading your lists…</div>

        <div
          v-else-if="lists.length === 0"
          class="rounded-ui border border-dashed border-border bg-bg p-6 text-center space-y-1.5"
        >
          <p class="text-xs font-medium text-fg">No personal lists connected yet</p>
          <p class="text-[11px] text-muted">
            Click Add List to connect your Trakt, Plex, MDBList, or other favorite lists.
          </p>
        </div>

        <div v-else class="space-y-2">
          <article
            v-for="item in lists"
            :key="item.id"
            class="rounded-ui border border-border bg-bg p-3 flex flex-wrap items-start justify-between gap-3"
          >
            <div class="min-w-0 flex-1 space-y-1">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="text-xs font-semibold text-fg break-words [overflow-wrap:anywhere]">{{ item.name }}</span>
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
                  Visible
                </span>
                <span
                  v-else
                  class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-obi text-muted"
                >
                  Hidden
                </span>
              </div>
              <p class="text-[11px] text-muted font-mono break-words [overflow-wrap:anywhere]">
                {{ item.last_item_count }} items ·
                {{ item.last_synced_at ? `Synced ${new Date(item.last_synced_at).toLocaleString()}` : 'Never synced' }}
                <span
                  v-if="item.last_sync_error"
                  :class="item.last_sync_status === 'error' ? 'text-err' : 'text-warn'"
                >
                  · {{ item.last_sync_error }}
                </span>
              </p>
            </div>
            <div class="flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                class="btn btn-sm"
                :disabled="togglingDiscoverId === item.id"
                @click="togglePersonalDiscover(item)"
              >
                <EyeOff v-if="item.show_on_discover" class="h-3.5 w-3.5" />
                <Eye v-else class="h-3.5 w-3.5" />
                <span>{{ item.show_on_discover ? 'Hide' : 'Show' }}</span>
              </button>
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
                :aria-label="`Delete personal list ${item.name}`"
                @click="requestDelete(item)"
              >
                <Trash2 class="h-3.5 w-3.5" />
              </button>
            </div>
          </article>
        </div>
      </div>
    </section>

    <!-- Shared Server Lists (Show / Hide) -->
    <section
      v-if="sharedLists.length > 0"
      data-testid="shared-server-lists"
      class="border border-border bg-card rounded-ui overflow-hidden"
    >
      <div class="flex items-center gap-2 border-b border-border bg-obi px-4 py-2.5">
        <Compass class="h-3.5 w-3.5 text-muted shrink-0" />
        <h3 class="micro-label">SHARED SERVER LISTS</h3>
      </div>
      <div class="p-4 space-y-2">
        <p class="text-xs text-muted">
          Hide any server list you don't want on your Discover page. This only affects your view.
        </p>
        <div class="divide-y divide-border/60 border border-border rounded-ui overflow-hidden">
          <div
            v-for="shared in sharedLists"
            :key="shared.id"
            class="flex flex-wrap items-center justify-between gap-2 px-3 py-2.5 bg-bg"
          >
            <div class="min-w-0">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="text-xs font-medium text-fg break-words [overflow-wrap:anywhere]">{{ shared.name }}</span>
                <span class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip bg-obi text-muted uppercase">
                  {{ providerBadge(shared.provider) }}
                </span>
              </div>
              <p class="text-[11px] font-mono text-muted">{{ shared.item_count }} items</p>
            </div>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="togglingSharedId === shared.id"
              :data-testid="`toggle-shared-${shared.id}`"
              @click="toggleSharedVisibility(shared)"
            >
              <Eye v-if="shared.hidden" class="h-3.5 w-3.5" />
              <EyeOff v-else class="h-3.5 w-3.5" />
              <span>{{ shared.hidden ? 'Show' : 'Hide' }}</span>
            </button>
          </div>
        </div>
      </div>
    </section>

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

        <MdbListImportListFields
          v-if="form.provider === 'mdblist'"
          v-model:mdblist="form.configs.mdblist"
          v-model:secret-override="form.secret_override"
          v-model:show-secrets="showSecrets"
          v-model:clear-secret="clearSecret"
          oauth-scope="account"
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
          oauth-scope="account"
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
          oauth-scope="account"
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
          oauth-scope="account"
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
          oauth-scope="account"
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
          oauth-scope="account"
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
          oauth-scope="account"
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
            <select v-model="form.action" class="field text-base sm:text-sm">
              <option value="browse_only">Browse Only (Discover Shelf)</option>
              <option v-if="canCreateRequests" value="create_request">Auto-Request</option>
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
              max="100"
              class="field text-base sm:text-sm font-mono"
            />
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
        </div>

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
              <span>{{ editingId ? 'Save Changes' : 'Add List' }}</span>
            </button>
          </div>
        </div>
      </template>
    </ArchitecturalModal>

    <ConfirmModal
      :open="deleteTarget !== null"
      title="Delete Personal List"
      :message="
        deleteTarget
          ? `Delete '${deleteTarget.name}'? Its Discover shelf will also be removed.`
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

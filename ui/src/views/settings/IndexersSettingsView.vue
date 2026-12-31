<script setup lang="ts">
/**
 * Indexers and RSS/search automation settings view (`/settings/indexers`).
 *
 * Coordinates Indexers, Prowlarr Sync, and Search & RSS tabs along with the indexer form modal
 * and delete confirmation. Release & Delay Profiles live under `/settings/quality?tab=rules`.
 * Route requires `system.settings`.
 */
import { computed, onMounted, reactive, ref } from 'vue';
import { CheckCircle2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import IndexerFormModal from '@/components/settings/IndexerFormModal.vue';
import IndexersListTab from '@/components/settings/indexers/IndexersListTab.vue';
import ProwlarrSyncTab from '@/components/settings/indexers/ProwlarrSyncTab.vue';
import SearchAutomationTab, { type SearchAutoForm } from '@/components/settings/indexers/SearchAutomationTab.vue';
import {
  deleteIndexer,
  getProwlarrConfig,
  listDownloadClients,
  listIndexers,
  type DownloadClientResponse,
  type IndexerResponse,
  type ProwlarrConfigResponse,
} from '@/api/acquisition';
import {
  getAutomationSettings,
  putAutomationSettings,
} from '@/api/settings';
import { listTags, type TagResponse } from '@/api/tags';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { ApiClientError } from '@/lib/api';
import { toFiniteInt } from '@/lib/formUtils';

const INDEXER_TAB_IDS = ['indexers', 'prowlarr', 'automation'] as const;
const activeTab = useSettingsTab<'indexers' | 'prowlarr' | 'automation'>(
  () => INDEXER_TAB_IDS,
  'indexers',
);
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const indexers = ref<IndexerResponse[]>([]);
const downloadClients = ref<DownloadClientResponse[]>([]);
const clientsLoaded = ref(false);
const tags = ref<TagResponse[]>([]);
const prowlarrConfig = ref<ProwlarrConfigResponse | null>(null);
const prowlarrLoadError = ref('');
const automationLoaded = ref(false);
const automationLoadError = ref('');
let loadSeq = 0;

const tagNameMap = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const t of tags.value) map[String(t.id)] = t.name;
  return map;
});

const idxModalOpen = ref(false);
const idxEditing = ref<IndexerResponse | null>(null);

const deleteTarget = ref<{ id: string; label: string } | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function requestDelete(target: { id: string; label: string }): void {
  deleteError.value = null;
  deleteTarget.value = target;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

const savingSearchAuto = ref(false);
const searchAuto = reactive<SearchAutoForm>({
  rss_sync_interval_minutes: 15,
  missing_upgrade_sweep_interval_minutes: 60,
  sweep_batch_size: 25,
  sweep_cooldown_hours: 24,
  max_auto_grabs_per_hour: 10,
  propers_repacks_policy: 'prefer_and_upgrade',
  auto_search_on_add: true,
  broadcast_pre_air_guard_enabled: true,
  sequel_warmup_enabled: false,
});

const tabs = computed(() => [
  { id: 'indexers', label: 'Indexers', count: indexers.value.length },
  { id: 'prowlarr', label: 'Prowlarr Sync' },
  { id: 'automation', label: 'Search & RSS' },
]);

async function loadAll(): Promise<void> {
  const seq = ++loadSeq;
  loading.value = true;
  error.value = '';
  prowlarrLoadError.value = '';
  automationLoadError.value = '';
  try {
    const [idxRes, clientsRes, prowRes, autoRes, tagsRes] = await Promise.allSettled([
      listIndexers(),
      listDownloadClients(),
      getProwlarrConfig(),
      getAutomationSettings(),
      listTags(),
    ]);
    if (seq !== loadSeq) return;

    if (idxRes.status === 'fulfilled') {
      indexers.value = idxRes.value;
    } else {
      error.value =
        idxRes.reason instanceof ApiClientError
          ? idxRes.reason.message
          : 'Failed to load indexer settings.';
    }

    if (clientsRes.status === 'fulfilled') {
      downloadClients.value = clientsRes.value;
      clientsLoaded.value = true;
    } else {
      clientsLoaded.value = false;
    }

    if (tagsRes.status === 'fulfilled') {
      tags.value = tagsRes.value;
    }

    if (prowRes.status === 'fulfilled') {
      prowlarrConfig.value = prowRes.value;
      prowlarrLoadError.value = '';
    } else {
      prowlarrLoadError.value =
        prowRes.reason instanceof ApiClientError
          ? prowRes.reason.message
          : 'Failed to load Prowlarr configuration.';
    }

    if (autoRes.status === 'fulfilled') {
      const auto = autoRes.value;
      automationLoaded.value = true;
      searchAuto.rss_sync_interval_minutes = auto.rss_sync_interval_minutes;
      searchAuto.missing_upgrade_sweep_interval_minutes = auto.missing_upgrade_sweep_interval_minutes;
      searchAuto.sweep_batch_size = auto.sweep_batch_size ?? 25;
      searchAuto.sweep_cooldown_hours = auto.sweep_cooldown_hours ?? 24;
      searchAuto.max_auto_grabs_per_hour = auto.max_auto_grabs_per_hour ?? 20;
      searchAuto.propers_repacks_policy = (auto.propers_repacks_policy ?? 'prefer_and_upgrade') as SearchAutoForm['propers_repacks_policy'];
      searchAuto.auto_search_on_add = auto.auto_search_on_add;
      searchAuto.broadcast_pre_air_guard_enabled = auto.broadcast_pre_air_guard_enabled ?? true;
      searchAuto.sequel_warmup_enabled = auto.sequel_warmup_enabled ?? false;
    } else {
      automationLoaded.value = false;
      automationLoadError.value =
        autoRes.reason instanceof ApiClientError
          ? autoRes.reason.message
          : 'Failed to load search automation settings.';
    }
  } finally {
    if (seq === loadSeq) loading.value = false;
  }
}

async function handleSaveSearchAuto(): Promise<void> {
  if (savingSearchAuto.value || !automationLoaded.value) return;
  savingSearchAuto.value = true;
  error.value = '';
  feedback.value = '';
  try {
    // Always re-fetch fresh automation settings immediately before saving so edits made in
    // other tabs (e.g. Cross-Seed webhook/API key or protocol preference) are never clobbered.
    const current = await getAutomationSettings();
    const saved = await putAutomationSettings({
      ...current,
      rss_sync_interval_minutes: toFiniteInt(searchAuto.rss_sync_interval_minutes, 15, { min: 5, max: 1440 }),
      missing_upgrade_sweep_interval_minutes: toFiniteInt(
        searchAuto.missing_upgrade_sweep_interval_minutes,
        360,
        { min: 15, max: 10080 },
      ),
      sweep_batch_size: toFiniteInt(searchAuto.sweep_batch_size, 25, { min: 1, max: 500 }),
      sweep_cooldown_hours: toFiniteInt(searchAuto.sweep_cooldown_hours, 24, { min: 0, max: 720 }),
      max_auto_grabs_per_hour: toFiniteInt(searchAuto.max_auto_grabs_per_hour, 20, { min: 0, max: 1000 }),
      propers_repacks_policy: searchAuto.propers_repacks_policy,
      auto_search_on_add: searchAuto.auto_search_on_add,
      broadcast_pre_air_guard_enabled: searchAuto.broadcast_pre_air_guard_enabled,
      sequel_warmup_enabled: searchAuto.sequel_warmup_enabled,
      cross_seed_api_key: null,
    });
    searchAuto.rss_sync_interval_minutes = saved.rss_sync_interval_minutes;
    searchAuto.missing_upgrade_sweep_interval_minutes = saved.missing_upgrade_sweep_interval_minutes;
    searchAuto.sweep_batch_size = saved.sweep_batch_size ?? 25;
    searchAuto.sweep_cooldown_hours = saved.sweep_cooldown_hours ?? 24;
    searchAuto.max_auto_grabs_per_hour = saved.max_auto_grabs_per_hour ?? 20;
    searchAuto.propers_repacks_policy = (saved.propers_repacks_policy ?? 'prefer_and_upgrade') as SearchAutoForm['propers_repacks_policy'];
    searchAuto.auto_search_on_add = saved.auto_search_on_add;
    searchAuto.broadcast_pre_air_guard_enabled = saved.broadcast_pre_air_guard_enabled ?? true;
    searchAuto.sequel_warmup_enabled = saved.sequel_warmup_enabled ?? false;
    feedback.value = 'Search & RSS automation settings saved.';
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save search automation settings.';
  } finally {
    savingSearchAuto.value = false;
  }
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    await deleteIndexer(deleteTarget.value.id);
    closeDeleteModal();
    await loadAll();
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Delete failed.';
  } finally {
    deleting.value = false;
  }
}

onMounted(() => void loadAll());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Configure Newznab/Torznab indexers, Prowlarr sync, and RSS/search automation.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Indexers sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading indexers…</div>

    <IndexersListTab
      v-else-if="activeTab === 'indexers'"
      :indexers="indexers"
      :download-clients="clientsLoaded ? downloadClients : undefined"
      :tag-name-map="tagNameMap"
      @add="idxEditing = null; idxModalOpen = true"
      @edit="idxEditing = $event; idxModalOpen = true"
      @delete="requestDelete({ id: String($event.id), label: $event.name })"
      @reload="loadAll()"
      @feedback="feedback = $event"
      @error="error = $event"
    />

    <ProwlarrSyncTab
      v-else-if="activeTab === 'prowlarr'"
      v-model:config="prowlarrConfig"
      :load-error="prowlarrLoadError"
      @feedback="feedback = $event"
      @error="error = $event"
    />

    <SearchAutomationTab
      v-else
      :form="searchAuto"
      :saving="savingSearchAuto"
      :disabled="!automationLoaded"
      :load-error="automationLoadError"
      @save="handleSaveSearchAuto"
    />

    <IndexerFormModal
      :open="idxModalOpen"
      :editing="idxEditing"
      :download-clients="downloadClients"
      :tags="tags"
      @close="idxModalOpen = false"
      @saved="loadAll()"
    />

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Confirm Deletion"
      :message="deleteTarget ? `Delete '${deleteTarget.label}'?` : null"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>

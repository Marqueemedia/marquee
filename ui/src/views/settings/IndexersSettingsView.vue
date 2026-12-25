<script setup lang="ts">
/**
 * Indexers and release-filtering settings view (`/settings/indexers`).
 *
 * Coordinates Indexers, Prowlarr Sync, Release Profiles, Delay Profiles, and Search Automation
 * tabs along with indexer and delay-profile form modals. Route requires `system.settings`.
 */
import { computed, onMounted, reactive, ref } from 'vue';
import { CheckCircle2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import DelayProfileFormModal from '@/components/settings/DelayProfileFormModal.vue';
import IndexerFormModal from '@/components/settings/IndexerFormModal.vue';
import DelayProfilesTab from '@/components/settings/indexers/DelayProfilesTab.vue';
import IndexersListTab from '@/components/settings/indexers/IndexersListTab.vue';
import ProwlarrSyncTab from '@/components/settings/indexers/ProwlarrSyncTab.vue';
import ReleaseProfilesTab from '@/components/settings/indexers/ReleaseProfilesTab.vue';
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
  deleteDelayProfile,
  deleteReleaseProfile,
  listDelayProfiles,
  listReleaseProfiles,
  type DelayProfileResponse,
  type ReleaseProfileResponse,
} from '@/api/quality';
import {
  getAutomationSettings,
  putAutomationSettings,
  type AutomationSettingsDto,
} from '@/api/settings';
import { listTags, type TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import { toFiniteInt } from '@/lib/formUtils';

const activeTab = ref<'indexers' | 'prowlarr' | 'release' | 'delay' | 'automation'>('indexers');
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const indexers = ref<IndexerResponse[]>([]);
const downloadClients = ref<DownloadClientResponse[]>([]);
const releaseProfiles = ref<ReleaseProfileResponse[]>([]);
const delayProfiles = ref<DelayProfileResponse[]>([]);
const tags = ref<TagResponse[]>([]);
const prowlarrConfig = ref<ProwlarrConfigResponse | null>(null);

const tagNameMap = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const t of tags.value) map[String(t.id)] = t.name;
  return map;
});

const idxModalOpen = ref(false);
const idxEditing = ref<IndexerResponse | null>(null);
const dpModalOpen = ref(false);
const dpEditing = ref<DelayProfileResponse | null>(null);
const savingProtocolPref = ref(false);

const deleteTarget = ref<{ kind: 'indexer' | 'rp' | 'dp'; id: string; label: string } | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function requestDelete(target: { kind: 'indexer' | 'rp' | 'dp'; id: string; label: string }): void {
  deleteError.value = null;
  deleteTarget.value = target;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

const automationBase = ref<AutomationSettingsDto | null>(null);
const savingSearchAuto = ref(false);
const searchAuto = reactive<SearchAutoForm>({
  rss_sync_interval_minutes: 15,
  missing_upgrade_sweep_interval_minutes: 60,
  sweep_batch_size: 25,
  sweep_cooldown_hours: 24,
  max_auto_grabs_per_hour: 10,
  protocol_preference: 'none',
  propers_repacks_policy: 'prefer_and_upgrade',
  auto_search_on_add: true,
  broadcast_pre_air_guard_enabled: true,
});

const tabs = computed(() => [
  { id: 'indexers', label: 'Indexers', count: indexers.value.length },
  { id: 'prowlarr', label: 'Prowlarr Sync' },
  { id: 'release', label: 'Release Profiles', count: releaseProfiles.value.length },
  { id: 'delay', label: 'Delay Profiles', count: delayProfiles.value.length },
  { id: 'automation', label: 'Search & Automation' },
]);

async function loadAll(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [idx, rp, dp, clients, prow, auto, tagList] = await Promise.all([
      listIndexers(),
      listReleaseProfiles(),
      listDelayProfiles(),
      listDownloadClients().catch(() => [] as DownloadClientResponse[]),
      getProwlarrConfig().catch(() => null),
      getAutomationSettings().catch(() => null),
      listTags().catch(() => [] as TagResponse[]),
    ]);
    indexers.value = idx;
    releaseProfiles.value = rp;
    delayProfiles.value = dp;
    downloadClients.value = clients;
    tags.value = tagList;
    if (prow) prowlarrConfig.value = prow;
    if (auto) {
      automationBase.value = auto;
      searchAuto.rss_sync_interval_minutes = auto.rss_sync_interval_minutes;
      searchAuto.missing_upgrade_sweep_interval_minutes = auto.missing_upgrade_sweep_interval_minutes;
      searchAuto.sweep_batch_size = auto.sweep_batch_size ?? 25;
      searchAuto.sweep_cooldown_hours = auto.sweep_cooldown_hours ?? 24;
      searchAuto.max_auto_grabs_per_hour = auto.max_auto_grabs_per_hour ?? 20;
      searchAuto.protocol_preference = auto.protocol_preference ?? 'none';
      searchAuto.propers_repacks_policy = (auto.propers_repacks_policy ?? 'prefer_and_upgrade') as SearchAutoForm['propers_repacks_policy'];
      searchAuto.auto_search_on_add = auto.auto_search_on_add;
      searchAuto.broadcast_pre_air_guard_enabled = auto.broadcast_pre_air_guard_enabled ?? true;
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load indexer settings.';
  } finally {
    loading.value = false;
  }
}

async function handleSaveSearchAuto(): Promise<void> {
  savingSearchAuto.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const current = automationBase.value ?? (await getAutomationSettings());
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
      protocol_preference: searchAuto.protocol_preference,
      propers_repacks_policy: searchAuto.propers_repacks_policy,
      auto_search_on_add: searchAuto.auto_search_on_add,
      broadcast_pre_air_guard_enabled: searchAuto.broadcast_pre_air_guard_enabled,
      cross_seed_api_key: null,
    });
    automationBase.value = saved;
    feedback.value = 'Search & RSS automation settings saved.';
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save search automation settings.';
  } finally {
    savingSearchAuto.value = false;
  }
}

async function handleSaveProtocolPreference(): Promise<void> {
  savingProtocolPref.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const current = automationBase.value ?? (await getAutomationSettings());
    const saved = await putAutomationSettings({
      ...current,
      protocol_preference: searchAuto.protocol_preference,
      cross_seed_api_key: null,
    });
    automationBase.value = saved;
    feedback.value = 'Global protocol preference saved.';
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save protocol preference.';
  } finally {
    savingProtocolPref.value = false;
  }
}

function onSavedWithMessage(message: string): void {
  feedback.value = message;
  void loadAll();
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    const { kind, id } = deleteTarget.value;
    if (kind === 'indexer') await deleteIndexer(id);
    else if (kind === 'rp') await deleteReleaseProfile(id);
    else await deleteDelayProfile(id);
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
      Configure Newznab/Torznab indexers, Prowlarr sync, release &amp; delay profiles, and RSS/search automation.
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
      :download-clients="downloadClients"
      :tag-name-map="tagNameMap"
      @add="idxEditing = null; idxModalOpen = true"
      @edit="idxEditing = $event; idxModalOpen = true"
      @delete="requestDelete({ kind: 'indexer', id: String($event.id), label: $event.name })"
      @reload="loadAll()"
      @feedback="feedback = $event"
      @error="error = $event"
    />

    <ProwlarrSyncTab
      v-else-if="activeTab === 'prowlarr'"
      v-model:config="prowlarrConfig"
      @feedback="feedback = $event"
      @error="error = $event"
    />

    <ReleaseProfilesTab
      v-else-if="activeTab === 'release'"
      :release-profiles="releaseProfiles"
      :indexers="indexers"
      :tags="tags"
      :tag-name-map="tagNameMap"
      @delete="requestDelete({ kind: 'rp', id: String($event.id), label: $event.name })"
      @saved="onSavedWithMessage"
    />

    <DelayProfilesTab
      v-else-if="activeTab === 'delay'"
      v-model:protocol-preference="searchAuto.protocol_preference"
      :delay-profiles="delayProfiles"
      :tag-name-map="tagNameMap"
      :saving-protocol-pref="savingProtocolPref"
      @save-protocol-preference="handleSaveProtocolPreference"
      @create="dpEditing = null; dpModalOpen = true"
      @edit="dpEditing = $event; dpModalOpen = true"
      @delete="requestDelete({ kind: 'dp', id: String($event.id), label: $event.name })"
    />

    <SearchAutomationTab
      v-else
      :form="searchAuto"
      :saving="savingSearchAuto"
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

    <DelayProfileFormModal
      :open="dpModalOpen"
      :editing="dpEditing"
      :tags="tags"
      @close="dpModalOpen = false"
      @saved="onSavedWithMessage"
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

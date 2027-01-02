<script setup lang="ts">
/**
 * Quality & Profiles settings view (`/settings/quality`).
 *
 * Media-first layout with top-level `Movies`, `TV & Daily`, `Anime`, `Community Sync`, and
 * `Advanced Rules` (sub-tabs: Custom Formats, Global Size Table, Release & Delay). Preserves
 * legacy `?tab=profiles|formats|definitions|rules` deep links. Route requires `system.settings`.
 */
import { computed, defineAsyncComponent, inject, onMounted, ref, watch } from 'vue';
import { routeLocationKey, routerKey } from 'vue-router';
import { ArrowLeft, CheckCircle2, RefreshCw } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import CustomFormatsTab from '@/components/quality/CustomFormatsTab.vue';
import CreateProfileModal from '@/components/quality/editor/CreateProfileModal.vue';
import {
  defaultSimpleConfigForMedia,
  ensureSimpleCatalog,
} from '@/components/quality/editor/presets';
import QualityProfileEditor from '@/components/quality/QualityProfileEditor.vue';
import ReleaseAndDelayTab from '@/components/quality/ReleaseAndDelayTab.vue';
import SavedProfilesTab from '@/components/quality/SavedProfilesTab.vue';
import ScopedCommunityImportModal from '@/components/quality/sync/ScopedCommunityImportModal.vue';
import { listIndexers, type IndexerResponse } from '@/api/acquisition';
import {
  cloneProfileToAdvanced,
  deleteCustomFormat,
  deleteQualityProfile,
  listCustomFormats,
  listDelayProfiles,
  listQualityDefinitions,
  listQualityProfiles,
  listReleaseProfiles,
  listSyncSources,
  seedAnimeQualityProfiles,
  updateQualityProfile,
  type CustomFormatResponse,
  type DelayProfileResponse,
  type QualityDefinitionResponse,
  type QualityProfileResponse,
  type ReleaseProfileResponse,
  type SyncSourceWithPolicy,
} from '@/api/quality';
import { getAutomationSettings, type AutomationSettingsDto } from '@/api/settings';
import { listTags, type TagResponse } from '@/api/tags';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { ApiClientError } from '@/lib/api';

const CommunitySyncTab = defineAsyncComponent(
  () => import('@/components/quality/CommunitySyncTab.vue'),
);
const FileSizeLimitsTab = defineAsyncComponent(
  () => import('@/components/quality/FileSizeLimitsTab.vue'),
);

const QUALITY_TAB_IDS = ['movies', 'tv', 'anime', 'sync', 'advanced'] as const;
type QualityTabId = (typeof QUALITY_TAB_IDS)[number];
type AdvancedSubTabId = 'formats' | 'definitions' | 'rules';

const route = inject(routeLocationKey, null);
const router = inject(routerKey, null);

const activeTab = useSettingsTab<QualityTabId>(() => QUALITY_TAB_IDS, 'movies');
const advancedSubTab = ref<AdvancedSubTabId>('formats');
const editingProfileId = ref<string | null>(null);
const createModalOpen = ref(false);
const createMode = ref<'simple' | 'advanced'>('simple');
const importModalOpen = ref(false);
const seedingAnime = ref(false);
const loading = ref(true);
const error = ref('');
const feedback = ref('');
let loadSeq = 0;

function safeReplaceTab(next: QualityTabId): void {
  if (!router || !route || route.query.tab === next) return;
  try {
    void Promise.resolve(router.replace({ query: { ...route.query, tab: next } })).catch(() => {
      // Ignore navigation duplication or minimal router stub rejections.
    });
  } catch {
    // Ignore synchronous rejections from minimal router stubs.
  }
}

function normalizeLegacyTabParam(): void {
  if (!route) return;
  const raw = typeof route.query.tab === 'string' ? route.query.tab : '';
  if (raw === 'profiles') {
    activeTab.value = 'movies';
    safeReplaceTab('movies');
  } else if (raw === 'formats' || raw === 'definitions' || raw === 'rules') {
    advancedSubTab.value = raw;
    activeTab.value = 'advanced';
    safeReplaceTab('advanced');
  }
}

if (route) {
  watch(() => route.query.tab, normalizeLegacyTabParam, { immediate: true });
}

const profiles = ref<QualityProfileResponse[]>([]);
const formats = ref<CustomFormatResponse[]>([]);
const definitions = ref<QualityDefinitionResponse[]>([]);
const syncSources = ref<SyncSourceWithPolicy[]>([]);
const releaseProfiles = ref<ReleaseProfileResponse[]>([]);
const delayProfiles = ref<DelayProfileResponse[]>([]);
const indexers = ref<IndexerResponse[]>([]);
const tags = ref<TagResponse[]>([]);
const automation = ref<AutomationSettingsDto | null>(null);

const togglingModeId = ref<string | null>(null);
const cloningProfileId = ref<string | null>(null);
const pendingModeToggle = ref<QualityProfileResponse | null>(null);
const modeToggleError = ref<string | null>(null);

const deleteTarget = ref<{ kind: 'profile' | 'format'; id: string; label: string } | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

const movieProfiles = computed(() =>
  profiles.value.filter((p) => p.media_type === 'movie' || p.media_type === 'any'),
);
const tvProfiles = computed(() =>
  profiles.value.filter((p) => p.media_type === 'series' || p.media_type === 'any'),
);
const animeProfiles = computed(() =>
  profiles.value.filter((p) => p.media_type === 'anime'),
);

const isMediaTab = computed(
  () => activeTab.value === 'movies' || activeTab.value === 'tv' || activeTab.value === 'anime',
);

const activeMediaScope = computed<'movie' | 'series' | 'anime'>(() =>
  activeTab.value === 'anime' ? 'anime' : activeTab.value === 'tv' ? 'series' : 'movie',
);

const activeScopeProfiles = computed(() =>
  activeTab.value === 'anime'
    ? animeProfiles.value
    : activeTab.value === 'tv'
      ? tvProfiles.value
      : movieProfiles.value,
);

const activeScopeLabel = computed(() =>
  activeTab.value === 'anime' ? 'Anime' : activeTab.value === 'tv' ? 'TV & Daily' : 'Movies',
);

const editingProfile = computed(() =>
  editingProfileId.value
    ? profiles.value.find((p) => String(p.id) === editingProfileId.value) ?? null
    : null,
);
const editingMode = computed<'simple' | 'advanced'>(() =>
  editingProfile.value?.mode === 'simple' ? 'simple' : 'advanced',
);

const tabs = computed(() => [
  { id: 'movies', label: 'Movies', count: movieProfiles.value.length },
  { id: 'tv', label: 'TV & Daily', count: tvProfiles.value.length },
  { id: 'anime', label: 'Anime', count: animeProfiles.value.length },
  { id: 'sync', label: 'Community Sync', count: syncSources.value.length },
  {
    id: 'advanced',
    label: 'Advanced Rules',
    count: formats.value.length + releaseProfiles.value.length + delayProfiles.value.length,
  },
]);

const advancedTabs = computed(() => [
  { id: 'formats', label: 'Custom Formats', count: formats.value.length },
  { id: 'definitions', label: 'Global Size Table', count: definitions.value.length },
  {
    id: 'rules',
    label: 'Release & Delay',
    count: releaseProfiles.value.length + delayProfiles.value.length,
  },
]);

watch(activeTab, () => {
  editingProfileId.value = null;
});

function showNotice(msg: string): void {
  error.value = '';
  feedback.value = msg;
}

function showError(msg: string): void {
  feedback.value = '';
  error.value = msg;
}

function openCreateModal(mode: 'simple' | 'advanced'): void {
  createMode.value = mode;
  createModalOpen.value = true;
}

function openProfileEditor(p: QualityProfileResponse): void {
  editingProfileId.value = String(p.id);
  if (!isMediaTab.value) {
    activeTab.value = p.media_type === 'anime' ? 'anime' : p.media_type === 'series' ? 'tv' : 'movies';
  }
}

function openGlobalSizeTable(): void {
  advancedSubTab.value = 'definitions';
  activeTab.value = 'advanced';
}

async function onProfileCreated(id: string, name: string): Promise<void> {
  createModalOpen.value = false;
  showNotice(`Created "${name}".`);
  await loadAll();
  const created = profiles.value.find((p) => String(p.id) === id);
  if (created) {
    activeTab.value =
      created.media_type === 'anime' ? 'anime' : created.media_type === 'series' ? 'tv' : 'movies';
  }
  editingProfileId.value = id;
}

async function handleSeedAnime(): Promise<void> {
  if (seedingAnime.value) return;
  seedingAnime.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const created = await seedAnimeQualityProfiles();
    showNotice(
      created.length > 0
        ? `Enabled recommended Anime profiles (${created.length} available).`
        : 'Recommended Anime profiles are already installed.',
    );
    await loadAll();
  } catch (err) {
    showError(
      err instanceof ApiClientError ? err.message : 'Failed to enable recommended Anime profiles.',
    );
  } finally {
    seedingAnime.value = false;
  }
}

function requestDelete(target: { kind: 'profile' | 'format'; id: string; label: string }): void {
  deleteError.value = null;
  deleteTarget.value = target;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

async function loadAll(): Promise<void> {
  const seq = ++loadSeq;
  loading.value = true;
  error.value = '';
  try {
    const [p, f, d, s, rp, dp, idx, tagList, auto] = await Promise.all([
      listQualityProfiles(),
      listCustomFormats(),
      listQualityDefinitions(),
      listSyncSources(),
      listReleaseProfiles().catch(() => [] as ReleaseProfileResponse[]),
      listDelayProfiles().catch(() => [] as DelayProfileResponse[]),
      listIndexers().catch(() => [] as IndexerResponse[]),
      listTags().catch(() => [] as TagResponse[]),
      getAutomationSettings().catch(() => null),
      ensureSimpleCatalog(),
    ]);
    if (seq !== loadSeq) return;
    profiles.value = p;
    formats.value = f;
    definitions.value = d;
    syncSources.value = s;
    releaseProfiles.value = rp;
    delayProfiles.value = dp;
    indexers.value = idx;
    tags.value = tagList;
    automation.value = auto;
    if (editingProfileId.value && !p.some((item) => String(item.id) === editingProfileId.value)) {
      editingProfileId.value = null;
    }
  } catch (err) {
    if (seq !== loadSeq) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load quality settings.';
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

function requestToggleProfileMode(p: QualityProfileResponse): void {
  modeToggleError.value = null;
  pendingModeToggle.value = p;
}

async function handleCloneToAdvanced(p: QualityProfileResponse): Promise<void> {
  if (cloningProfileId.value) return;
  cloningProfileId.value = String(p.id);
  error.value = '';
  feedback.value = '';
  try {
    const cloned = await cloneProfileToAdvanced(String(p.id));
    showNotice(
      `Cloned "${p.name}" to Advanced profile "${cloned.name}" with translated Custom Formats.`,
    );
    await loadAll();
    openProfileEditor(cloned);
  } catch (err) {
    showError(
      err instanceof ApiClientError ? err.message : 'Failed to clone profile to Advanced Mode.',
    );
  } finally {
    cloningProfileId.value = null;
  }
}

async function confirmToggleProfileMode(): Promise<void> {
  if (!pendingModeToggle.value) return;
  const p = pendingModeToggle.value;
  modeToggleError.value = null;
  const ok = await toggleProfileMode(p);
  if (ok) {
    pendingModeToggle.value = null;
  }
}

async function toggleProfileMode(p: QualityProfileResponse): Promise<boolean> {
  togglingModeId.value = String(p.id);
  error.value = '';
  feedback.value = '';
  const nextMode = p.mode === 'simple' ? 'advanced' : 'simple';
  try {
    const baseSimple = defaultSimpleConfigForMedia(p.media_type, true);
    await updateQualityProfile(String(p.id), {
      name: p.name,
      default_label: p.default_label ?? null,
      media_type: p.media_type,
      mode: nextMode,
      language: p.language || 'any',
      upgrade_allowed: p.upgrade_allowed,
      cutoff_quality: p.cutoff_quality,
      min_format_score: p.min_format_score,
      cutoff_format_score: p.cutoff_format_score,
      min_upgrade_increment: p.min_upgrade_increment,
      qualities: p.qualities,
      format_scores: p.format_scores,
      simple_config:
        nextMode === 'simple'
          ? {
              ...baseSimple,
              ...(p.simple_config ?? {}),
              enabled: true,
              avoid_groups: p.simple_config?.avoid_groups ?? [],
              prefer_groups: p.simple_config?.prefer_groups ?? [],
            }
          : null,
    });
    showNotice(
      `Switched "${p.name}" to ${nextMode === 'simple' ? 'Simple Mode' : 'Advanced (TRaSH / Profilarr)'}.`,
    );
    await loadAll();
    return true;
  } catch (err) {
    modeToggleError.value =
      err instanceof ApiClientError ? err.message : 'Failed to switch profile mode.';
    return false;
  } finally {
    togglingModeId.value = null;
  }
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    const { kind, id, label } = deleteTarget.value;
    if (kind === 'profile') {
      await deleteQualityProfile(id);
      if (editingProfileId.value === id) editingProfileId.value = null;
    } else {
      await deleteCustomFormat(id);
    }
    closeDeleteModal();
    showNotice(`Deleted "${label}".`);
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
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-sm text-muted">
        Manage Movie, TV &amp; Daily, and Anime quality profiles, 1-click TRaSH / Dictionarry imports, and advanced rules.
      </p>
      <button type="button" class="btn btn-sm" :disabled="loading" @click="loadAll">
        <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loading }" />
        <span>Refresh</span>
      </button>
    </div>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Quality sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading && profiles.length === 0" class="py-10 text-center text-xs font-mono text-muted">
      Loading quality configuration…
    </div>

    <template v-else-if="isMediaTab">
      <div v-if="editingProfile" class="space-y-4">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <button type="button" class="btn btn-sm" @click="editingProfileId = null">
            <ArrowLeft class="h-3.5 w-3.5" />
            <span>Back to {{ activeScopeLabel }}</span>
          </button>
          <span
            class="chip"
            :class="editingMode === 'simple' ? 'text-ok' : 'text-info'"
          >
            {{ editingMode === 'simple' ? 'SIMPLE LIFECYCLE MODE' : 'TRASH / ADVANCED MODE' }}
          </span>
        </div>

        <QualityProfileEditor
          :mode="editingMode"
          :profiles="activeScopeProfiles"
          :formats="formats"
          :definitions="definitions"
          :initial-profile-id="editingProfileId"
          :locked-media-type="activeMediaScope"
          @reload="loadAll"
          @open-sync="activeTab = 'sync'"
          @open-size-limits="openGlobalSizeTable"
          @definitions-updated="(defs) => { definitions = defs }"
          @notify="showNotice"
          @error="showError"
        />
      </div>

      <SavedProfilesTab
        v-else
        :profiles="activeScopeProfiles"
        :media-scope="activeMediaScope"
        :toggling-mode-id="togglingModeId"
        :cloning-profile-id="cloningProfileId"
        :seeding-anime="seedingAnime"
        @create="openCreateModal"
        @import-community="importModalOpen = true"
        @seed-anime="handleSeedAnime"
        @edit="openProfileEditor"
        @clone-to-advanced="handleCloneToAdvanced"
        @toggle-mode="requestToggleProfileMode"
        @delete-profile="(p) => requestDelete({ kind: 'profile', id: String(p.id), label: p.name })"
      />
    </template>

    <CommunitySyncTab
      v-else-if="activeTab === 'sync'"
      :sync-sources="syncSources"
      @reload="loadAll"
      @notify="showNotice"
      @error="showError"
    />

    <div v-else class="space-y-4">
      <PageTabs v-model="advancedSubTab" :tabs="advancedTabs" aria-label="Advanced rules sections" />

      <CustomFormatsTab
        v-if="advancedSubTab === 'formats'"
        :formats="formats"
        @reload="loadAll"
        @notify="showNotice"
        @delete-format="(cf) => requestDelete({ kind: 'format', id: String(cf.id), label: cf.name })"
      />

      <FileSizeLimitsTab
        v-else-if="advancedSubTab === 'definitions'"
        :definitions="definitions"
        @updated="definitions = $event"
        @notify="showNotice"
        @error="showError"
      />

      <ReleaseAndDelayTab
        v-else
        :release-profiles="releaseProfiles"
        :delay-profiles="delayProfiles"
        :indexers="indexers"
        :tags="tags"
        :automation="automation"
        @update:automation="automation = $event"
        @reload="loadAll"
        @notify="showNotice"
        @error="showError"
      />
    </div>

    <CreateProfileModal
      :open="createModalOpen"
      :mode="createMode"
      :locked-media-type="isMediaTab ? activeMediaScope : null"
      @close="createModalOpen = false"
      @created="onProfileCreated"
      @error="showError"
    />

    <ScopedCommunityImportModal
      :open="importModalOpen"
      :media-type="activeMediaScope"
      @close="importModalOpen = false"
      @imported="loadAll"
      @notify="showNotice"
      @error="showError"
    />

    <ConfirmModal
      :open="Boolean(pendingModeToggle)"
      :title="pendingModeToggle?.mode === 'simple' ? 'Convert Profile to Advanced Mode?' : 'Convert Profile to Simple Mode?'"
      :message="
        pendingModeToggle?.mode === 'simple'
          ? `Convert '${pendingModeToggle?.name ?? ''}' from Simple Lifecycle Mode to Advanced (TRaSH / Profilarr) Mode? Simple mode preferences will be cleared. Tip: use 'Clone to Advanced' to keep the original Simple profile and translate its rules into Custom Formats.`
          : `Switch '${pendingModeToggle?.name ?? ''}' to Simple Lifecycle Mode? Custom Format scores on this profile will remain dormant while Simple Mode rules drive scoring.`
      "
      :confirm-label="pendingModeToggle?.mode === 'simple' ? 'Convert to Advanced' : 'Convert to Simple'"
      :danger="pendingModeToggle?.mode === 'simple'"
      :busy="togglingModeId !== null"
      :error="modeToggleError"
      @close="pendingModeToggle = null; modeToggleError = null"
      @confirm="confirmToggleProfileMode"
    />

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Confirm Delete"
      :message="`Delete '${deleteTarget?.label ?? ''}'?`"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>

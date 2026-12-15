<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { CheckCircle2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import BulkOrganizeTab from '@/components/settings/media-management/BulkOrganizeTab.vue';
import FileHygieneTab from '@/components/settings/media-management/FileHygieneTab.vue';
import ImportExclusionsTab from '@/components/settings/media-management/ImportExclusionsTab.vue';
import ImportingSafetyTab from '@/components/settings/media-management/ImportingSafetyTab.vue';
import NamingTemplatesTab from '@/components/settings/media-management/NamingTemplatesTab.vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import {
  cleanupRecycleBin,
  getHygienePolicy,
  getMediaManagementConfig,
  getNamingReference,
  listImportExclusions,
  previewNaming,
  putHygienePolicy,
  putMediaManagementConfig,
  type HygienePolicy,
  type ImportExclusionResponse,
  type MediaManagementConfig,
  type NamingPresetsResponse,
  type NamingPreviewSet,
  type TokenDoc,
} from '@/api/mediaManagement';
import {
  getAutomationSettings,
  putAutomationSettings,
  type AutomationSettingsDto,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';
import { toFiniteInt } from '@/lib/formUtils';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';

const PRESET_LABELS: Record<'trash' | 'plex' | 'jellyfin', string> = {
  trash: 'TRaSH Recommended',
  plex: 'Plex Standard',
  jellyfin: 'Jellyfin / Emby',
};

const auth = useAuthStore();
const jobsStore = useJobsStore();

const activeTab = ref<'naming' | 'importing' | 'hygiene' | 'organize' | 'exclusions'>('naming');
const loading = ref(true);
const saving = ref(false);
const error = ref('');
const feedback = ref('');

const config = ref<MediaManagementConfig | null>(null);
const savedConfigSnapshot = ref('');
const automationBase = ref<AutomationSettingsDto | null>(null);
const warnOnCopyFallback = ref(true);
const hygiene = ref<HygienePolicy | null>(null);
const blockedExtText = ref('');
const extraExtText = ref('');
const preview = ref<NamingPreviewSet | null>(null);
const tokens = ref<TokenDoc[]>([]);
const presets = ref<NamingPresetsResponse | null>(null);
const ffprobeAvailable = ref(false);
const readOnlyEnvLocked = ref(false);
const exclusions = ref<ImportExclusionResponse[]>([]);
const libraries = ref<LibraryResponse[]>([]);

const confirmCleanupOpen = ref(false);
const cleaningRecycleBin = ref(false);
const cleanupError = ref<string | null>(null);

let previewTimer: ReturnType<typeof setTimeout> | null = null;
let namingPreviewSeq = 0;

const hasRecycleBin = computed(() => Boolean(config.value?.recycle_bin_path?.trim()));
const isReadOnlyEffective = computed(() =>
  Boolean(readOnlyEnvLocked.value || config.value?.read_only_mode),
);

const isNamingDirty = computed(() => {
  if (!config.value || !savedConfigSnapshot.value) return false;
  return JSON.stringify(config.value) !== savedConfigSnapshot.value;
});

const isImportingDirty = computed(() => {
  if (!config.value || !savedConfigSnapshot.value) return false;
  const savedExtra = config.value.extra_file_extensions.join(', ');
  const warnChanged =
    automationBase.value !== null &&
    warnOnCopyFallback.value !== automationBase.value.warn_on_copy_fallback;
  return (
    JSON.stringify(config.value) !== savedConfigSnapshot.value ||
    extraExtText.value !== savedExtra ||
    warnChanged
  );
});

const tabs = computed(() => [
  { id: 'naming', label: 'Naming & Folders' },
  { id: 'importing', label: 'Importing & Safety' },
  { id: 'hygiene', label: 'File Hygiene' },
  { id: 'organize', label: 'Bulk Organize' },
  { id: 'exclusions', label: 'Import Exclusions', count: exclusions.value.length },
]);

async function loadAll(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [cfg, hyg, exc, libs, auto, namingRef] = await Promise.all([
      getMediaManagementConfig(),
      getHygienePolicy(),
      listImportExclusions({ page: 1, page_size: 100 }),
      listLibraries(),
      getAutomationSettings().catch(() => null),
      getNamingReference().catch(() => null),
    ]);
    config.value = cfg;
    savedConfigSnapshot.value = JSON.stringify(cfg);
    extraExtText.value = cfg.extra_file_extensions.join(', ');
    if (auto) {
      automationBase.value = auto;
      warnOnCopyFallback.value = Boolean(auto.warn_on_copy_fallback);
    }
    if (namingRef) {
      tokens.value = namingRef.tokens;
      presets.value = namingRef.presets;
      ffprobeAvailable.value = namingRef.ffprobe_available;
      readOnlyEnvLocked.value = namingRef.read_only_env_locked;
    }
    hygiene.value = hyg;
    blockedExtText.value = hyg.blocked_extensions.join(', ');
    exclusions.value = exc.items;
    libraries.value = libs;
    preview.value = await previewNaming(cfg).catch(() => null);
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to load media management settings.';
  } finally {
    loading.value = false;
  }
}

async function saveConfig(): Promise<void> {
  if (!config.value) return;
  saving.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const body: MediaManagementConfig = {
      ...config.value,
      extra_file_extensions: extraExtText.value
        .split(',')
        .map((s) => s.trim().replace(/^\./, '').toLowerCase())
        .filter(Boolean),
      recycle_bin_path: config.value.recycle_bin_path?.trim() || null,
      recycle_bin_cleanup_days: toFiniteInt(config.value.recycle_bin_cleanup_days, 7, {
        min: 0,
        max: 3650,
      }),
      minimum_free_space_mb: toFiniteInt(config.value.minimum_free_space_mb, 100, {
        min: 0,
      }),
    };
    config.value = await putMediaManagementConfig(body);
    extraExtText.value = config.value.extra_file_extensions.join(', ');
    savedConfigSnapshot.value = JSON.stringify(config.value);
    if (automationBase.value && warnOnCopyFallback.value !== automationBase.value.warn_on_copy_fallback) {
      automationBase.value = await putAutomationSettings({
        ...automationBase.value,
        warn_on_copy_fallback: warnOnCopyFallback.value,
        cross_seed_api_key: null,
      });
    }
    await auth.refreshReadOnlyMode();
    feedback.value = 'Media management configuration saved.';
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save configuration.';
  } finally {
    saving.value = false;
  }
}

async function runNamingPreview(): Promise<void> {
  if (!config.value) return;
  error.value = '';
  try {
    preview.value = await previewNaming(config.value);
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to render naming preview.';
  }
}

function applyPreset(name: 'trash' | 'plex' | 'jellyfin'): void {
  if (!presets.value || !config.value) return;
  const p = presets.value[name];
  config.value = {
    ...config.value,
    colon_replacement: p.colon_replacement,
    multi_episode_style: p.multi_episode_style,
    movie_folder_format: p.movie_folder_format,
    movie_file_format: p.movie_file_format,
    series_folder_format: p.series_folder_format,
    season_folder_format: p.season_folder_format,
    specials_folder_format: p.specials_folder_format,
    standard_episode_format: p.standard_episode_format,
    daily_episode_format: p.daily_episode_format,
    anime_episode_format: p.anime_episode_format,
  };
  feedback.value = `Applied ${PRESET_LABELS[name]} preset. Save settings to persist.`;
}

async function saveHygiene(): Promise<void> {
  if (!hygiene.value) return;
  saving.value = true;
  error.value = '';
  feedback.value = '';
  try {
    hygiene.value = await putHygienePolicy({
      block_no_video_torrents: hygiene.value.block_no_video_torrents,
      blocked_extensions: blockedExtText.value
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean),
    });
    feedback.value = 'File hygiene policy saved.';
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save hygiene policy.';
  } finally {
    saving.value = false;
  }
}

async function handleCleanupRecycleBin(): Promise<void> {
  if (cleaningRecycleBin.value || isReadOnlyEffective.value) return;
  cleaningRecycleBin.value = true;
  cleanupError.value = null;
  error.value = '';
  feedback.value = '';
  try {
    const res = await cleanupRecycleBin();
    confirmCleanupOpen.value = false;
    cleanupError.value = null;
    feedback.value = `Recycle bin cleanup queued (job #${res.job_id}).`;
  } catch (err) {
    cleanupError.value = err instanceof ApiClientError ? err.message : 'Cleanup failed.';
  } finally {
    cleaningRecycleBin.value = false;
  }
}

watch(
  () => {
    const c = config.value;
    if (!c) return null;
    return [
      c.colon_replacement,
      c.multi_episode_style,
      c.movie_folder_format,
      c.movie_file_format,
      c.series_folder_format,
      c.season_folder_format,
      c.specials_folder_format,
      c.standard_episode_format,
      c.daily_episode_format,
      c.anime_episode_format,
    ];
  },
  (vals) => {
    if (!vals || !config.value || loading.value) return;
    if (previewTimer) clearTimeout(previewTimer);
    previewTimer = setTimeout(() => {
      if (!config.value) return;
      const seq = ++namingPreviewSeq;
      void previewNaming(config.value)
        .then((res) => {
          if (seq === namingPreviewSeq) preview.value = res;
        })
        .catch(() => {
          // Ignore transient preview errors while typing
        });
    }, 220);
  },
);

onMounted(() => {
  jobsStore.wire();
  void jobsStore.hydrateRunning();
  void loadAll();
});

onBeforeUnmount(() => {
  if (previewTimer) clearTimeout(previewTimer);
});
</script>

<template>
  <div class="space-y-4 max-w-5xl min-w-0">
    <p class="text-sm text-muted">
      Configure file &amp; folder naming templates, hardlinks, Recycle Bin, Read-Only Safe Mode, bulk renaming, and import exclusions.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Media management sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">
      Loading configuration…
    </div>

    <NamingTemplatesTab
      v-else-if="activeTab === 'naming' && config"
      :config="config"
      :preview="preview"
      :tokens="tokens"
      :presets="presets"
      :is-dirty="isNamingDirty"
      :saving="saving"
      @save="saveConfig"
      @apply-preset="applyPreset"
      @preview="runNamingPreview"
      @inserted-token="feedback = $event"
    />

    <ImportingSafetyTab
      v-else-if="activeTab === 'importing' && config"
      v-model:extra-ext-text="extraExtText"
      v-model:warn-on-copy-fallback="warnOnCopyFallback"
      :config="config"
      :has-automation-settings="Boolean(automationBase)"
      :ffprobe-available="ffprobeAvailable"
      :read-only-env-locked="readOnlyEnvLocked"
      :is-read-only-effective="isReadOnlyEffective"
      :has-recycle-bin="hasRecycleBin"
      :is-dirty="isImportingDirty"
      :saving="saving"
      :cleaning-recycle-bin="cleaningRecycleBin"
      @save="saveConfig"
      @request-cleanup="cleanupError = null; confirmCleanupOpen = true"
    />

    <FileHygieneTab
      v-else-if="activeTab === 'hygiene' && hygiene"
      v-model:blocked-ext-text="blockedExtText"
      :hygiene="hygiene"
      :saving="saving"
      @save="saveHygiene"
    />

    <BulkOrganizeTab
      v-else-if="activeTab === 'organize'"
      :libraries="libraries"
      :is-read-only-effective="isReadOnlyEffective"
      @feedback="feedback = $event"
      @error="error = $event"
    />

    <ImportExclusionsTab
      v-else
      v-model:exclusions="exclusions"
      @feedback="feedback = $event"
      @error="error = $event"
    />

    <ConfirmModal
      :open="confirmCleanupOpen"
      title="Clean Up Recycle Bin Now?"
      :message="`Permanently delete expired files from ${config?.recycle_bin_path ?? 'the recycle bin'} older than ${config?.recycle_bin_cleanup_days ?? 7} day(s)? This cannot be undone.`"
      confirm-label="Run Cleanup"
      danger
      :busy="cleaningRecycleBin"
      :error="cleanupError"
      @close="confirmCleanupOpen = false; cleanupError = null"
      @confirm="handleCleanupRecycleBin"
    />
  </div>
</template>

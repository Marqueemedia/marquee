<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import {
  CheckCircle2,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  Eye,
  FolderOpen,
  FolderSync,
  HardDrive,
  Loader2,
  Plus,
  RefreshCw,
  Save,
  Search,
  ShieldAlert,
  Sparkles,
  Trash2,
  XCircle,
} from 'lucide-vue-next';
import FolderBrowser from '@/components/common/FolderBrowser.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import {
  addImportExclusion,
  applyOrganize,
  applyOrganizeBulk,
  cleanupRecycleBin,
  getHygienePolicy,
  getMediaManagementConfig,
  getNamingReference,
  listImportExclusions,
  previewNaming,
  previewOrganizeBulk,
  putHygienePolicy,
  putMediaManagementConfig,
  removeImportExclusion,
  type BulkOrganizePreviewPageResponse,
  type BulkOrganizeTargetPreviewResponse,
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
import { cancelJob, getJob } from '@/api/system';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';

const COMMON_TOKENS = [
  '{Movie Title}',
  '{Release Year}',
  '{tmdb-{TmdbId}}',
  '{edition-{Edition}}',
  '{Series Title}',
  '{Season:00}',
  '{Episode:00}',
  '{Episode Title}',
  '{Quality Full}',
  '{MediaInfo VideoCodec}',
  '{MediaInfo AudioCodec}',
  '{Release Group}',
];

type TemplateFieldKey =
  | 'movie_folder_format'
  | 'movie_file_format'
  | 'series_folder_format'
  | 'season_folder_format'
  | 'specials_folder_format'
  | 'standard_episode_format'
  | 'daily_episode_format'
  | 'anime_episode_format';

const TEMPLATE_FIELD_LABELS: Record<TemplateFieldKey, string> = {
  movie_folder_format: 'Movie Folder Format',
  movie_file_format: 'Movie File Format',
  series_folder_format: 'Series Folder Format',
  season_folder_format: 'Season Folder Format',
  specials_folder_format: 'Specials Folder Format',
  standard_episode_format: 'Standard Episode Format',
  daily_episode_format: 'Daily Episode Format',
  anime_episode_format: 'Anime Episode Format',
};

const PRESET_LABELS: Record<'trash' | 'plex' | 'jellyfin', string> = {
  trash: 'TRaSH Recommended',
  plex: 'Plex Standard',
  jellyfin: 'Jellyfin / Emby',
};

const TOKEN_CATEGORIES = [
  { id: 'all', label: 'All' },
  { id: 'movie', label: 'Movie' },
  { id: 'tv', label: 'TV & Anime' },
  { id: 'media', label: 'Media' },
  { id: 'common', label: 'Common' },
] as const;

type TokenCategoryFilter = (typeof TOKEN_CATEGORIES)[number]['id'];

const auth = useAuthStore();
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
const showAllTokens = ref(false);
const tokenCategory = ref<TokenCategoryFilter>('all');
const activeTemplateField = ref<TemplateFieldKey>('movie_file_format');
const exclusions = ref<ImportExclusionResponse[]>([]);

let previewTimer: ReturnType<typeof setTimeout> | null = null;

const filteredTokens = computed(() => {
  if (tokenCategory.value === 'all') return tokens.value;
  return tokens.value.filter((t) => t.category === tokenCategory.value);
});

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

const movieMultiVersionHint = computed(() => {
  const fmt = config.value?.movie_file_format?.toLowerCase() ?? '';
  if (!fmt.trim()) return null;
  const hasQuality = fmt.includes('{quality') || fmt.includes('{mediainfo');
  const hasEdition = fmt.includes('{edition');
  if (hasQuality && hasEdition) return null;
  const missing: string[] = [];
  if (!hasQuality) missing.push('{Quality Full}');
  if (!hasEdition) missing.push('{edition-{Edition}}');
  return `Tip: Including ${missing.join(' and ')} helps prevent filename collisions when storing multiple versions or editions of the same movie.`;
});

// Recycle Bin folder browser
const showRecycleBrowser = ref(false);

// Bulk Organize state (server-side paginated preview + single cancellable job)
const jobsStore = useJobsStore();
const libraries = ref<LibraryResponse[]>([]);
const selectedLibraryId = ref('all');
const organizeSearch = ref('');
const organizePage = ref(1);
const ORGANIZE_PAGE_SIZE = 50;
const showOnlyChanged = ref(true);
const bulkPreview = ref<BulkOrganizePreviewPageResponse | null>(null);
const loadingBulkPreview = ref(false);
const applyingTargetId = ref<string | null>(null);
const queueingBulk = ref(false);
const cancellingBulk = ref(false);
const excludedTargetIds = ref<Set<string>>(new Set());
const expandedDiffIds = ref<Set<string>>(new Set());
const activeBulkJobId = ref<string | null>(null);

interface BulkOrganizeFailureItem {
  version_target_id: string | number;
  title: string;
  error: string;
}

interface BulkOrganizeJobReport {
  total_targets: number;
  processed_targets: number;
  renamed_targets: number;
  renamed_files: number;
  skipped_files: number;
  failed_targets: number;
  cancelled: boolean;
  failures: BulkOrganizeFailureItem[];
}

const lastBulkReport = ref<BulkOrganizeJobReport | null>(null);
const showFailureDetails = ref(false);
let bulkPreviewAbort: AbortController | null = null;
let organizeSearchTimer: ReturnType<typeof setTimeout> | null = null;

function targetKey(item: BulkOrganizeTargetPreviewResponse): string {
  return String(item.version_target_id);
}

const activeBulkJob = computed(() => {
  if (activeBulkJobId.value) {
    const tracked = jobsStore.get(activeBulkJobId.value);
    if (tracked && tracked.state === 'running') return tracked;
  }
  return (
    Object.values(jobsStore.jobs).find(
      (j) => j.kind === 'organize_apply_bulk' && j.state === 'running',
    ) ?? null
  );
});

const bulkJobPercent = computed(() => {
  const j = activeBulkJob.value;
  if (!j || j.total <= 0) return 0;
  return Math.max(0, Math.min(100, Math.round((j.current / j.total) * 100)));
});

const organizeTotalPages = computed(() => {
  if (!bulkPreview.value) return 1;
  return Math.max(1, Math.ceil(bulkPreview.value.total / bulkPreview.value.page_size));
});

const effectiveRenameCount = computed(() => {
  const needing = bulkPreview.value?.targets_needing_rename ?? 0;
  return Math.max(0, needing - excludedTargetIds.value.size);
});

function isTargetIncluded(targetId: string): boolean {
  return !excludedTargetIds.value.has(targetId);
}

function toggleOrganizeInclude(targetId: string): void {
  const next = new Set(excludedTargetIds.value);
  if (next.has(targetId)) {
    next.delete(targetId);
  } else {
    next.add(targetId);
  }
  excludedTargetIds.value = next;
}

function toggleDiffExpanded(targetId: string): void {
  const next = new Set(expandedDiffIds.value);
  if (next.has(targetId)) {
    next.delete(targetId);
  } else {
    next.add(targetId);
  }
  expandedDiffIds.value = next;
}

function clearExclusions(): void {
  excludedTargetIds.value = new Set();
}

// Add Exclusion modal
const addExclusionOpen = ref(false);
const addingExclusion = ref(false);
const exclusionForm = reactive({
  media_type: 'movie' as 'movie' | 'series' | 'anime',
  tmdb_id: '',
  title: '',
  year: '',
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
      warnOnCopyFallback.value = auto.warn_on_copy_fallback;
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
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load media management settings.';
  } finally {
    loading.value = false;
  }
}

async function loadBulkOrganizePreview(resetPage = false): Promise<void> {
  if (resetPage) {
    organizePage.value = 1;
  }
  if (bulkPreviewAbort) {
    bulkPreviewAbort.abort();
    bulkPreviewAbort = null;
  }
  const controller = new AbortController();
  bulkPreviewAbort = controller;

  loadingBulkPreview.value = true;
  error.value = '';
  try {
    const res = await previewOrganizeBulk(
      {
        library_id: selectedLibraryId.value === 'all' ? null : selectedLibraryId.value,
        search: organizeSearch.value.trim() || null,
        only_changed: showOnlyChanged.value,
        page: organizePage.value,
        page_size: ORGANIZE_PAGE_SIZE,
      },
      controller.signal,
    );
    if (controller.signal.aborted) return;
    bulkPreview.value = res;
  } catch (err) {
    if (controller.signal.aborted) return;
    if (err instanceof DOMException && err.name === 'AbortError') return;
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to scan library for renames.';
  } finally {
    if (bulkPreviewAbort === controller) {
      bulkPreviewAbort = null;
      loadingBulkPreview.value = false;
    }
  }
}

async function handleApplyOrganize(targetId: string, title: string): Promise<void> {
  applyingTargetId.value = targetId;
  error.value = '';
  feedback.value = '';
  try {
    const job = await applyOrganize(targetId);
    jobsStore.track(job.job_id, 'organize_apply');
    feedback.value = `Rename job queued for "${title}" (job #${job.job_id}).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to queue rename job.';
  } finally {
    applyingTargetId.value = null;
  }
}

async function handleApplyBulkOrganize(): Promise<void> {
  if (effectiveRenameCount.value === 0 || Boolean(config.value?.read_only_mode)) return;
  queueingBulk.value = true;
  error.value = '';
  feedback.value = '';
  lastBulkReport.value = null;
  showFailureDetails.value = false;
  try {
    const job = await applyOrganizeBulk({
      library_id: selectedLibraryId.value === 'all' ? null : selectedLibraryId.value,
      search: organizeSearch.value.trim() || null,
      exclude_target_ids: Array.from(excludedTargetIds.value),
    });
    activeBulkJobId.value = job.job_id;
    jobsStore.track(
      job.job_id,
      'organize_apply_bulk',
      selectedLibraryId.value === 'all' ? null : selectedLibraryId.value,
    );
    feedback.value = `Bulk organize job #${job.job_id} queued for ${effectiveRenameCount.value.toLocaleString()} title(s).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to queue bulk organize job.';
  } finally {
    queueingBulk.value = false;
  }
}

async function handleCancelBulkOrganize(): Promise<void> {
  const job = activeBulkJob.value;
  if (!job || cancellingBulk.value) return;
  cancellingBulk.value = true;
  error.value = '';
  try {
    await cancelJob(job.jobId);
    feedback.value = `Cancellation requested for bulk organize job #${job.jobId}. Finishing current title…`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to cancel bulk organize job.';
  } finally {
    cancellingBulk.value = false;
  }
}

function goToOrganizePage(nextPage: number): void {
  const clamped = Math.max(1, Math.min(organizeTotalPages.value, nextPage));
  if (clamped === organizePage.value) return;
  organizePage.value = clamped;
  void loadBulkOrganizePreview(false);
}

useSseEvent('job.completed', (ev) => {
  if (ev.kind === 'organize_apply_bulk') {
    if (activeBulkJobId.value === ev.job_id) {
      activeBulkJobId.value = null;
    }
    void getJob(ev.job_id)
      .then((job) => {
        const report = job.result as BulkOrganizeJobReport | null | undefined;
        if (report && typeof report.renamed_files === 'number') {
          lastBulkReport.value = report;
          if (report.cancelled) {
            feedback.value = `Bulk organize cancelled after ${report.processed_targets.toLocaleString()} of ${report.total_targets.toLocaleString()} title(s): renamed ${report.renamed_files.toLocaleString()} file(s).`;
          } else {
            feedback.value = `Bulk organize complete: renamed ${report.renamed_files.toLocaleString()} file(s) across ${report.renamed_targets.toLocaleString()} title(s).`;
          }
          if (report.failed_targets > 0) {
            error.value = `${report.failed_targets.toLocaleString()} title(s) failed during bulk organize.`;
          }
        }
      })
      .catch(() => undefined);
    excludedTargetIds.value = new Set();
    if (activeTab.value === 'organize') {
      void loadBulkOrganizePreview(true);
    }
  } else if (ev.kind === 'organize_apply' && activeTab.value === 'organize') {
    void loadBulkOrganizePreview(false);
  }
});

useSseEvent('job.failed', (ev) => {
  if (ev.kind !== 'organize_apply_bulk') return;
  if (activeBulkJobId.value === ev.job_id) {
    activeBulkJobId.value = null;
  }
  error.value = `Bulk organize failed: ${ev.error}`;
  if (activeTab.value === 'organize') {
    void loadBulkOrganizePreview(false);
  }
});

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
  error.value = '';
  feedback.value = '';
  try {
    const res = await cleanupRecycleBin();
    feedback.value = `Recycle bin cleanup queued (job #${res.job_id}).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Cleanup failed.';
  }
}

async function handleAddExclusion(): Promise<void> {
  const tmdbNum = Number(exclusionForm.tmdb_id);
  if (!Number.isFinite(tmdbNum) || tmdbNum <= 0 || !exclusionForm.title.trim()) {
    error.value = 'Enter a valid TMDB ID and title.';
    return;
  }
  addingExclusion.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const yearNum = exclusionForm.year.trim() ? Number(exclusionForm.year) : null;
    const saved = await addImportExclusion({
      media_type: exclusionForm.media_type,
      tmdb_id: Math.trunc(tmdbNum),
      title: exclusionForm.title.trim(),
      year: yearNum && Number.isFinite(yearNum) ? Math.trunc(yearNum) : null,
    });
    exclusions.value = [saved, ...exclusions.value];
    exclusionForm.tmdb_id = '';
    exclusionForm.title = '';
    exclusionForm.year = '';
    addExclusionOpen.value = false;
    feedback.value = `Added import exclusion for "${saved.title}".`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to add import exclusion.';
  } finally {
    addingExclusion.value = false;
  }
}

async function handleRemoveExclusion(id: string): Promise<void> {
  try {
    await removeImportExclusion(id);
    exclusions.value = exclusions.value.filter((e) => String(e.id) !== id);
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to remove exclusion.';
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

function insertToken(token: string): void {
  if (!config.value) return;
  const key = activeTemplateField.value;
  const current = config.value[key] ?? '';
  const sep =
    current.length > 0 && !current.endsWith(' ') && !current.endsWith('[') && !current.endsWith('-')
      ? ' '
      : '';
  config.value[key] = `${current}${sep}${token}`;
  feedback.value = `Inserted ${token} into ${TEMPLATE_FIELD_LABELS[key]}.`;
}

watch(
  config,
  (val) => {
    if (!val || loading.value) return;
    if (previewTimer) clearTimeout(previewTimer);
    previewTimer = setTimeout(() => {
      if (!config.value) return;
      void previewNaming(config.value)
        .then((res) => {
          preview.value = res;
        })
        .catch(() => {
          // Ignore transient preview errors while typing
        });
    }, 220);
  },
  { deep: true },
);

watch([activeTab, selectedLibraryId, showOnlyChanged], ([tab], [prevTab, prevLib]) => {
  if (tab === 'organize') {
    if (tab !== prevTab || selectedLibraryId.value !== prevLib) {
      excludedTargetIds.value = new Set();
      expandedDiffIds.value = new Set();
    }
    void loadBulkOrganizePreview(true);
  }
});

watch(organizeSearch, () => {
  if (activeTab.value !== 'organize') return;
  if (organizeSearchTimer) clearTimeout(organizeSearchTimer);
  organizeSearchTimer = setTimeout(() => {
    organizeSearchTimer = null;
    excludedTargetIds.value = new Set();
    void loadBulkOrganizePreview(true);
  }, 250);
});

onMounted(() => {
  jobsStore.wire();
  void jobsStore.hydrateRunning();
  void loadAll();
});

onBeforeUnmount(() => {
  if (previewTimer) clearTimeout(previewTimer);
  if (organizeSearchTimer) clearTimeout(organizeSearchTimer);
  if (bulkPreviewAbort) {
    bulkPreviewAbort.abort();
    bulkPreviewAbort = null;
  }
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

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading configuration…</div>

    <!-- Tab 1: Naming & Folders -->
    <form
      v-else-if="activeTab === 'naming' && config"
      class="border border-border bg-card rounded-ui overflow-hidden"
      @submit.prevent="saveConfig"
    >
      <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
        <div class="flex items-center gap-2">
          <span class="micro-label">NAMING TEMPLATES</span>
          <span
            v-if="isNamingDirty"
            class="px-2 py-0.5 text-[10px] font-mono border border-warn/40 bg-warn-soft text-warn rounded-chip"
          >
            Unsaved changes
          </span>
        </div>
        <div class="flex flex-wrap items-center gap-1.5">
          <template v-if="presets">
            <button type="button" class="btn btn-sm" @click="applyPreset('trash')">
              <Sparkles class="h-3.5 w-3.5" />
              <span>TRaSH Recommended</span>
            </button>
            <button type="button" class="btn btn-sm" @click="applyPreset('plex')">
              <span>Plex Standard</span>
            </button>
            <button type="button" class="btn btn-sm" @click="applyPreset('jellyfin')">
              <span>Jellyfin / Emby</span>
            </button>
          </template>
          <button type="button" class="btn btn-sm" @click="runNamingPreview">
            <Eye class="h-3.5 w-3.5" />
            <span>Preview Output</span>
          </button>
        </div>
      </header>

      <div class="p-4 space-y-5">
        <div class="space-y-2">
          <div class="flex flex-wrap gap-4">
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="config.rename_movies" type="checkbox" class="accent-[var(--accent)]" />
              <span>Rename Movies</span>
            </label>
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="config.rename_episodes" type="checkbox" class="accent-[var(--accent)]" />
              <span>Rename Episodes</span>
            </label>
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="config.replace_illegal_characters" type="checkbox" class="accent-[var(--accent)]" />
              <span>Replace Illegal Characters</span>
            </label>
          </div>
          <p class="text-xs text-muted">
            Folder formats are always used when organizing or importing new items.
          </p>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Colon Replacement</span>
            <select v-model="config.colon_replacement" class="field text-base sm:text-sm">
              <option value="smart">Smart</option>
              <option value="space_dash_space">Space Dash Space ( - )</option>
              <option value="space_dash">Space Dash ( -)</option>
              <option value="dash">Dash (-)</option>
              <option value="delete">Delete</option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Multi-Episode Style</span>
            <select v-model="config.multi_episode_style" class="field text-base sm:text-sm">
              <option value="prefixed_range">Prefixed Range (S01E01-E03)</option>
              <option value="range">Range (S01E01-03)</option>
              <option value="extend">Extend (S01E01-02-03)</option>
              <option value="scene">Scene (S01E01-E02-E03)</option>
              <option value="repeat">Repeat (S01E01E02)</option>
              <option value="duplicate">Duplicate (S01E01.S01E02)</option>
            </select>
          </label>
        </div>

        <!-- Movies -->
        <div class="space-y-3 border-t border-border pt-4">
          <h3 class="micro-label">MOVIES</h3>
          <label class="block space-y-1">
            <span class="micro-label">Movie Folder Format</span>
            <input
              v-model="config.movie_folder_format"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @focus="activeTemplateField = 'movie_folder_format'"
            />
          </label>
          <div class="space-y-1.5">
            <label class="block space-y-1">
              <span class="micro-label">Movie File Format</span>
              <input
                v-model="config.movie_file_format"
                type="text"
                class="field font-mono text-base sm:text-sm"
                @focus="activeTemplateField = 'movie_file_format'"
              />
            </label>
            <p
              v-if="movieMultiVersionHint"
              class="border border-warn/40 bg-warn-soft text-warn rounded-ui px-3 py-2 text-xs"
            >
              {{ movieMultiVersionHint }}
            </p>
          </div>
        </div>

        <!-- TV & Anime -->
        <div class="space-y-3 border-t border-border pt-4">
          <h3 class="micro-label">TV &amp; ANIME</h3>
          <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3">
            <label class="block space-y-1">
              <span class="micro-label">Series Folder Format</span>
              <input
                v-model="config.series_folder_format"
                type="text"
                class="field font-mono text-base sm:text-sm"
                @focus="activeTemplateField = 'series_folder_format'"
              />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Season Folder Format</span>
              <input
                v-model="config.season_folder_format"
                type="text"
                class="field font-mono text-base sm:text-sm"
                @focus="activeTemplateField = 'season_folder_format'"
              />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Specials Folder Format</span>
              <input
                v-model="config.specials_folder_format"
                type="text"
                class="field font-mono text-base sm:text-sm"
                @focus="activeTemplateField = 'specials_folder_format'"
              />
            </label>
          </div>
          <label class="block space-y-1">
            <span class="micro-label">Standard Episode Format</span>
            <input
              v-model="config.standard_episode_format"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @focus="activeTemplateField = 'standard_episode_format'"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Daily Episode Format</span>
            <input
              v-model="config.daily_episode_format"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @focus="activeTemplateField = 'daily_episode_format'"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Anime Episode Format</span>
            <input
              v-model="config.anime_episode_format"
              type="text"
              class="field font-mono text-base sm:text-sm"
              @focus="activeTemplateField = 'anime_episode_format'"
            />
          </label>
        </div>

        <!-- Live Preview -->
        <div v-if="preview" class="border border-border bg-bg rounded-ui p-3.5 space-y-2">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <span class="micro-label text-[10px]">LIVE PREVIEW</span>
            <button
              type="button"
              class="btn btn-sm"
              @click="showAllTokens = !showAllTokens"
            >
              <ChevronUp v-if="showAllTokens" class="h-3.5 w-3.5" />
              <ChevronDown v-else class="h-3.5 w-3.5" />
              <span>{{ showAllTokens ? 'Hide All Tokens' : `Show All Tokens (${tokens.length})` }}</span>
            </button>
          </div>
          <div class="grid gap-1.5 font-mono text-xs">
            <div class="min-w-0 break-all">
              <span class="text-muted">Movie:</span> {{ preview.movie_folder }}/{{ preview.movie_file }}
            </div>
            <div class="min-w-0 break-all">
              <span class="text-muted">TV Standard:</span> {{ preview.series_folder }}/{{ preview.season_folder }}/{{ preview.standard_episode }}
            </div>
            <div class="min-w-0 break-all">
              <span class="text-muted">TV Multi-Ep:</span> {{ preview.multi_episode }}
            </div>
            <div class="min-w-0 break-all">
              <span class="text-muted">TV Daily:</span> {{ preview.daily_episode }}
            </div>
            <div class="min-w-0 break-all">
              <span class="text-muted">Anime:</span> {{ preview.anime_episode }}
            </div>
          </div>
        </div>

        <!-- Common Tokens Strip + Full Token Reference Drawer -->
        <div class="space-y-2.5 border-t border-border pt-4">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <span class="micro-label">
              COMMON TOKENS — CLICK TO INSERT INTO {{ TEMPLATE_FIELD_LABELS[activeTemplateField].toUpperCase() }}
            </span>
            <button
              v-if="!preview"
              type="button"
              class="btn btn-sm"
              @click="showAllTokens = !showAllTokens"
            >
              <ChevronUp v-if="showAllTokens" class="h-3.5 w-3.5" />
              <ChevronDown v-else class="h-3.5 w-3.5" />
              <span>{{ showAllTokens ? 'Hide All Tokens' : `Show All Tokens (${tokens.length})` }}</span>
            </button>
          </div>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="tok in COMMON_TOKENS"
              :key="tok"
              type="button"
              class="px-2 py-0.5 font-mono text-[11px] border border-border bg-bg hover:border-accent text-muted hover:text-fg rounded-chip cursor-pointer"
              @click="insertToken(tok)"
            >
              {{ tok }}
            </button>
          </div>

          <!-- Full Token Reference Drawer -->
          <div v-if="showAllTokens" class="space-y-3 border border-border bg-bg rounded-ui p-3.5">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <p class="text-xs text-muted">
                Click any token to insert into
                <span class="font-mono text-fg">{{ TEMPLATE_FIELD_LABELS[activeTemplateField] }}</span>
                ({{ filteredTokens.length }} shown):
              </p>
              <div class="flex flex-wrap gap-1" role="tablist" aria-label="Filter naming tokens by category">
                <button
                  v-for="cat in TOKEN_CATEGORIES"
                  :key="cat.id"
                  type="button"
                  role="tab"
                  :aria-selected="tokenCategory === cat.id"
                  class="px-2 py-0.5 text-[11px] font-mono rounded-chip border cursor-pointer transition-colors"
                  :class="
                    tokenCategory === cat.id
                      ? 'border-accent bg-accent/15 text-fg'
                      : 'border-border bg-card text-muted hover:text-fg hover:border-accent/50'
                  "
                  @click="tokenCategory = cat.id"
                >
                  {{ cat.label }}
                </button>
              </div>
            </div>
            <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-1.5 text-xs">
              <button
                v-for="tok in filteredTokens"
                :key="tok.token"
                type="button"
                class="min-w-0 break-words rounded-ui border border-border bg-card px-2.5 py-2 text-left transition-colors hover:border-accent cursor-pointer"
                @click="insertToken(tok.token)"
              >
                <div class="font-mono text-[11px] font-medium text-fg break-all">{{ tok.token }}</div>
                <div class="text-[11px] text-muted mt-0.5">
                  {{ tok.description }} <span class="font-mono text-[10px] opacity-80">({{ tok.example }})</span>
                </div>
              </button>
            </div>
          </div>
        </div>
      </div>

      <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
        <button type="submit" class="btn btn-primary" :disabled="saving">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Naming Settings</span>
        </button>
      </footer>
    </form>

    <!-- Tab 2: Importing & Safety -->
    <form
      v-else-if="activeTab === 'importing' && config"
      class="border border-border bg-card rounded-ui overflow-hidden"
      @submit.prevent="saveConfig"
    >
      <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
        <div class="flex items-center gap-2">
          <HardDrive class="h-3.5 w-3.5 text-muted" />
          <span class="micro-label">FILE HANDLING, HARDLINKS &amp; IMPORT SAFETY</span>
          <span
            v-if="isImportingDirty"
            class="px-2 py-0.5 text-[10px] font-mono border border-warn/40 bg-warn-soft text-warn rounded-chip"
          >
            Unsaved changes
          </span>
        </div>
      </header>

      <div class="p-4 space-y-5">
        <p class="text-xs text-muted">
          Control how completed downloads are hardlinked or moved into your library, sidecar subtitle handling, MediaInfo verification, Unix permissions, and Recycle Bin safety.
        </p>

        <!-- Toggle Cards Grid -->
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
            <input v-model="config.use_hardlinks" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
            <div class="min-w-0 space-y-0.5">
              <div class="text-xs font-semibold text-fg">Use Hardlinks instead of Copy</div>
              <p class="text-xs text-muted">
                Zero duplicate disk space while seeding torrents on the same filesystem; automatically falls back to atomic copy across mounts.
              </p>
            </div>
          </label>

          <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
            <input v-model="config.use_ffprobe" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
            <div class="min-w-0 space-y-0.5">
              <div class="flex flex-wrap items-center gap-2 text-xs font-semibold text-fg">
                <span>Inspect Files with ffprobe</span>
                <span
                  class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip border"
                  :class="
                    ffprobeAvailable
                      ? 'border-ok/40 bg-ok-soft text-ok'
                      : 'border-border bg-chip text-muted'
                  "
                >
                  {{ ffprobeAvailable ? 'Installed' : 'Not Detected' }}
                </span>
              </div>
              <p class="text-xs text-muted">
                Verify actual resolution, HEVC/AV1 codec, Dolby Vision/HDR10, and audio channels from the file itself.
              </p>
            </div>
          </label>

          <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
            <input v-model="config.import_extra_files" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
            <div class="min-w-0 space-y-0.5">
              <div class="text-xs font-semibold text-fg">Import Sidecar / Extra Files</div>
              <p class="text-xs text-muted">
                Automatically import and rename matching subtitles (.srt, .ass) and metadata files alongside the video.
              </p>
            </div>
          </label>

          <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
            <input v-model="config.delete_empty_folders" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
            <div class="min-w-0 space-y-0.5">
              <div class="text-xs font-semibold text-fg">Delete Empty Folders</div>
              <p class="text-xs text-muted">
                Clean up empty old movie/season directories after organizing or deleting files.
              </p>
            </div>
          </label>

          <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
            <input v-model="config.create_empty_folders" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
            <div class="min-w-0 space-y-0.5">
              <div class="text-xs font-semibold text-fg">Create Empty Media Folders</div>
              <p class="text-xs text-muted">
                Pre-create the target movie/series folder on disk when adding a new title to a library.
              </p>
            </div>
          </label>

          <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
            <input v-model="config.unmonitor_deleted_media" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
            <div class="min-w-0 space-y-0.5">
              <div class="text-xs font-semibold text-fg">Unmonitor Deleted Media</div>
              <p class="text-xs text-muted">
                Automatically unmonitor movies or episodes when their files are removed from disk and pruned on scan.
              </p>
            </div>
          </label>

          <label
            v-if="automationBase"
            class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 sm:col-span-2 cursor-pointer transition-colors hover:border-accent/50"
          >
            <input v-model="warnOnCopyFallback" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
            <div class="min-w-0 space-y-0.5">
              <div class="text-xs font-semibold text-fg">Warn When Hardlink Falls Back to Copy</div>
              <p class="text-xs text-muted">
                Surface a health warning when a completed download cannot be hardlinked across filesystems and must be copied instead.
              </p>
            </div>
          </label>

          <!-- Read-Only Safe Mode Callout -->
          <label
            class="flex items-start gap-2.5 border rounded-ui p-3.5 sm:col-span-2 transition-colors"
            :class="[
              isReadOnlyEffective
                ? 'border-warn/50 border-l-2 border-l-[var(--warn)] bg-warn-soft'
                : 'border-border bg-bg hover:border-warn/50',
              readOnlyEnvLocked ? 'cursor-not-allowed' : 'cursor-pointer',
            ]"
          >
            <input
              :checked="isReadOnlyEffective"
              type="checkbox"
              :disabled="readOnlyEnvLocked"
              class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--warn)]"
              @change="config.read_only_mode = ($event.target as HTMLInputElement).checked"
            />
            <div class="min-w-0 space-y-0.5">
              <div class="flex flex-wrap items-center gap-2 text-xs font-semibold" :class="isReadOnlyEffective ? 'text-warn' : 'text-fg'">
                <ShieldAlert class="h-4 w-4 shrink-0 text-warn" />
                <span>Read-Only Safe Mode</span>
                <span
                  v-if="readOnlyEnvLocked"
                  class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip border border-warn/50 bg-warn-soft text-warn"
                >
                  Locked via MARQUEE_READ_ONLY
                </span>
              </div>
              <p class="text-xs text-muted">
                Blocks all disk writes, imports, renames, recycle bin purges, and file deletions across Marquee while still allowing read-only library scanning and UI browsing. Ideal when testing against a large library.
              </p>
            </div>
          </label>
        </div>

        <!-- Sidecar Extensions & Minimum Free Space -->
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-4 border-t border-border pt-4">
          <label class="block space-y-1">
            <span class="micro-label">Sidecar Extensions (comma-separated)</span>
            <input
              v-model="extraExtText"
              type="text"
              :disabled="!config.import_extra_files"
              placeholder="srt, ass, ssa, sub, idx, vtt, nfo"
              class="field font-mono text-base sm:text-sm disabled:opacity-50"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Minimum Free Space (MB)</span>
            <input
              v-model.number="config.minimum_free_space_mb"
              type="number"
              min="0"
              placeholder="100"
              class="field font-mono text-base sm:text-sm"
            />
            <span class="block text-[11px] text-muted">
              Prevent imports when the destination drive has less free space than this threshold (0 disables).
            </span>
          </label>
        </div>

        <!-- Recycle Bin -->
        <div class="space-y-3 border-t border-border pt-4">
          <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
            <div class="space-y-1.5 lg:col-span-2">
              <span class="micro-label">Recycle Bin Path (optional)</span>
              <div class="flex gap-2">
                <input
                  v-model="config.recycle_bin_path"
                  type="text"
                  class="field font-mono text-base sm:text-sm flex-1 min-w-0"
                  placeholder="/media/.recycle"
                />
                <button
                  type="button"
                  class="btn btn-sm shrink-0"
                  @click="showRecycleBrowser = !showRecycleBrowser"
                >
                  <FolderOpen class="h-3.5 w-3.5" />
                  <span>Browse</span>
                </button>
              </div>
              <div
                v-if="!hasRecycleBin"
                role="status"
                class="flex items-start gap-2 border border-warn/40 border-l-2 border-l-[var(--warn)] bg-warn-soft text-warn rounded-ui px-3 py-2 text-xs"
              >
                <ShieldAlert class="h-3.5 w-3.5 shrink-0 mt-0.5" />
                <span>
                  <strong class="font-semibold">Recycle Bin is not configured.</strong>
                  Quality upgrades and disk deletions will permanently delete files with no recovery. Set a dedicated folder outside your library roots to enable safe recycling.
                </span>
              </div>
            </div>

            <label class="block space-y-1.5">
              <span class="micro-label">Recycle Bin Cleanup (Days)</span>
              <input
                v-model.number="config.recycle_bin_cleanup_days"
                type="number"
                min="0"
                :disabled="!hasRecycleBin"
                placeholder="7"
                class="field font-mono text-base sm:text-sm disabled:opacity-50"
              />
              <span class="block text-[11px] text-muted">
                0 keeps recycled files indefinitely.
              </span>
            </label>
          </div>

          <FolderBrowser
            v-if="showRecycleBrowser"
            :initial-path="config.recycle_bin_path || '/'"
            @select="(p) => { if (config) config.recycle_bin_path = p; showRecycleBrowser = false; }"
            @cancel="showRecycleBrowser = false"
          />
        </div>

        <!-- Unix Permissions (chmod) -->
        <div class="space-y-3 border-t border-border pt-4">
          <h3 class="micro-label">UNIX PERMISSIONS (CHMOD)</h3>
          <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4 items-end">
            <label class="flex min-h-10 sm:min-h-9 items-center gap-2 text-xs font-medium text-fg cursor-pointer">
              <input v-model="config.set_permissions" type="checkbox" class="h-4 w-4 accent-[var(--accent)]" />
              <span>Set Unix Permissions (chmod)</span>
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Folder chmod</span>
              <input
                v-model="config.chmod_folder"
                type="text"
                :disabled="!config.set_permissions"
                placeholder="755"
                class="field font-mono text-base sm:text-sm disabled:opacity-50"
              />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">File chmod</span>
              <input
                v-model="config.chmod_file"
                type="text"
                :disabled="!config.set_permissions"
                placeholder="644"
                class="field font-mono text-base sm:text-sm disabled:opacity-50"
              />
            </label>
          </div>
        </div>
      </div>

      <footer class="border-t border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="!hasRecycleBin || isReadOnlyEffective"
          @click="handleCleanupRecycleBin"
        >
          <Trash2 class="h-3.5 w-3.5" />
          <span>Run Recycle Bin Cleanup</span>
        </button>
        <button type="submit" class="btn btn-primary" :disabled="saving">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Importing Settings</span>
        </button>
      </footer>
    </form>

    <!-- Tab 3: File Hygiene -->
    <form
      v-else-if="activeTab === 'hygiene' && hygiene"
      class="border border-border bg-card rounded-ui overflow-hidden"
      @submit.prevent="saveHygiene"
    >
      <header class="border-b border-border bg-obi px-4 py-2.5">
        <span class="micro-label">DOWNLOAD HYGIENE POLICY</span>
      </header>
      <div class="p-4 space-y-4">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="hygiene.block_no_video_torrents" type="checkbox" class="accent-[var(--accent)]" />
          <span>Reject downloads containing no video files</span>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Blocked File Extensions (comma-separated)</span>
          <textarea v-model="blockedExtText" rows="3" class="field font-mono text-base sm:text-sm" />
        </label>
      </div>
      <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
        <button type="submit" class="btn btn-primary" :disabled="saving">
          <Save class="h-3.5 w-3.5" />
          <span>Save Hygiene Policy</span>
        </button>
      </footer>
    </form>

    <!-- Tab 4: Bulk Organize / Rename -->
    <section v-else-if="activeTab === 'organize'" class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
        <div class="flex items-center gap-2">
          <FolderSync class="h-3.5 w-3.5 text-accent" />
          <span class="micro-label">BULK ORGANIZE &amp; RENAME</span>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <select
            v-model="selectedLibraryId"
            :disabled="Boolean(activeBulkJob)"
            class="field w-auto text-base sm:text-sm disabled:opacity-50"
            aria-label="Select library"
          >
            <option value="all">All Libraries</option>
            <option v-for="lib in libraries" :key="String(lib.id)" :value="String(lib.id)">
              {{ lib.name }} ({{ lib.media_type }})
            </option>
          </select>
          <div class="relative">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
            <input
              v-model="organizeSearch"
              type="text"
              placeholder="Filter titles…"
              aria-label="Filter organize titles"
              :disabled="Boolean(activeBulkJob)"
              class="field w-44 sm:w-52 pl-8 text-base sm:text-sm disabled:opacity-50"
            />
          </div>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="loadingBulkPreview || Boolean(activeBulkJob)"
            @click="loadBulkOrganizePreview(false)"
          >
            <Loader2 v-if="loadingBulkPreview" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span>{{ loadingBulkPreview ? 'Scanning…' : 'Rescan' }}</span>
          </button>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="
              queueingBulk ||
              loadingBulkPreview ||
              Boolean(activeBulkJob) ||
              effectiveRenameCount === 0 ||
              Boolean(config?.read_only_mode)
            "
            @click="handleApplyBulkOrganize"
          >
            <Loader2 v-if="queueingBulk" class="h-3.5 w-3.5 animate-spin" />
            <FolderSync v-else class="h-3.5 w-3.5" />
            <span>Rename All ({{ effectiveRenameCount.toLocaleString() }})</span>
          </button>
        </div>
      </header>

      <div
        v-if="config?.read_only_mode"
        class="border-b border-warn/40 bg-warn-soft px-4 py-2 text-xs text-warn flex items-center gap-2"
      >
        <ShieldAlert class="h-4 w-4 shrink-0" />
        <span>Read-Only Safe Mode is active. You can preview renames, but applying changes is blocked.</span>
      </div>

      <!-- Live Cancellable Bulk Job Progress Bar -->
      <div
        v-if="activeBulkJob"
        class="border-b border-accent/40 bg-accent-soft px-4 py-3 space-y-2 text-xs"
        role="status"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2 min-w-0 font-mono text-fg">
            <Loader2 class="h-3.5 w-3.5 animate-spin text-accent shrink-0" />
            <span class="truncate">
              {{ activeBulkJob.message || `Organizing ${activeBulkJob.current} / ${activeBulkJob.total}…` }}
            </span>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <span class="font-mono text-[11px] text-muted tabular-nums">
              {{ bulkJobPercent }}%
            </span>
            <button
              type="button"
              class="btn btn-sm text-err"
              :disabled="cancellingBulk"
              @click="handleCancelBulkOrganize"
            >
              <XCircle class="h-3.5 w-3.5" />
              <span>{{ cancellingBulk ? 'Cancelling…' : 'Cancel' }}</span>
            </button>
          </div>
        </div>
        <div class="h-1.5 w-full bg-border rounded-ui overflow-hidden">
          <div
            class="h-full bg-accent transition-all duration-200"
            :style="{ width: `${bulkJobPercent}%` }"
          />
        </div>
      </div>

      <!-- Failed Targets Report from Last Bulk Run -->
      <div
        v-if="lastBulkReport && lastBulkReport.failed_targets > 0"
        class="border-b border-err/40 bg-err-soft px-4 py-2.5 space-y-2 text-xs"
        role="alert"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="font-medium text-err">
            {{ lastBulkReport.failed_targets.toLocaleString() }} title(s) could not be renamed during the last bulk organize run.
          </span>
          <button
            type="button"
            class="text-xs underline text-err cursor-pointer"
            @click="showFailureDetails = !showFailureDetails"
          >
            {{ showFailureDetails ? 'Hide details' : 'View failed titles' }}
          </button>
        </div>
        <div
          v-if="showFailureDetails"
          class="max-h-56 overflow-y-auto divide-y divide-err/20 border border-err/30 bg-bg rounded-ui font-mono text-[11px]"
        >
          <div
            v-for="f in lastBulkReport.failures"
            :key="String(f.version_target_id)"
            class="px-3 py-1.5 flex flex-col sm:flex-row sm:items-center sm:justify-between gap-1"
          >
            <span class="font-semibold text-fg">{{ f.title }}</span>
            <span class="text-err break-all">{{ f.error }}</span>
          </div>
        </div>
      </div>

      <!-- Server-Computed Summary & Filter Bar -->
      <div
        v-if="bulkPreview"
        class="border-b border-border bg-bg px-4 py-2.5 flex flex-wrap items-center justify-between gap-3 text-xs"
      >
        <div class="flex flex-wrap items-center gap-3 font-mono tabular-nums text-muted">
          <span>Scanned <strong class="text-fg">{{ bulkPreview.total_targets_scanned.toLocaleString() }}</strong></span>
          <span>Need rename <strong class="text-accent">{{ bulkPreview.targets_needing_rename.toLocaleString() }}</strong></span>
          <span>Files <strong class="text-fg">{{ bulkPreview.files_to_rename.toLocaleString() }}</strong></span>
          <span>Clean <strong class="text-ok">{{ bulkPreview.clean_targets.toLocaleString() }}</strong></span>
          <span v-if="excludedTargetIds.size > 0" class="text-warn">
            Excluded <strong>{{ excludedTargetIds.size.toLocaleString() }}</strong>
            <button
              type="button"
              class="ml-1.5 underline cursor-pointer"
              @click="clearExclusions"
            >
              Reset
            </button>
          </span>
        </div>
        <label class="inline-flex items-center gap-1.5 text-fg cursor-pointer">
          <input v-model="showOnlyChanged" type="checkbox" class="accent-[var(--accent)]" />
          <span>Only show titles needing rename</span>
        </label>
      </div>

      <div v-if="loadingBulkPreview && !bulkPreview" class="py-10 text-center text-xs font-mono text-muted">
        Scanning library naming compliance…
      </div>
      <div
        v-else-if="bulkPreview && bulkPreview.total_targets_scanned === 0"
        class="py-10 text-center text-xs font-mono text-muted"
      >
        No items with files found in this scope.
      </div>
      <div
        v-else-if="bulkPreview && bulkPreview.items.length === 0"
        class="py-10 text-center text-xs font-mono text-ok"
      >
        All {{ bulkPreview.total_targets_scanned.toLocaleString() }} scanned title(s) already match your naming templates.
      </div>
      <div v-else-if="bulkPreview" class="divide-y divide-border">
        <div v-for="item in bulkPreview.items" :key="targetKey(item)" class="p-3.5 space-y-2">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex items-center gap-2.5 min-w-0">
              <input
                v-if="item.changed_files > 0"
                type="checkbox"
                :checked="isTargetIncluded(targetKey(item))"
                :disabled="Boolean(activeBulkJob)"
                class="accent-[var(--accent)] shrink-0"
                :aria-label="`Include ${item.title} in bulk rename`"
                @change="toggleOrganizeInclude(targetKey(item))"
              />
              <div class="min-w-0">
                <span class="text-sm font-semibold text-fg">{{ item.title }}</span>
                <span v-if="item.year" class="font-mono text-xs text-muted ml-1.5">({{ item.year }})</span>
                <span
                  v-if="item.label && item.label !== 'Default'"
                  class="ml-1.5 font-mono text-[10px] text-muted"
                >
                  · {{ item.label }}
                </span>
                <span
                  v-if="item.changed_files > 0"
                  class="ml-2 px-1.5 py-0.5 font-mono text-[10px] bg-accent/15 text-accent rounded-chip tabular-nums"
                >
                  {{ item.changed_files }} / {{ item.total_files }} file(s)
                </span>
                <span
                  v-else
                  class="ml-2 px-1.5 py-0.5 font-mono text-[10px] bg-ok-soft text-ok rounded-chip"
                >
                  Clean ({{ item.total_files }})
                </span>
              </div>
            </div>
            <div class="flex items-center gap-1.5 shrink-0">
              <button
                v-if="item.changed_files > 0"
                type="button"
                class="btn btn-sm btn-primary"
                :disabled="
                  applyingTargetId === targetKey(item) ||
                  Boolean(activeBulkJob) ||
                  Boolean(config?.read_only_mode)
                "
                @click="handleApplyOrganize(targetKey(item), item.title)"
              >
                <Loader2 v-if="applyingTargetId === targetKey(item)" class="h-3.5 w-3.5 animate-spin" />
                <FolderSync v-else class="h-3.5 w-3.5" />
                <span>Apply</span>
              </button>
            </div>
          </div>

          <div
            v-if="item.items.length > 0"
            class="border border-border bg-bg rounded-ui p-2.5 space-y-1.5 font-mono text-[11px]"
          >
            <div
              v-for="p in expandedDiffIds.has(targetKey(item)) ? item.items : item.items.slice(0, 5)"
              :key="String(p.media_file_id)"
              class="space-y-0.5"
            >
              <div class="text-muted break-all">- {{ p.current_relative_path }}</div>
              <div class="text-ok break-all">+ {{ p.proposed_relative_path }}</div>
            </div>
            <button
              v-if="item.items.length > 5"
              type="button"
              class="text-[11px] font-mono text-accent underline cursor-pointer pt-1"
              @click="toggleDiffExpanded(targetKey(item))"
            >
              {{
                expandedDiffIds.has(targetKey(item))
                  ? 'Show fewer files'
                  : `+${item.items.length - 5} more file(s)`
              }}
            </button>
          </div>
        </div>
      </div>

      <!-- Pagination Footer -->
      <footer
        v-if="bulkPreview && bulkPreview.total > bulkPreview.page_size"
        class="border-t border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs font-mono text-muted tabular-nums"
      >
        <span>
          Page {{ bulkPreview.page }} of {{ organizeTotalPages }} ({{ bulkPreview.total.toLocaleString() }} matching title(s))
        </span>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="organizePage <= 1 || loadingBulkPreview"
            @click="goToOrganizePage(organizePage - 1)"
          >
            <ChevronLeft class="h-3.5 w-3.5" />
            <span>Prev</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="!bulkPreview.has_more || loadingBulkPreview"
            @click="goToOrganizePage(organizePage + 1)"
          >
            <span>Next</span>
            <ChevronRight class="h-3.5 w-3.5" />
          </button>
        </div>
      </footer>
    </section>

    <!-- Tab 5: Import Exclusions -->
    <section v-else class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
        <span class="micro-label">IMPORT EXCLUSIONS ({{ exclusions.length }})</span>
        <button type="button" class="btn btn-sm btn-primary" @click="addExclusionOpen = true">
          <Plus class="h-3.5 w-3.5" />
          <span>Add Exclusion</span>
        </button>
      </header>
      <div v-if="exclusions.length === 0" class="py-10 text-center text-xs font-mono text-muted">
        No import exclusions configured.
      </div>
      <ul v-else class="divide-y divide-border">
        <li
          v-for="ex in exclusions"
          :key="String(ex.id)"
          class="px-4 py-2.5 flex items-center justify-between gap-2 text-xs"
        >
          <div class="min-w-0">
            <span class="font-medium text-fg">{{ ex.title }}</span>
            <span v-if="ex.year" class="font-mono text-muted ml-1">({{ ex.year }})</span>
            <span class="font-mono text-[10px] uppercase text-muted ml-2">{{ ex.media_type }} · TMDB #{{ ex.tmdb_id }}</span>
          </div>
          <button type="button" class="btn btn-sm text-err" @click="handleRemoveExclusion(String(ex.id))">
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </li>
      </ul>
    </section>

    <!-- Add Import Exclusion Modal -->
    <ArchitecturalModal
      :open="addExclusionOpen"
      title="Add Import Exclusion"
      size="sm"
      :busy="addingExclusion"
      @close="addExclusionOpen = false"
    >
      <form class="space-y-3" @submit.prevent="handleAddExclusion">
        <label class="block space-y-1">
          <span class="micro-label">Media Type</span>
          <select v-model="exclusionForm.media_type" class="field text-base sm:text-sm">
            <option value="movie">Movie</option>
            <option value="series">Series</option>
            <option value="anime">Anime</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">TMDB ID</span>
          <input v-model="exclusionForm.tmdb_id" type="number" min="1" class="field font-mono text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Title</span>
          <input v-model="exclusionForm.title" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Year (optional)</span>
          <input v-model="exclusionForm.year" type="number" min="1880" max="2100" class="field font-mono text-base sm:text-sm" />
        </label>
      </form>
      <template #footer>
        <button type="button" class="btn" @click="addExclusionOpen = false">Cancel</button>
        <button type="button" class="btn btn-primary" :disabled="addingExclusion" @click="handleAddExclusion">
          Add Exclusion
        </button>
      </template>
    </ArchitecturalModal>
  </div>
</template>

/**
 * Reactive state and API orchestration for the 4-step Sonarr/Radarr live migration wizard.
 *
 * Keeps the source `*arr` API key strictly in memory (never written to web storage), zeroes
 * it immediately after starting the job and on unmount, tracks progress via SSE (`job.*`)
 * with a bounded 2s polling fallback via `getJob`, and auto-cleans timers on unmount.
 */
import { computed, onBeforeUnmount, reactive, ref } from 'vue';
import {
  inspectArrSource,
  previewArrMigration,
  startArrMigration,
  type ArrConflictPolicyDto,
  type ArrCutoverModeDto,
  type ArrInspectResponseDto,
  type ArrMigrationEntityDiffDto,
  type ArrMigrationPlanBody,
  type ArrMigrationPreviewDto,
  type ArrMigrationScopeDto,
  type ArrRootFolderMappingBody,
  type ArrSourceKindDto,
} from '@/api/arrMigration';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import { cancelJob, getJob, type JobState } from '@/api/system';
import { useSseEvent } from '@/composables/useSseEvent';
import { errorMessage } from '@/lib/api';

export type WizardStep = 1 | 2 | 3 | 4;

export interface RootMappingDraft {
  source_root_path: string;
  library_id: string;
  target_mode: 'existing' | 'create';
  target_root_folder_id: string;
  create_target_root_path: string;
  path_prefix_from: string;
  path_prefix_to: string;
  version_label: string;
}

export interface ArrMigrationReportSummary {
  source_kind: string;
  instance_name?: string | null;
  version: string;
  tags: ArrMigrationEntityDiffDto;
  custom_formats: ArrMigrationEntityDiffDto;
  quality_profiles: ArrMigrationEntityDiffDto;
  delay_profiles: ArrMigrationEntityDiffDto;
  release_profiles: ArrMigrationEntityDiffDto;
  remote_path_mappings: ArrMigrationEntityDiffDto;
  collections: ArrMigrationEntityDiffDto;
  media_items: ArrMigrationEntityDiffDto;
  version_targets: ArrMigrationEntityDiffDto;
  media_files: ArrMigrationEntityDiffDto;
  exclusions: ArrMigrationEntityDiffDto;
  blocklist: ArrMigrationEntityDiffDto;
  metadata_refresh_jobs_enqueued: number;
  read_only_mode_enabled: boolean;
  warnings: string[];
}

const DEFAULT_SCOPE: ArrMigrationScopeDto = {
  import_catalog_and_files: true,
  import_quality_and_cfs: true,
  import_delay_and_release_profiles: true,
  import_exclusions_and_blocklist: true,
  import_remote_path_mappings: true,
  import_naming_and_management: true,
  enqueue_metadata_refresh: true,
};

function isTerminalJobState(state: JobState | null): boolean {
  return state === 'succeeded' || state === 'failed' || state === 'cancelled';
}

export function useArrMigrationWizard() {
  const step = ref<WizardStep>(1);
  const error = ref('');

  // Step 1 — connection (API key held strictly in memory).
  const sourceKind = ref<'auto' | ArrSourceKindDto>('auto');
  const baseUrl = ref('');
  const apiKey = ref('');
  const allowInsecureTls = ref(false);
  const inspecting = ref(false);
  const inspectResult = ref<ArrInspectResponseDto | null>(null);

  // Step 2 — mapping, conflict policy, cutover safety & scope.
  const libraries = ref<LibraryResponse[]>([]);
  const loadingLibraries = ref(false);
  const rootMappings = ref<RootMappingDraft[]>([]);
  const conflictPolicy = ref<ArrConflictPolicyDto>('reuse_identical');
  const cutoverMode = ref<ArrCutoverModeDto>('normal');
  const scope = reactive<ArrMigrationScopeDto>({ ...DEFAULT_SCOPE });
  const previewing = ref(false);

  // Step 3 — dry-run report.
  const previewResult = ref<ArrMigrationPreviewDto | null>(null);
  const starting = ref(false);

  // Step 4 — live job tracking.
  const activeJobId = ref<string | null>(null);
  const jobState = ref<JobState | null>(null);
  const progressPct = ref(0);
  const progressMessage = ref('');
  const jobError = ref('');
  const finalReport = ref<ArrMigrationReportSummary | null>(null);
  const cancelling = ref(false);

  let pollTimer: ReturnType<typeof setInterval> | null = null;
  let disposed = false;

  const detectedKind = computed<ArrSourceKindDto | null>(
    () => inspectResult.value?.source_kind ?? (sourceKind.value === 'auto' ? null : sourceKind.value),
  );

  const compatibleLibraries = computed(() => {
    const kind = detectedKind.value;
    if (!kind) return libraries.value;
    return libraries.value.filter((lib) =>
      kind === 'sonarr'
        ? lib.media_type === 'series' || lib.media_type === 'anime'
        : lib.media_type === 'movie',
    );
  });

  const canStart = computed(
    () =>
      previewResult.value !== null &&
      previewResult.value.root_mapping_issues.length === 0 &&
      !starting.value,
  );

  const isJobRunning = computed(
    () => activeJobId.value !== null && !isTerminalJobState(jobState.value),
  );

  function stopPolling(): void {
    if (pollTimer !== null) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
  }

  function clearSecret(): void {
    apiKey.value = '';
  }

  function buildPlanBody(): ArrMigrationPlanBody {
    const mappedRoots: ArrRootFolderMappingBody[] = rootMappings.value.map((m) => ({
      source_root_path: m.source_root_path.trim(),
      library_id: m.library_id,
      target_root_folder_id:
        m.target_mode === 'existing' && m.target_root_folder_id ? m.target_root_folder_id : null,
      create_target_root_path:
        m.target_mode === 'create' && m.create_target_root_path.trim()
          ? m.create_target_root_path.trim()
          : null,
      path_prefix_from: m.path_prefix_from.trim() || null,
      path_prefix_to: m.path_prefix_to.trim() || null,
      version_label: m.version_label.trim() || null,
    }));
    return {
      source_kind: detectedKind.value,
      base_url: baseUrl.value.trim(),
      api_key: apiKey.value.trim(),
      allow_insecure_tls: allowInsecureTls.value,
      root_mappings: mappedRoots,
      conflict_policy: conflictPolicy.value,
      cutover_mode: cutoverMode.value,
      scope: { ...scope },
    };
  }

  let pollSeq = 0;

  async function runInspect(): Promise<void> {
    error.value = '';
    if (!baseUrl.value.trim() || !apiKey.value.trim()) {
      error.value = 'Enter both the source server URL and API key.';
      return;
    }
    inspecting.value = true;
    try {
      const res = await inspectArrSource({
        source_kind: sourceKind.value === 'auto' ? null : sourceKind.value,
        base_url: baseUrl.value.trim(),
        api_key: apiKey.value.trim(),
        allow_insecure_tls: allowInsecureTls.value,
      });
      if (disposed) return;
      inspectResult.value = res;
      previewResult.value = null;
      rootMappings.value = [];
    } catch (err) {
      if (disposed) return;
      error.value = errorMessage(err, 'Failed to connect to source server.');
    } finally {
      if (!disposed) inspecting.value = false;
    }
  }

  async function goToMapping(): Promise<void> {
    if (!inspectResult.value) return;
    error.value = '';
    loadingLibraries.value = true;
    try {
      const libs = await listLibraries();
      if (disposed) return;
      libraries.value = libs;
      const compat = compatibleLibraries.value;
      const defaultLib = compat[0] ?? null;
      const defaultRf = defaultLib?.root_folders?.[0] ?? null;
      if (rootMappings.value.length === 0) {
        rootMappings.value = inspectResult.value.root_folders.map((rf) => ({
          source_root_path: rf.path,
          library_id: defaultLib ? String(defaultLib.id) : '',
          target_mode: defaultRf ? 'existing' : 'create',
          target_root_folder_id: defaultRf ? String(defaultRf.id) : '',
          create_target_root_path: defaultRf ? '' : rf.path,
          path_prefix_from: '',
          path_prefix_to: '',
          version_label: 'Standard',
        }));
      }
      step.value = 2;
    } catch (err) {
      if (disposed) return;
      error.value = errorMessage(err, 'Failed to load Marquee libraries.');
    } finally {
      if (!disposed) loadingLibraries.value = false;
    }
  }

  function onLibraryChange(idx: number, libId: string): void {
    const row = rootMappings.value[idx];
    if (!row) return;
    row.library_id = libId;
    const lib = libraries.value.find((l) => String(l.id) === libId);
    const firstRf = lib?.root_folders?.[0] ?? null;
    if (firstRf) {
      row.target_mode = 'existing';
      row.target_root_folder_id = String(firstRf.id);
    } else {
      row.target_mode = 'create';
      row.target_root_folder_id = '';
    }
  }

  async function runPreview(): Promise<void> {
    error.value = '';
    if (!apiKey.value.trim()) {
      error.value = 'API key is required to run preview. Return to Step 1 to re-enter it.';
      return;
    }
    previewing.value = true;
    try {
      const res = await previewArrMigration(buildPlanBody());
      if (disposed) return;
      previewResult.value = res;
      step.value = 3;
    } catch (err) {
      if (disposed) return;
      error.value = errorMessage(err, 'Failed to compute migration preview.');
    } finally {
      if (!disposed) previewing.value = false;
    }
  }

  async function refreshActiveJob(): Promise<void> {
    const id = activeJobId.value;
    if (!id || disposed || isTerminalJobState(jobState.value)) return;
    const seq = ++pollSeq;
    try {
      const job = await getJob(id);
      if (disposed || activeJobId.value !== id || seq !== pollSeq || isTerminalJobState(jobState.value)) {
        return;
      }
      jobState.value = job.state;
      if (job.progress_total > 0) {
        progressPct.value = Math.min(100, Math.round((job.progress_current / job.progress_total) * 100));
      }
      if (job.progress_message) {
        progressMessage.value = job.progress_message;
      }
      if (job.state === 'succeeded') {
        jobError.value = '';
        progressPct.value = 100;
        finalReport.value = (job.result ?? null) as ArrMigrationReportSummary | null;
        stopPolling();
      } else if (job.state === 'failed' || job.state === 'cancelled') {
        jobError.value = job.error_message || `Migration job ${job.state}.`;
        stopPolling();
      } else {
        jobError.value = '';
      }
    } catch (err) {
      if (disposed || seq !== pollSeq || isTerminalJobState(jobState.value)) return;
      jobError.value = errorMessage(err, 'Failed to poll migration job status.');
    }
  }

  async function runStart(): Promise<void> {
    if (!canStart.value) return;
    error.value = '';
    jobError.value = '';
    finalReport.value = null;
    starting.value = true;
    try {
      const res = await startArrMigration(buildPlanBody());
      if (disposed) return;
      // Clear secret immediately once accepted by server memory vault.
      clearSecret();
      pollSeq = 0;
      activeJobId.value = res.job_id;
      jobState.value = 'queued';
      progressPct.value = 0;
      progressMessage.value = 'Migration job queued…';
      step.value = 4;
      stopPolling();
      pollTimer = setInterval(() => void refreshActiveJob(), 2000);
      void refreshActiveJob();
    } catch (err) {
      if (disposed) return;
      error.value = errorMessage(err, 'Failed to start migration job.');
    } finally {
      if (!disposed) starting.value = false;
    }
  }

  async function handleCancelJob(): Promise<void> {
    if (!activeJobId.value || cancelling.value) return;
    cancelling.value = true;
    try {
      await cancelJob(activeJobId.value);
      await refreshActiveJob();
    } catch (err) {
      if (!disposed) {
        jobError.value = errorMessage(err, 'Failed to cancel migration job.');
      }
    } finally {
      if (!disposed) cancelling.value = false;
    }
  }

  function resetWizard(): void {
    stopPolling();
    clearSecret();
    pollSeq = 0;
    step.value = 1;
    error.value = '';
    baseUrl.value = '';
    allowInsecureTls.value = false;
    inspectResult.value = null;
    rootMappings.value = [];
    conflictPolicy.value = 'reuse_identical';
    cutoverMode.value = 'normal';
    Object.assign(scope, DEFAULT_SCOPE);
    previewResult.value = null;
    activeJobId.value = null;
    jobState.value = null;
    progressPct.value = 0;
    progressMessage.value = '';
    jobError.value = '';
    finalReport.value = null;
  }

  useSseEvent('job.progress', (ev) => {
    if (activeJobId.value && ev.job_id === activeJobId.value && !isTerminalJobState(jobState.value)) {
      if (ev.total > 0) {
        progressPct.value = Math.min(100, Math.round((ev.current / ev.total) * 100));
      }
      if (ev.message) {
        progressMessage.value = ev.message;
      }
    }
  });

  useSseEvent('job.completed', (ev) => {
    if (activeJobId.value && ev.job_id === activeJobId.value) {
      void refreshActiveJob();
    }
  });

  useSseEvent('job.failed', (ev) => {
    if (activeJobId.value && ev.job_id === activeJobId.value) {
      jobError.value = ev.error;
      void refreshActiveJob();
    }
  });

  onBeforeUnmount(() => {
    disposed = true;
    stopPolling();
    clearSecret();
  });

  return {
    step,
    error,
    sourceKind,
    baseUrl,
    apiKey,
    allowInsecureTls,
    inspecting,
    inspectResult,
    libraries,
    compatibleLibraries,
    loadingLibraries,
    rootMappings,
    conflictPolicy,
    cutoverMode,
    scope,
    previewing,
    previewResult,
    starting,
    canStart,
    activeJobId,
    jobState,
    progressPct,
    progressMessage,
    jobError,
    finalReport,
    cancelling,
    isJobRunning,
    runInspect,
    goToMapping,
    onLibraryChange,
    runPreview,
    runStart,
    handleCancelJob,
    resetWizard,
  };
}

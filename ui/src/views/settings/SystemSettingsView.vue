<script setup lang="ts">
/**
 * System status, background tasks, backups, dead-outbox, and log viewer settings view (`/settings/system`).
 *
 * Uses `useAuthStore` and `useSseEvent` to monitor health, storage, schedules, jobs, and redacted logs.
 * Route requires `system.settings`; restoring backups additionally requires an interactive Admin session (`system.users`).
 */
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import {
  AlertTriangle,
  Archive,
  ArrowRight,
  Check,
  CheckCircle2,
  Copy,
  Download,
  ExternalLink,
  GitBranch,
  Loader2,
  Play,
  RefreshCw,
  RotateCcw,
  Search,
  Sparkles,
  Trash2,
  Upload,
} from 'lucide-vue-next';
import { RouterLink } from 'vue-router';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import DataAttributionsCard from '@/components/common/DataAttributionsCard.vue';
import WhatsNewModal from '@/components/common/WhatsNewModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import { getGeneralSettings, putGeneralSettings } from '@/api/settings';
import { copyToClipboard } from '@/lib/clipboard';
import { useAuthStore } from '@/stores/auth';
import {
  backupDownloadUrl,
  createBackup,
  deleteBackup,
  getChangelog,
  getDiagnostics,
  getDiskSpace,
  getSystemHealth,
  getSystemStatus,
  getUpdateCheck,
  healthSourceToSettingsRoute,
  listBackups,
  listLogFiles,
  listSchedules,
  logFileDownloadUrl,
  restoreBackup,
  restoreBackupUpload,
  runSchedule,
  saveUpdateBranch,
  tailLogs,
  type BackupEntryResponse,
  type ChangelogEntryDto,
  type DiskSpaceResponse,
  type HealthCheckResponse,
  type JobScheduleResponse,
  type LogFileResponse,
  type SystemDiagnosticsResponse,
  type SystemStatusResponse,
  type UpdateCheckResponse,
} from '@/api/system';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatDateTime, formatDuration, formatRelative } from '@/lib/format';

const auth = useAuthStore();
const canRestoreBackups = computed(() => auth.hasPermission('system.users'));

const TASK_META: Record<string, { label: string; description: string }> = {
  session_cleanup: {
    label: 'Session Cleanup',
    description: 'Prune expired user login sessions from the database.',
  },
  audit_log_pruning: {
    label: 'Audit Log Pruning',
    description: 'Trim aged security audit log entries past retention.',
  },
  housekeeping_pruning: {
    label: 'Housekeeping & Job Pruning',
    description: 'Clean up completed job history and delivered outbox events.',
  },
  config_backup: {
    label: 'Scheduled Config Backup',
    description: 'Create an automatic snapshot of Marquee settings.',
  },
  recycle_bin_cleanup: {
    label: 'Recycle Bin Cleanup',
    description: 'Delete recycled media files older than your retention window.',
  },
  completed_download_handling: {
    label: 'Completed Download Handling',
    description: 'Poll download clients, import finished releases, and clean stalled items.',
  },
  process_delayed_grabs: {
    label: 'Process Delayed Grabs',
    description: 'Evaluate releases held by Delay Profiles and grab ready candidates.',
  },
  rss_sync: {
    label: 'RSS Sync',
    description: 'Fetch latest indexer RSS feeds and grab matching wanted releases.',
  },
  missing_upgrade_sweep: {
    label: 'Missing & Upgrade Sweep',
    description: 'Search indexers for monitored missing items and quality upgrades.',
  },
  profile_sync: {
    label: 'Community Profile Sync',
    description: 'Refresh TRaSH Guides, Profilarr, and Bad Groups feeds.',
  },
  prowlarr_sync: {
    label: 'Prowlarr Sync',
    description: 'Sync indexers and download clients from Prowlarr.',
  },
  anime_mapping_sync: {
    label: 'Anime ID Mapping Sync',
    description: 'Refresh Fribb TMDB / AniList / MAL / AniDB mappings.',
  },
  imdb_ratings_sync: {
    label: 'IMDb Ratings Sync',
    description: 'Update ratings from the public non-commercial IMDb dataset.',
  },
  metadata_refresh: {
    label: 'Metadata Refresh',
    description: 'Refresh catalog titles, episode air dates, and artwork from TMDB/TVMaze.',
  },
  library_rescan: {
    label: 'Library Disk Rescan',
    description: 'Scan configured root folders for new, moved, or removed files.',
  },
  collection_sync: {
    label: 'Collection Sync',
    description: 'Refresh TMDB movie collections and monitored sequels.',
  },
  plex_watchlist_sync: {
    label: 'Plex Watchlist Sync',
    description: 'Sync Plex Discover Watchlists for linked users and process auto-requests.',
  },
  mdblist_watchlist_sync: {
    label: 'MDBList Watchlist Sync',
    description: 'Sync linked MDBList Watchlists and process user auto-requests.',
  },
  trakt_watchlist_sync: {
    label: 'Trakt Watchlist Sync',
    description: 'Sync linked Trakt Watchlists (with OAuth token refresh) and process auto-requests.',
  },
  import_list_sync_all: {
    label: 'Import Lists Sweep',
    description: 'Sync due MDBList and Trakt import lists into Discover shelves, libraries, or requests.',
  },
};

function taskLabel(taskKey: string): string {
  return TASK_META[taskKey]?.label ?? taskKey;
}

function taskDescription(taskKey: string): string | null {
  return TASK_META[taskKey]?.description ?? null;
}

const activeTab = ref<'status' | 'tasks' | 'backups' | 'logs'>('status');
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const status = ref<SystemStatusResponse | null>(null);
const diagnostics = ref<SystemDiagnosticsResponse | null>(null);
const healthChecks = ref<HealthCheckResponse[]>([]);
const diskSpaces = ref<DiskSpaceResponse[]>([]);
const updateInfo = ref<UpdateCheckResponse | null>(null);
const updateBranchInput = ref('');
const checkingUpdates = ref(false);
const savingUpdateBranch = ref(false);
const updateError = ref('');
const changelogModalOpen = ref(false);
const changelogModalTitle = ref("What's New");
const changelogModalSubtitle = ref<string | null>(null);
const changelogModalEntries = ref<ChangelogEntryDto[]>([]);
const changelogModalCommitUrl = ref<string | null>(null);
const changelogModalPreview = ref(false);
const schedules = ref<JobScheduleResponse[]>([]);
const backups = ref<BackupEntryResponse[]>([]);
const logFiles = ref<LogFileResponse[]>([]);
const selectedLogFile = ref('');
const logLines = ref<string[]>([]);
const logTotalMatched = ref(0);
const logLineCount = ref(200);
const logLevelFilter = ref('');
const logSearch = ref('');
const liveLogLevel = ref('info');
const savingLogLevel = ref(false);
const autoRefreshLogs = ref(false);
let logRefreshTimer: ReturnType<typeof setInterval> | null = null;

const uploadInput = ref<HTMLInputElement | null>(null);
const pendingUpload = ref<{ filename: string; content: string } | null>(null);

const busyKey = ref<string | null>(null);
const confirmAction = ref<{ kind: 'restore' | 'delete' | 'upload_restore'; filename: string } | null>(null);
const confirmError = ref<string | null>(null);

function requestBackupAction(action: { kind: 'restore' | 'delete' | 'upload_restore'; filename: string }): void {
  confirmError.value = null;
  confirmAction.value = action;
}

function closeConfirmModal(): void {
  confirmAction.value = null;
  confirmError.value = null;
  pendingUpload.value = null;
}

async function runUpdateCheck(refresh: boolean, branchOverride?: string): Promise<void> {
  checkingUpdates.value = true;
  updateError.value = '';
  try {
    const res = await getUpdateCheck({
      branch: branchOverride,
      refresh: refresh || undefined,
    });
    updateInfo.value = res;
    if (!updateBranchInput.value || !branchOverride) {
      updateBranchInput.value = res.branch;
    }
  } catch (err) {
    updateError.value = err instanceof ApiClientError ? err.message : 'Failed to check for updates';
  } finally {
    checkingUpdates.value = false;
  }
}

async function handleSaveUpdateBranch(branch?: string): Promise<void> {
  const target = (branch ?? updateBranchInput.value).trim();
  if (!target) return;
  savingUpdateBranch.value = true;
  updateError.value = '';
  try {
    const saved = await saveUpdateBranch(target);
    updateBranchInput.value = saved.branch;
    await runUpdateCheck(true, saved.branch);
  } catch (err) {
    updateError.value = err instanceof ApiClientError ? err.message : 'Invalid branch name';
  } finally {
    savingUpdateBranch.value = false;
  }
}

async function openFullChangelog(): Promise<void> {
  try {
    const cl = await getChangelog();
    changelogModalTitle.value = `Marquee Changelog (v${cl.current_version})`;
    changelogModalSubtitle.value = 'Release history — New, Improved, and Fixed';
    changelogModalEntries.value = cl.entries;
    changelogModalCommitUrl.value = null;
    changelogModalPreview.value = false;
    changelogModalOpen.value = true;
  } catch (err) {
    updateError.value = err instanceof ApiClientError ? err.message : 'Failed to load changelog';
  }
}

function openIncomingPreview(): void {
  const info = updateInfo.value;
  if (!info?.latest_changelog) return;
  changelogModalTitle.value = `Incoming Update · v${info.latest_changelog.version}`;
  changelogModalSubtitle.value = info.latest_sha
    ? `Branch ${info.branch} · commit ${info.latest_sha.slice(0, 8)}`
    : `Branch ${info.branch}`;
  changelogModalEntries.value = [info.latest_changelog];
  changelogModalCommitUrl.value = info.commit_url ?? null;
  changelogModalPreview.value = true;
  changelogModalOpen.value = true;
}

const filteredLogLines = computed(() => {
  const q = logSearch.value.trim().toLowerCase();
  if (!q) return logLines.value;
  return logLines.value.filter((line) => line.toLowerCase().includes(q));
});

const tabs = computed(() => [
  { id: 'status', label: 'Status & Health', count: healthChecks.value.length || undefined },
  { id: 'tasks', label: 'Scheduled Tasks', count: schedules.value.length },
  { id: 'backups', label: 'Backups', count: backups.value.length },
  { id: 'logs', label: 'Logs', count: logFiles.value.length },
]);

async function loadTab(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    if (activeTab.value === 'status') {
      const [st, diag, hc, ds] = await Promise.all([
        getSystemStatus(),
        getDiagnostics(),
        getSystemHealth(),
        getDiskSpace(),
      ]);
      status.value = st;
      diagnostics.value = diag;
      healthChecks.value = hc;
      diskSpaces.value = ds;
      void runUpdateCheck(false);
    } else if (activeTab.value === 'tasks') {
      schedules.value = await listSchedules();
    } else if (activeTab.value === 'backups') {
      backups.value = await listBackups();
    } else {
      const [files, gen] = await Promise.all([
        listLogFiles(),
        getGeneralSettings().catch(() => null),
      ]);
      logFiles.value = files;
      if (gen) {
        liveLogLevel.value = gen.log_level;
        savedLogLevel.value = gen.log_level;
      }
      if (!selectedLogFile.value && logFiles.value[0]) {
        selectedLogFile.value = logFiles.value[0].filename;
      }
      await loadLogTail();
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load system info.';
  } finally {
    loading.value = false;
  }
}

async function handleRunTask(taskKey: string): Promise<void> {
  busyKey.value = taskKey;
  error.value = '';
  feedback.value = '';
  try {
    const res = await runSchedule(taskKey);
    feedback.value = `Task "${taskKey}" queued (job #${res.job_id}).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : `Failed to trigger "${taskKey}".`;
  } finally {
    busyKey.value = null;
  }
}

async function handleCreateBackup(): Promise<void> {
  busyKey.value = 'backup';
  feedback.value = '';
  try {
    const res = await createBackup();
    feedback.value = `Backup queued (job #${res.job_id}).`;
    await loadTab();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Backup failed.';
  } finally {
    busyKey.value = null;
  }
}

async function onBackupFilePicked(ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = '';
  if (!file) return;
  try {
    const content = await file.text();
    pendingUpload.value = { filename: file.name, content };
    requestBackupAction({ kind: 'upload_restore', filename: file.name });
  } catch {
    error.value = 'Failed to read selected backup file.';
  }
}

async function executeBackupAction(): Promise<void> {
  if (!confirmAction.value) return;
  const { kind, filename } = confirmAction.value;
  busyKey.value = filename;
  confirmError.value = null;
  error.value = '';
  feedback.value = '';
  try {
    if (kind === 'restore') {
      const res = await restoreBackup(filename);
      feedback.value = `Restored ${res.settings_restored} settings from "${filename}".`;
    } else if (kind === 'upload_restore' && pendingUpload.value) {
      const res = await restoreBackupUpload(pendingUpload.value);
      pendingUpload.value = null;
      feedback.value = `Restored ${res.settings_restored} settings from uploaded file "${filename}".`;
    } else {
      await deleteBackup(filename);
      feedback.value = `Deleted backup "${filename}".`;
    }
    closeConfirmModal();
    await loadTab();
  } catch (err) {
    confirmError.value = err instanceof ApiClientError ? err.message : 'Backup operation failed.';
  } finally {
    busyKey.value = null;
  }
}

async function loadLogTail(silent = false): Promise<void> {
  if (!silent) error.value = '';
  try {
    const res = await tailLogs({
      filename: selectedLogFile.value || undefined,
      lines: logLineCount.value,
      level: logLevelFilter.value || undefined,
    });
    logLines.value = res.lines;
    logTotalMatched.value = res.total_matched;
  } catch (err) {
    if (!silent) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load log lines.';
    }
  }
}

function stopLogAutoRefresh(): void {
  if (logRefreshTimer !== null) {
    clearInterval(logRefreshTimer);
    logRefreshTimer = null;
  }
}

function syncLogAutoRefresh(): void {
  stopLogAutoRefresh();
  if (autoRefreshLogs.value && activeTab.value === 'logs') {
    logRefreshTimer = setInterval(() => {
      void loadLogTail(true);
    }, 5000);
  }
}

const savedLogLevel = ref('info');
const copiedLogs = ref(false);
let copiedLogsTimer: ReturnType<typeof setTimeout> | null = null;

const logDownloadFilename = computed(() => {
  const f = selectedLogFile.value;
  if (!f) return 'marquee.txt';
  if (f.endsWith('.log') || f.endsWith('.json')) {
    return `${f.replace(/\.(log|json)$/i, '')}.txt`;
  }
  return f.endsWith('.txt') ? f : `${f}.txt`;
});

async function copyVisibleLogs(): Promise<void> {
  const text = filteredLogLines.value.join('\n');
  if (!text) return;
  const ok = await copyToClipboard(text);
  if (ok) {
    copiedLogs.value = true;
    if (copiedLogsTimer !== null) clearTimeout(copiedLogsTimer);
    copiedLogsTimer = setTimeout(() => {
      copiedLogs.value = false;
      copiedLogsTimer = null;
    }, 2000);
  }
}

async function updateLiveLogLevel(): Promise<void> {
  savingLogLevel.value = true;
  error.value = '';
  feedback.value = '';
  const previousLevel = savedLogLevel.value;
  try {
    const current = await getGeneralSettings();
    await putGeneralSettings({ ...current, log_level: liveLogLevel.value });
    savedLogLevel.value = liveLogLevel.value;
    feedback.value = `Live log level updated to "${liveLogLevel.value}".`;
  } catch (err) {
    liveLogLevel.value = previousLevel;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to update log level.';
  } finally {
    savingLogLevel.value = false;
  }
}

useSseEvent('job.completed', (ev) => {
  if (activeTab.value === 'backups' && ev.kind.toLowerCase().includes('backup')) {
    void loadTab();
  }
});

watch(activeTab, () => {
  syncLogAutoRefresh();
  void loadTab();
});
watch(autoRefreshLogs, syncLogAutoRefresh);
watch([selectedLogFile, logLineCount, logLevelFilter], () => {
  if (activeTab.value === 'logs') void loadLogTail();
});
onMounted(() => void loadTab());
onUnmounted(() => {
  stopLogAutoRefresh();
  if (copiedLogsTimer !== null) {
    clearTimeout(copiedLogsTimer);
    copiedLogsTimer = null;
  }
});
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Inspect runtime health, storage volumes, background schedules, encrypted backups, and live log tails.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="System sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading system data…</div>

    <!-- Tab 1: Status & Health -->
    <section v-else-if="activeTab === 'status'" class="space-y-4">
      <div v-if="status" class="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-6 gap-3">
        <div class="border border-border bg-card rounded-ui p-3 space-y-1">
          <div class="micro-label">VERSION</div>
          <div class="font-mono text-sm font-semibold text-fg">{{ status.version }}</div>
          <div v-if="status.git_sha" class="font-mono text-[11px] text-muted">
            {{ status.git_sha.slice(0, 8) }}<span v-if="status.git_branch"> · {{ status.git_branch }}</span>
          </div>
        </div>
        <div class="border border-border bg-card rounded-ui p-3 space-y-1">
          <div class="micro-label">DATABASE</div>
          <div class="font-mono text-sm font-semibold uppercase text-fg">{{ status.database_backend }}</div>
        </div>
        <div class="border border-border bg-card rounded-ui p-3 space-y-1">
          <div class="micro-label">UPTIME</div>
          <div class="font-mono text-sm font-semibold tabular-nums text-fg">{{ formatDuration(status.uptime_seconds) }}</div>
        </div>
        <div class="border border-border bg-card rounded-ui p-3 space-y-1">
          <div class="micro-label">FFPROBE</div>
          <div class="font-mono text-sm font-semibold" :class="status.ffprobe_available ? 'text-ok' : 'text-warn'">
            {{ status.ffprobe_available ? 'Available' : 'Missing' }}
          </div>
        </div>
        <div class="border border-border bg-card rounded-ui p-3 space-y-1">
          <div class="micro-label">SECRET KEY</div>
          <div class="font-mono text-sm font-semibold uppercase text-fg">{{ status.secret_key_source }}</div>
        </div>
        <div class="border border-border bg-card rounded-ui p-3 space-y-1">
          <div class="micro-label">PLATFORM</div>
          <div class="font-mono text-xs font-semibold text-fg">{{ status.os }}/{{ status.arch }}</div>
        </div>
      </div>

      <div v-if="status" class="border border-border bg-card rounded-ui px-4 py-2.5 font-mono text-xs flex flex-wrap justify-between gap-2">
        <span class="text-muted">Config Directory</span>
        <span class="text-fg break-all">{{ status.config_dir }}</span>
      </div>

      <!-- Version & Branch Update Check -->
      <div class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="border-b border-border bg-obi px-4 py-2 flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <GitBranch class="h-3.5 w-3.5 text-muted" />
            <span class="micro-label">UPDATES &amp; TRACKED BRANCH</span>
          </div>
          <div class="flex items-center gap-1.5">
            <button
              v-for="preset in ['main', 'develop']"
              :key="preset"
              type="button"
              class="btn btn-sm font-mono"
              :class="updateBranchInput === preset ? 'btn-primary' : ''"
              :disabled="savingUpdateBranch || checkingUpdates"
              @click="handleSaveUpdateBranch(preset)"
            >
              {{ preset }}
            </button>
          </div>
        </header>
        <div class="p-4 space-y-3 text-xs">
          <form class="flex flex-wrap items-center gap-2" @submit.prevent="handleSaveUpdateBranch()">
            <input
              v-model="updateBranchInput"
              type="text"
              class="field font-mono text-base sm:text-sm flex-1 min-w-[180px]"
              placeholder="Branch name (e.g. main, develop)"
              aria-label="Tracked GitHub branch"
              autocomplete="off"
            />
            <button
              type="submit"
              class="btn btn-sm btn-primary shrink-0"
              :disabled="savingUpdateBranch || checkingUpdates || !updateBranchInput.trim()"
            >
              <Loader2 v-if="savingUpdateBranch" class="h-3.5 w-3.5 animate-spin" />
              <Check v-else class="h-3.5 w-3.5" />
              <span>Save Branch</span>
            </button>
            <button
              type="button"
              class="btn btn-sm shrink-0"
              :disabled="checkingUpdates || savingUpdateBranch"
              @click="runUpdateCheck(true)"
            >
              <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': checkingUpdates }" />
              <span>Check Now</span>
            </button>
            <button
              type="button"
              class="btn btn-sm shrink-0"
              @click="openFullChangelog()"
            >
              <Sparkles class="h-3.5 w-3.5" />
              <span>What's New</span>
            </button>
          </form>

          <p v-if="updateError" class="text-err font-mono">{{ updateError }}</p>
          <div v-else-if="checkingUpdates && !updateInfo" class="text-muted font-mono flex items-center gap-2">
            <Loader2 class="h-3.5 w-3.5 animate-spin" />
            <span>Checking GitHub branch…</span>
          </div>
          <div v-else-if="updateInfo" class="space-y-2">
            <div v-if="updateInfo.error" class="flex items-center gap-2 text-warn font-mono">
              <AlertTriangle class="h-4 w-4 shrink-0" />
              <span>{{ updateInfo.error }}</span>
            </div>
            <div v-else-if="updateInfo.update_available" class="rounded-ui border border-warn/40 bg-warn/10 p-3 space-y-1.5">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-2 font-mono font-semibold text-warn">
                  <AlertTriangle class="h-4 w-4 shrink-0" />
                  <span>
                    Update available on <span class="text-fg">{{ updateInfo.branch }}</span>
                    <template v-if="updateInfo.latest_version"> (v{{ updateInfo.latest_version }})</template>
                  </span>
                </div>
                <div class="flex items-center gap-2 shrink-0">
                  <button
                    v-if="updateInfo.latest_changelog"
                    type="button"
                    class="btn btn-sm btn-primary shrink-0"
                    @click="openIncomingPreview()"
                  >
                    <Sparkles class="h-3.5 w-3.5" />
                    <span>Preview Changes</span>
                  </button>
                  <a
                    v-if="updateInfo.commit_url"
                    :href="updateInfo.commit_url"
                    target="_blank"
                    rel="noopener noreferrer"
                    class="btn btn-sm shrink-0"
                  >
                    <ExternalLink class="h-3.5 w-3.5" />
                    <span>View Commit</span>
                  </a>
                </div>
              </div>
              <div class="font-mono text-muted flex flex-wrap gap-x-4 gap-y-1">
                <span>
                  Running: <strong class="text-fg">{{ updateInfo.current_version }}</strong>
                  <template v-if="updateInfo.current_sha"> ({{ updateInfo.current_sha.slice(0, 8) }})</template>
                </span>
                <span v-if="updateInfo.latest_sha">
                  Latest: <strong class="text-fg">{{ updateInfo.latest_sha.slice(0, 8) }}</strong>
                  <template v-if="updateInfo.latest_commit_date"> · {{ formatRelative(updateInfo.latest_commit_date) }}</template>
                </span>
              </div>
              <div v-if="updateInfo.latest_commit_message" class="text-fg break-words">
                {{ updateInfo.latest_commit_message }}
              </div>
            </div>
            <div v-else class="flex flex-wrap items-center justify-between gap-2 font-mono text-ok">
              <div class="flex items-center gap-2">
                <CheckCircle2 class="h-4 w-4 shrink-0" />
                <span>
                  Up to date with <strong class="text-fg">{{ updateInfo.branch }}</strong>
                  <template v-if="updateInfo.latest_sha"> ({{ updateInfo.latest_sha.slice(0, 8) }})</template>
                </span>
              </div>
              <span class="text-[11px] text-muted">Checked {{ formatRelative(updateInfo.checked_at) }}</span>
            </div>
          </div>
        </div>
      </div>

      <!-- Health Checks -->
      <div class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="border-b border-border bg-obi px-4 py-2">
          <span class="micro-label">HEALTH CHECKS</span>
        </header>
        <div v-if="healthChecks.length === 0" class="p-4 text-xs font-mono text-ok flex items-center gap-2">
          <CheckCircle2 class="h-4 w-4" />
          <span>No health issues detected.</span>
        </div>
        <ul v-else class="divide-y divide-border">
          <li
            v-for="(h, i) in healthChecks"
            :key="i"
            class="px-4 py-2.5 flex items-center justify-between gap-3 text-xs"
          >
            <div class="flex items-start gap-2 min-w-0">
              <AlertTriangle
                class="h-4 w-4 shrink-0 mt-0.5"
                :class="h.severity === 'error' ? 'text-err' : 'text-warn'"
              />
              <div class="min-w-0">
                <div class="font-mono text-[11px] text-muted">{{ h.source }}</div>
                <div class="text-fg break-words">{{ h.message }}</div>
              </div>
            </div>
            <RouterLink :to="healthSourceToSettingsRoute(h.source)" class="btn btn-sm shrink-0">
              <span>Inspect</span>
              <ArrowRight class="h-3 w-3" />
            </RouterLink>
          </li>
        </ul>
      </div>

      <!-- Disk Space -->
      <div v-if="diskSpaces.length" class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="border-b border-border bg-obi px-4 py-2">
          <span class="micro-label">DISK SPACE</span>
        </header>
        <div class="p-4 space-y-3">
          <div v-for="d in diskSpaces" :key="d.path" class="space-y-1 font-mono text-xs">
            <div class="flex items-center justify-between gap-2">
              <span class="text-fg break-all">{{ d.label || d.path }}</span>
              <span class="text-muted tabular-nums shrink-0">
                {{ formatBytes(d.free_bytes) }} free / {{ formatBytes(d.total_bytes) }}
              </span>
            </div>
            <div class="h-1.5 w-full bg-chip rounded-[1px] overflow-hidden">
              <div
                class="h-full bg-accent"
                :style="{ width: `${d.total_bytes > 0 ? Math.min(100, Math.round((d.used_bytes / d.total_bytes) * 100)) : 0}%` }"
              />
            </div>
          </div>
        </div>
      </div>

      <!-- Diagnostics Counts -->
      <div v-if="diagnostics" class="border border-border bg-card rounded-ui p-4 font-mono text-xs text-muted flex flex-wrap gap-x-5 gap-y-1.5 tabular-nums">
        <span>Libraries: <strong class="text-fg">{{ diagnostics.libraries }}</strong></span>
        <span>Items: <strong class="text-fg">{{ diagnostics.media_items }}</strong></span>
        <span>Targets: <strong class="text-fg">{{ diagnostics.version_targets }}</strong></span>
        <span>Files: <strong class="text-fg">{{ diagnostics.media_files }}</strong></span>
        <span>Sessions: <strong class="text-fg">{{ diagnostics.active_sessions }}</strong></span>
        <span>Jobs Queued: <strong class="text-fg">{{ diagnostics.jobs_queued }}</strong></span>
        <span>Jobs Running: <strong class="text-fg">{{ diagnostics.jobs_running }}</strong></span>
        <span>Outbox Pending: <strong class="text-fg">{{ diagnostics.outbox_pending }}</strong></span>
      </div>

      <DataAttributionsCard show-license />
    </section>

    <!-- Tab 2: Scheduled Tasks -->
    <section v-else-if="activeTab === 'tasks'" class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="task in schedules"
        :key="task.task_key"
        class="p-3.5 flex items-center justify-between gap-2 text-xs min-w-0"
      >
        <div class="min-w-0 space-y-0.5">
          <div class="flex flex-wrap items-center gap-2">
            <span class="font-semibold text-fg truncate">{{ taskLabel(task.task_key) }}</span>
            <span
              v-if="taskLabel(task.task_key) !== task.task_key"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip"
            >
              {{ task.task_key }}
            </span>
          </div>
          <p v-if="taskDescription(task.task_key)" class="text-xs text-muted">
            {{ taskDescription(task.task_key) }}
          </p>
          <div class="font-mono text-[11px] text-muted tabular-nums">
            Every {{ formatDuration(task.interval_secs) }}
            <template v-if="task.last_run_at"> · Last {{ formatRelative(task.last_run_at) }}</template>
            <template v-if="task.last_status"> ({{ task.last_status }})</template>
          </div>
        </div>
        <button
          type="button"
          class="btn btn-sm shrink-0"
          :disabled="busyKey === task.task_key"
          @click="handleRunTask(task.task_key)"
        >
          <Loader2 v-if="busyKey === task.task_key" class="h-3.5 w-3.5 animate-spin" />
          <Play v-else class="h-3.5 w-3.5" />
          <span>Run Now</span>
        </button>
      </div>
    </section>

    <!-- Tab 3: Backups -->
    <section v-else-if="activeTab === 'backups'" class="space-y-3">
      <div class="flex flex-wrap justify-end gap-2">
        <input
          ref="uploadInput"
          type="file"
          accept=".json,application/json"
          class="hidden"
          @change="onBackupFilePicked"
        />
        <button
          v-if="canRestoreBackups"
          type="button"
          class="btn"
          @click="uploadInput?.click()"
        >
          <Upload class="h-3.5 w-3.5" />
          <span>Upload &amp; Restore</span>
        </button>
        <button type="button" class="btn btn-primary" :disabled="busyKey === 'backup'" @click="handleCreateBackup">
          <Archive class="h-3.5 w-3.5" />
          <span>Create Backup</span>
        </button>
      </div>
      <div class="divide-y divide-border border border-border rounded-ui bg-card">
        <div v-if="backups.length === 0" class="py-10 text-center text-xs font-mono text-muted">
          No backups created yet.
        </div>
        <div
          v-for="b in backups"
          :key="b.filename"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-xs min-w-0"
        >
          <div class="min-w-0 space-y-0.5 font-mono">
            <div class="text-fg break-all">{{ b.filename }}</div>
            <div class="text-[11px] text-muted tabular-nums">
              {{ formatBytes(b.size_bytes) }} · {{ formatDateTime(b.created_at) }}
            </div>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <a :href="backupDownloadUrl(b.filename)" :download="b.filename" class="btn btn-sm">
              <Download class="h-3.5 w-3.5" />
              <span>Download</span>
            </a>
            <button
              v-if="canRestoreBackups"
              type="button"
              class="btn btn-sm"
              @click="requestBackupAction({ kind: 'restore', filename: b.filename })"
            >
              <RotateCcw class="h-3.5 w-3.5" />
              <span>Restore</span>
            </button>
            <button
              type="button"
              class="btn btn-sm text-err"
              :aria-label="`Delete backup ${b.filename}`"
              title="Delete backup"
              @click="requestBackupAction({ kind: 'delete', filename: b.filename })"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- Tab 4: Logs -->
    <section v-else class="space-y-3">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-2 min-w-0">
          <select v-model="selectedLogFile" class="field w-auto max-w-full min-w-0 font-mono text-base sm:text-sm" aria-label="Log file">
            <option v-for="lf in logFiles" :key="lf.filename" :value="lf.filename">
              {{ lf.filename }} ({{ formatBytes(lf.size_bytes) }})
            </option>
          </select>
          <select v-model.number="logLineCount" class="field w-auto max-w-full min-w-0 font-mono text-base sm:text-sm" aria-label="Line count">
            <option :value="100">100 lines</option>
            <option :value="200">200 lines</option>
            <option :value="500">500 lines</option>
            <option :value="1000">1000 lines</option>
          </select>
          <select v-model="logLevelFilter" class="field w-auto max-w-full min-w-0 font-mono text-base sm:text-sm" aria-label="Filter level">
            <option value="">All levels</option>
            <option value="ERROR">ERROR</option>
            <option value="WARN">WARN</option>
            <option value="INFO">INFO</option>
            <option value="DEBUG">DEBUG</option>
            <option value="TRACE">TRACE</option>
          </select>
        </div>

        <div class="flex flex-wrap items-center gap-2 min-w-0">
          <div class="flex items-center gap-1.5 min-w-0">
            <span class="micro-label shrink-0">LIVE LEVEL</span>
            <select
              v-model="liveLogLevel"
              class="field w-auto max-w-full min-w-0 font-mono text-base sm:text-sm"
              aria-label="Live log level"
              :disabled="savingLogLevel"
              @change="updateLiveLogLevel"
            >
              <option value="error">error</option>
              <option value="warn">warn</option>
              <option value="info">info</option>
              <option value="debug">debug</option>
              <option value="trace">trace</option>
            </select>
          </div>
          <label class="inline-flex items-center gap-1.5 text-xs font-mono text-muted cursor-pointer select-none">
            <input v-model="autoRefreshLogs" type="checkbox" class="accent-accent" />
            <span>Auto</span>
          </label>
          <button type="button" class="btn btn-sm" @click="loadLogTail()">
            <RefreshCw class="h-3.5 w-3.5" />
            <span>Refresh</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="filteredLogLines.length === 0"
            aria-label="Copy visible logs"
            title="Copy visible log lines to clipboard"
            @click="copyVisibleLogs"
          >
            <Check v-if="copiedLogs" class="h-3.5 w-3.5 text-ok" />
            <Copy v-else class="h-3.5 w-3.5" />
            <span>{{ copiedLogs ? 'Copied' : 'Copy' }}</span>
          </button>
          <a
            v-if="selectedLogFile"
            :href="logFileDownloadUrl(selectedLogFile)"
            :download="logDownloadFilename"
            class="btn btn-sm"
            aria-label="Download full log file as plain text"
            title="Download full secret-redacted log file (.txt)"
          >
            <Download class="h-3.5 w-3.5" />
            <span>.txt</span>
          </a>
        </div>
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="relative max-w-sm flex-1 min-w-[200px]">
          <Search class="h-3.5 w-3.5 text-muted absolute left-2.5 top-1/2 -translate-y-1/2" />
          <input
            v-model="logSearch"
            type="search"
            class="field pl-8 text-base sm:text-sm"
            placeholder="Search log lines…"
          />
        </div>
        <span class="text-[11px] font-mono text-muted tabular-nums">
          Showing {{ filteredLogLines.length }} of {{ logTotalMatched }} matched line(s)
        </span>
      </div>

      <pre
        class="border border-border bg-bg rounded-ui p-3.5 font-mono text-[11px] text-fg overflow-x-auto max-h-[55dvh] leading-relaxed"
      >{{ filteredLogLines.length ? filteredLogLines.join('\n') : 'No log lines available.' }}</pre>
    </section>

    <WhatsNewModal
      :open="changelogModalOpen"
      :title="changelogModalTitle"
      :subtitle="changelogModalSubtitle"
      :entries="changelogModalEntries"
      :commit-url="changelogModalCommitUrl"
      :is-preview="changelogModalPreview"
      @close="changelogModalOpen = false"
    />

    <ConfirmModal
      :open="Boolean(confirmAction)"
      :title="
        confirmAction?.kind === 'delete'
          ? 'Delete Backup'
          : 'Restore Backup'
      "
      :message="
        confirmAction
          ? confirmAction.kind === 'delete'
            ? `Delete backup '${confirmAction.filename}'?`
            : `Restore settings from '${confirmAction.filename}'? This will overwrite current stored configuration.`
          : null
      "
      :confirm-label="confirmAction?.kind === 'delete' ? 'Delete' : 'Restore'"
      danger
      :busy="Boolean(busyKey)"
      :error="confirmError"
      @close="closeConfirmModal"
      @confirm="executeBackupAction"
    />
  </div>
</template>

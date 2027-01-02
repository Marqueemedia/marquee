<script setup lang="ts">
/**
 * System status, background tasks, backups, live logs, and security audit log view (`/settings/system`).
 *
 * Strictly gates `/system/*` fetches on `system.settings` and `/security/audit-logs` on
 * `system.audit` so audit-only users never hit unauthorized system endpoints. Restoring backups
 * additionally requires an interactive Admin session (`system.users`).
 */
import { computed, onMounted, ref, watch } from 'vue';
import { AlertTriangle, ArrowRight, CheckCircle2 } from 'lucide-vue-next';
import { RouterLink } from 'vue-router';
import DataAttributionsCard from '@/components/common/DataAttributionsCard.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import ArrMigrationWizard from '@/components/settings/system/ArrMigrationWizard.vue';
import SecurityAuditLogTab from '@/components/settings/security/SecurityAuditLogTab.vue';
import SystemBackupsTab from '@/components/settings/system/SystemBackupsTab.vue';
import SystemLogsTab from '@/components/settings/system/SystemLogsTab.vue';
import SystemTasksTab from '@/components/settings/system/SystemTasksTab.vue';
import SystemUpdateCard from '@/components/settings/system/SystemUpdateCard.vue';
import { getGeneralSettings } from '@/api/settings';
import {
  getDiagnostics,
  getDiskSpace,
  getSystemHealth,
  getSystemStatus,
  healthSourceToSettingsRoute,
  listBackups,
  listLogFiles,
  listSchedules,
  runSchedule,
  type BackupEntryResponse,
  type DiskSpaceResponse,
  type HealthCheckResponse,
  type JobScheduleResponse,
  type LogFileResponse,
  type SystemDiagnosticsResponse,
  type SystemStatusResponse,
} from '@/api/system';
import { useAuditLogTab } from '@/composables/useAuditLogTab';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatDuration } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

type SystemTabId = 'status' | 'tasks' | 'backups' | 'logs' | 'migrate' | 'audit';

const auth = useAuthStore();
const canViewSystemSettings = computed(() => auth.hasPermission('system.settings'));
const canViewAudit = computed(() => auth.hasPermission('system.audit'));
const canRestoreBackups = computed(
  () =>
    Boolean(auth.principal?.roles?.includes('Admin')) &&
    auth.hasPermission('system.settings') &&
    auth.hasPermission('system.users'),
);

const validTabIds = computed<SystemTabId[]>(() => {
  const ids: SystemTabId[] = [];
  if (canViewSystemSettings.value) {
    ids.push('status', 'tasks', 'backups', 'logs');
  }
  if (canRestoreBackups.value) {
    ids.push('migrate');
  }
  if (canViewAudit.value) {
    ids.push('audit');
  }
  return ids.length > 0 ? ids : ['status'];
});

const activeTab = useSettingsTab<SystemTabId>(
  () => validTabIds.value,
  () => validTabIds.value[0] ?? 'status',
);

const {
  auditLogs,
  knownUsers,
  loading: auditLoading,
  error: auditError,
  auditCategory,
  auditUserId,
  auditPage,
  auditPageSize,
  auditTotal,
  auditHasMore,
  canManageUsers,
  loadAudit,
} = useAuditLogTab(() => activeTab.value === 'audit');

const loading = ref(true);
const error = ref('');
const feedback = ref('');

const status = ref<SystemStatusResponse | null>(null);
const diagnostics = ref<SystemDiagnosticsResponse | null>(null);
const healthChecks = ref<HealthCheckResponse[]>([]);
const diskSpaces = ref<DiskSpaceResponse[]>([]);
const schedules = ref<JobScheduleResponse[]>([]);
const backups = ref<BackupEntryResponse[]>([]);
const logFiles = ref<LogFileResponse[]>([]);
const initialLiveLogLevel = ref('info');
const busyTaskKey = ref<string | null>(null);
let loadSeq = 0;

const tabs = computed(() => {
  const list: Array<{ id: SystemTabId; label: string; count?: number }> = [];
  if (canViewSystemSettings.value) {
    list.push(
      { id: 'status', label: 'Status & Health', count: healthChecks.value.length || undefined },
      { id: 'tasks', label: 'Scheduled Tasks', count: schedules.value.length },
      { id: 'backups', label: 'Backups', count: backups.value.length },
      { id: 'logs', label: 'Logs', count: logFiles.value.length },
    );
  }
  if (canRestoreBackups.value) {
    list.push({ id: 'migrate', label: 'Migrate' });
  }
  if (canViewAudit.value) {
    list.push({
      id: 'audit',
      label: 'Audit Log',
      count: auditTotal.value || auditLogs.value.length || undefined,
    });
  }
  return list;
});

async function loadTab(): Promise<void> {
  const tab = activeTab.value;
  if (tab === 'migrate') {
    loading.value = false;
    return;
  }
  if (tab === 'audit') {
    loading.value = false;
    await loadAudit();
    return;
  }
  if (!canViewSystemSettings.value) {
    loading.value = false;
    return;
  }
  const seq = ++loadSeq;
  loading.value = true;
  error.value = '';
  try {
    if (tab === 'status') {
      const [st, diag, hc, ds] = await Promise.all([
        getSystemStatus(),
        getDiagnostics(),
        getSystemHealth(),
        getDiskSpace(),
      ]);
      if (seq !== loadSeq) return;
      status.value = st;
      diagnostics.value = diag;
      healthChecks.value = hc;
      diskSpaces.value = ds;
    } else if (tab === 'tasks') {
      const list = await listSchedules();
      if (seq !== loadSeq) return;
      schedules.value = list;
    } else if (tab === 'backups') {
      const [list, st] = await Promise.all([
        listBackups(),
        status.value ? Promise.resolve(status.value) : getSystemStatus().catch(() => null),
      ]);
      if (seq !== loadSeq) return;
      backups.value = list;
      if (st) {
        status.value = st;
      }
    } else {
      const [files, gen] = await Promise.all([
        listLogFiles(),
        getGeneralSettings().catch(() => null),
      ]);
      if (seq !== loadSeq) return;
      logFiles.value = files;
      if (gen) {
        initialLiveLogLevel.value = gen.log_level;
      }
    }
  } catch (err) {
    if (seq !== loadSeq) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load system info.';
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

async function handleRunTask(taskKey: string): Promise<void> {
  busyTaskKey.value = taskKey;
  error.value = '';
  feedback.value = '';
  try {
    const res = await runSchedule(taskKey);
    feedback.value = `Task "${taskKey}" queued (job #${res.job_id}).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : `Failed to trigger "${taskKey}".`;
  } finally {
    busyTaskKey.value = null;
  }
}

useSseEvent('job.completed', (ev) => {
  if (
    canViewSystemSettings.value &&
    activeTab.value === 'backups' &&
    ev.kind.toLowerCase().includes('backup')
  ) {
    void loadTab();
  }
});

watch(activeTab, () => void loadTab());
onMounted(() => void loadTab());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Inspect runtime health, storage volumes, background schedules, encrypted backups, live log tails, and the security audit log.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="System sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span class="min-w-0 break-words">{{ feedback }}</span>
    </div>
    <p v-if="activeTab === 'audit' ? auditError : error" class="alert alert-err" role="alert">
      {{ activeTab === 'audit' ? auditError : error }}
    </p>

    <SecurityAuditLogTab
      v-if="activeTab === 'audit'"
      :logs="auditLogs"
      :known-users="knownUsers"
      :can-manage-users="canManageUsers"
      :loading="auditLoading"
      :total="auditTotal"
      :has-more="auditHasMore"
      :page="auditPage"
      :page-size="auditPageSize"
      :category="auditCategory"
      :user-id="auditUserId"
      @update:category="auditCategory = $event"
      @update:user-id="auditUserId = $event"
      @update:page="auditPage = $event"
      @update:page-size="auditPageSize = $event"
      @refresh="loadAudit"
    />

    <div v-else-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading system data…</div>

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

      <SystemUpdateCard />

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

    <SystemTasksTab
      v-else-if="activeTab === 'tasks'"
      :schedules="schedules"
      :busy-key="busyTaskKey"
      @run-task="handleRunTask"
    />

    <SystemBackupsTab
      v-else-if="activeTab === 'backups'"
      :backups="backups"
      :can-restore-backups="canRestoreBackups"
      :database-backend="status?.database_backend ?? null"
      @reload="loadTab()"
      @feedback="feedback = $event"
      @error="error = $event"
    />

    <ArrMigrationWizard v-else-if="activeTab === 'migrate'" />

    <SystemLogsTab
      v-else
      :log-files="logFiles"
      :initial-live-log-level="initialLiveLogLevel"
      @feedback="feedback = $event"
      @error="error = $event"
    />
  </div>
</template>

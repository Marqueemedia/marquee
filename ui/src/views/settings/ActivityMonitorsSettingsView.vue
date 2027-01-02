<script setup lang="ts">
/**
 * Settings view managing pluggable streaming activity monitors (Tracearr and Tautulli).
 *
 * Requires `system.settings`. Refreshes `shell.refreshActivityMonitorStatus()` after every
 * create/update/delete so the context-aware **Streaming** sidebar item updates immediately.
 */
import { onMounted, ref } from 'vue';
import { FlaskConical, Loader2, Pencil, Plus, Radio, Trash2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ActivityMonitorFormModal from '@/components/settings/ActivityMonitorFormModal.vue';
import {
  deleteActivityMonitor,
  listActivityMonitors,
  testActivityMonitor,
  type ActivityMonitorResponse,
} from '@/api/activity';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';
import { ACTIVITY_MONITOR_PROVIDERS } from '@/lib/integrationDescriptors';
import { useShellStore } from '@/stores/shell';

const shell = useShellStore();

const loading = ref(true);
const error = ref('');
const feedback = ref('');
const monitors = ref<ActivityMonitorResponse[]>([]);
const testingIds = ref<Set<string>>(new Set());

const modalOpen = ref(false);
const editingMonitor = ref<ActivityMonitorResponse | null>(null);
const deleteTarget = ref<ActivityMonitorResponse | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function statusBadge(m: ActivityMonitorResponse): { cls: string; label: string } {
  if (!m.enabled) return { cls: 'border-border bg-chip text-muted', label: 'Disabled' };
  if (m.last_status === 'ok') return { cls: 'border-ok/40 bg-ok-soft text-ok', label: 'Connected' };
  if (m.last_status === 'error' || m.last_error) {
    return { cls: 'border-err/40 bg-err-soft text-err', label: 'Error' };
  }
  return { cls: 'border-border bg-bg text-muted', label: 'Not Tested' };
}

async function load(silent = false): Promise<void> {
  if (!silent) {
    loading.value = true;
    error.value = '';
  }
  try {
    monitors.value = await listActivityMonitors();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load activity monitors.';
  } finally {
    loading.value = false;
  }
}

function openCreate(): void {
  editingMonitor.value = null;
  modalOpen.value = true;
}

function openEdit(m: ActivityMonitorResponse): void {
  editingMonitor.value = m;
  modalOpen.value = true;
}

async function handleSaved(message: string): Promise<void> {
  modalOpen.value = false;
  editingMonitor.value = null;
  feedback.value = message;
  error.value = '';
  await load(true);
  await shell.refreshActivityMonitorStatus();
}

async function handleTest(m: ActivityMonitorResponse): Promise<void> {
  const id = String(m.id);
  const startSet = new Set(testingIds.value);
  startSet.add(id);
  testingIds.value = startSet;
  error.value = '';
  feedback.value = '';
  try {
    const res = await testActivityMonitor(id);
    feedback.value = `Connected to ${res.server_name} (${res.server_version}).`;
    await load(true);
    await shell.refreshActivityMonitorStatus();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : `Connection failed for "${m.name}".`;
    await load(true);
  } finally {
    const endSet = new Set(testingIds.value);
    endSet.delete(id);
    testingIds.value = endSet;
  }
}

function requestDelete(m: ActivityMonitorResponse): void {
  deleteError.value = null;
  deleteTarget.value = m;
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    const name = deleteTarget.value.name;
    await deleteActivityMonitor(String(deleteTarget.value.id));
    deleteTarget.value = null;
    feedback.value = `Removed "${name}".`;
    await load(true);
    await shell.refreshActivityMonitorStatus();
  } catch (err) {
    deleteError.value =
      err instanceof ApiClientError ? err.message : 'Failed to remove activity monitor.';
  } finally {
    deleting.value = false;
  }
}

onMounted(() => {
  void load();
});
</script>

<template>
  <div class="space-y-5">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div>
        <h1 class="text-xl font-semibold tracking-tight text-fg">Activity Monitors</h1>
        <p class="mt-1 text-sm text-muted">
          Connect Tracearr or Tautulli to unlock the <strong>Streaming</strong> sidebar item with
          live playback monitoring, stream termination, watch history, stats, and violation alerts.
        </p>
      </div>
      <button type="button" class="btn btn-primary btn-sm shrink-0" @click="openCreate">
        <Plus class="h-4 w-4" />
        <span>Add Monitor</span>
      </button>
    </div>

    <p v-if="error" role="alert" class="alert alert-err">{{ error }}</p>
    <p v-if="feedback" role="status" class="alert alert-ok">{{ feedback }}</p>

    <div v-if="loading" class="card p-8 text-center text-sm text-muted">
      Loading activity monitors...
    </div>

    <div v-else-if="monitors.length === 0" class="card p-8 text-center space-y-3">
      <Radio class="mx-auto h-8 w-8 text-muted" />
      <div>
        <div class="text-sm font-medium text-fg">No activity monitors connected</div>
        <p class="mt-1 text-xs text-muted max-w-md mx-auto">
          Add a Tracearr or Tautulli instance to monitor live playback, transcode bandwidth, watch
          history, and terminate active streams from Marquee and its mobile companion apps.
        </p>
      </div>
      <div>
        <button type="button" class="btn btn-primary btn-sm" @click="openCreate">
          <Plus class="h-4 w-4" />
          <span>Connect Tracearr or Tautulli</span>
        </button>
      </div>
    </div>

    <div v-else class="grid grid-cols-1 lg:grid-cols-2 gap-4">
      <div
        v-for="m in monitors"
        :key="String(m.id)"
        class="card p-4 space-y-3 min-w-0"
      >
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div class="min-w-0">
            <div class="flex flex-wrap items-center gap-2">
              <span class="text-sm font-semibold text-fg truncate">{{ m.name }}</span>
              <span class="rounded-ui border border-border bg-chip px-2 py-0.5 font-mono text-[10px] uppercase text-muted">
                {{ ACTIVITY_MONITOR_PROVIDERS[m.monitor_type]?.shortLabel ?? m.monitor_type }}
              </span>
              <span
                class="rounded-ui border px-2 py-0.5 font-mono text-[10px] uppercase"
                :class="statusBadge(m).cls"
              >
                {{ statusBadge(m).label }}
              </span>
            </div>
            <div class="mt-1 font-mono text-xs text-muted break-all">{{ m.base_url }}</div>
          </div>
        </div>

        <div class="flex flex-wrap gap-1.5 text-[10px] font-mono uppercase">
          <span
            v-if="m.capabilities.supports_terminate_stream"
            class="rounded-ui border border-border bg-bg px-1.5 py-0.5 text-muted"
          >
            Terminate Streams
          </span>
          <span
            v-if="m.capabilities.supports_violations"
            class="rounded-ui border border-border bg-bg px-1.5 py-0.5 text-muted"
          >
            Violations
          </span>
          <span
            v-if="m.capabilities.supports_multi_server"
            class="rounded-ui border border-border bg-bg px-1.5 py-0.5 text-muted"
          >
            Multi-Server
          </span>
        </div>

        <div class="text-xs text-muted space-y-0.5">
          <div v-if="m.server_name || m.server_version">
            {{ m.server_name ?? 'Server' }}
            <span v-if="m.server_version" class="font-mono">· {{ m.server_version }}</span>
          </div>
          <div v-if="m.last_checked_at">Checked {{ formatRelative(m.last_checked_at) }}</div>
          <div v-if="m.last_error" class="text-err break-words">{{ m.last_error }}</div>
        </div>

        <div class="flex flex-wrap items-center justify-end gap-2 pt-2 border-t border-border">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="testingIds.has(String(m.id))"
            @click="handleTest(m)"
          >
            <Loader2 v-if="testingIds.has(String(m.id))" class="h-3.5 w-3.5 animate-spin" />
            <FlaskConical v-else class="h-3.5 w-3.5" />
            <span>Test</span>
          </button>
          <button type="button" class="btn btn-sm" @click="openEdit(m)">
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
          <button
            type="button"
            class="btn btn-sm text-err"
            :aria-label="`Delete ${m.name}`"
            @click="requestDelete(m)"
          >
            <Trash2 class="h-3.5 w-3.5" />
            <span>Delete</span>
          </button>
        </div>
      </div>
    </div>

    <ActivityMonitorFormModal
      :open="modalOpen"
      :editing="editingMonitor"
      @close="modalOpen = false; editingMonitor = null"
      @saved="handleSaved"
    />

    <ConfirmModal
      :open="deleteTarget !== null"
      title="Remove Activity Monitor"
      :message="`Remove &quot;${deleteTarget?.name ?? ''}&quot;? If no other monitors are enabled, the Streaming menu item will be hidden.`"
      confirm-label="Remove"
      tone="danger"
      :busy="deleting"
      :error="deleteError"
      @close="deleteTarget = null; deleteError = null"
      @confirm="confirmDelete"
    />
  </div>
</template>

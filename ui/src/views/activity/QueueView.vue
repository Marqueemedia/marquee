<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import { useDocumentVisibility, useIntervalFn } from '@vueuse/core';
import {
  AlertTriangle,
  Clock,
  FolderInput,
  Loader2,
  Pause,
  Play,
  RefreshCw,
  Search,
  Trash2,
  Zap,
} from 'lucide-vue-next';
import ManualImportModal from '@/components/activity/ManualImportModal.vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import CommandBar from '@/components/primitives/CommandBar.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import {
  cancelDelayedGrab,
  clearBlocklist,
  getQueue,
  grabDelayedNow,
  listBlocklist,
  listDelayedGrabs,
  listDownloadClients,
  listHistory,
  removeBlocklistEntry,
  removeQueueItem,
  runCompletedDownloadHandling,
  type ActivityHistoryResponse,
  type BlocklistEntryResponse,
  type DownloadClientResponse,
  type PendingDelayedGrabResponse,
  type QueueEntryResponse,
} from '@/api/acquisition';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatDuration, formatRelative, formatSpeed } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

const auth = useAuthStore();
const canManage = computed(() => auth.hasPermission('queue.manage') && auth.canWrite);

const activeTab = ref<'active' | 'delayed' | 'history' | 'blocklist'>('active');
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const queueEntries = ref<QueueEntryResponse[]>([]);
const delayedItems = ref<PendingDelayedGrabResponse[]>([]);
const historyItems = ref<ActivityHistoryResponse[]>([]);
const blocklistItems = ref<BlocklistEntryResponse[]>([]);
const unhealthyClients = ref<DownloadClientResponse[]>([]);
const autoRefresh = ref(true);

const searchQuery = ref('');
const clientFilter = ref('all');

// Modals
const removeTarget = ref<QueueEntryResponse | null>(null);
const removeDeleteFiles = ref(false);
const removeBlocklist = ref(false);
const removing = ref(false);
const removeError = ref<string | null>(null);

const manualImportEntry = ref<QueueEntryResponse | null>(null);
const clearBlocklistConfirm = ref(false);
const clearingBlocklist = ref(false);
const runningCdh = ref(false);
const busyId = ref<string | null>(null);

const clients = computed(() => {
  const map = new Map<string, { id: string; name: string; count: number; speed: number; errors: number }>();
  for (const e of queueEntries.value) {
    const id = e.item.client_id;
    const prev = map.get(id) ?? { id, name: e.item.client_name, count: 0, speed: 0, errors: 0 };
    prev.count += 1;
    prev.speed += e.item.download_speed_bps || 0;
    if (e.item.error_message || e.tracked_download?.state === 'failed') prev.errors += 1;
    map.set(id, prev);
  }
  return Array.from(map.values());
});

const filteredQueue = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  return queueEntries.value.filter((e) => {
    if (clientFilter.value !== 'all' && e.item.client_id !== clientFilter.value) return false;
    if (q && !e.item.title.toLowerCase().includes(q) && !e.item.client_name.toLowerCase().includes(q)) {
      return false;
    }
    return true;
  });
});

const tabs = computed(() => [
  { id: 'active', label: 'Active Queue', count: queueEntries.value.length },
  {
    id: 'delayed',
    label: 'Delayed Grabs',
    count: delayedItems.value.length,
    tone: delayedItems.value.length > 0 ? ('warn' as const) : undefined,
  },
  { id: 'history', label: 'History', count: historyItems.value.length },
  { id: 'blocklist', label: 'Blocklist', count: blocklistItems.value.length },
]);

async function loadTab(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [qRes, dRes, dcRes] = await Promise.all([
      getQueue(),
      listDelayedGrabs({ page: 1, page_size: 50 }),
      listDownloadClients().catch(() => []),
    ]);
    queueEntries.value = qRes;
    delayedItems.value = dRes.items.filter((d) => d.state === 'pending');
    unhealthyClients.value = dcRes.filter((c) => c.enabled && Boolean(c.last_error));

    if (activeTab.value === 'history') {
      const hRes = await listHistory({ page: 1, page_size: 50 });
      historyItems.value = hRes.items;
    } else if (activeTab.value === 'blocklist') {
      const bRes = await listBlocklist({ page: 1, page_size: 50 });
      blocklistItems.value = bRes.items;
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load queue data.';
  } finally {
    loading.value = false;
  }
}

watch(activeTab, () => void loadTab());

const visibility = useDocumentVisibility();
useIntervalFn(() => {
  if (autoRefresh.value && visibility.value === 'visible' && activeTab.value === 'active') {
    void getQueue().then((q) => (queueEntries.value = q)).catch(() => {});
  }
}, 5000);

useSseEvent('queue.updated', () => void loadTab());
useSseEvent('download.imported', () => void loadTab());
useSseEvent('download.failed', () => void loadTab());

onMounted(() => void loadTab());

function openRemove(entry: QueueEntryResponse): void {
  removeTarget.value = entry;
  removeDeleteFiles.value = false;
  removeBlocklist.value = false;
  removeError.value = null;
}

async function confirmRemove(): Promise<void> {
  if (!removeTarget.value) return;
  removing.value = true;
  removeError.value = null;
  try {
    await removeQueueItem(removeTarget.value.item.client_id, removeTarget.value.item.external_id, {
      delete_files: removeDeleteFiles.value && !auth.readOnlyMode,
      blocklist: removeBlocklist.value,
    });
    removeTarget.value = null;
    await loadTab();
  } catch (err) {
    removeError.value = err instanceof ApiClientError ? err.message : 'Failed to remove queue item.';
  } finally {
    removing.value = false;
  }
}

async function handleRunCdh(): Promise<void> {
  if (!canManage.value || runningCdh.value) return;
  runningCdh.value = true;
  feedback.value = '';
  try {
    await runCompletedDownloadHandling();
    feedback.value = 'Completed Download Handling pass queued.';
  } finally {
    runningCdh.value = false;
  }
}

async function handleGrabDelayed(id: string): Promise<void> {
  busyId.value = id;
  try {
    await grabDelayedNow(id);
    await loadTab();
  } finally {
    busyId.value = null;
  }
}

async function handleCancelDelayed(id: string): Promise<void> {
  busyId.value = id;
  try {
    await cancelDelayedGrab(id);
    await loadTab();
  } finally {
    busyId.value = null;
  }
}

async function handleRemoveBlocklist(id: string): Promise<void> {
  busyId.value = id;
  try {
    await removeBlocklistEntry(id);
    await loadTab();
  } finally {
    busyId.value = null;
  }
}

async function handleClearBlocklist(): Promise<void> {
  clearingBlocklist.value = true;
  try {
    await clearBlocklist();
    clearBlocklistConfirm.value = false;
    await loadTab();
  } finally {
    clearingBlocklist.value = false;
  }
}

function rowBarColor(entry: QueueEntryResponse): string {
  const st = entry.tracked_download?.state;
  if (st === 'failed' || entry.item.status === 'failed' || entry.item.error_message) return 'var(--err)';
  if (st === 'needs_manual_import' || entry.item.is_stalled) return 'var(--warn)';
  if (st === 'imported' || entry.item.status === 'completed' || entry.item.status === 'seeding') return 'var(--ok)';
  return 'var(--accent)';
}
</script>

<template>
  <div class="space-y-4 min-w-0">
    <CommandBar
      :metrics="[
        { label: autoRefresh ? 'AUTO-REFRESH 5S' : 'AUTO-REFRESH PAUSED', tone: autoRefresh ? 'ok' : 'warn' },
        { label: `${queueEntries.length} in queue` },
      ]"
    >
      <template #actions>
        <button
          type="button"
          class="btn"
          @click="autoRefresh = !autoRefresh"
        >
          <Pause v-if="autoRefresh" class="h-3.5 w-3.5" />
          <Play v-else class="h-3.5 w-3.5" />
          <span>{{ autoRefresh ? 'Pause' : 'Resume' }}</span>
        </button>

        <button
          v-if="canManage"
          type="button"
          class="btn"
          :disabled="runningCdh"
          @click="handleRunCdh"
        >
          <Loader2 v-if="runningCdh" class="h-3.5 w-3.5 animate-spin" />
          <Play v-else class="h-3.5 w-3.5" />
          <span>Check Completed</span>
        </button>

        <button type="button" class="btn" :disabled="loading" @click="loadTab">
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Refresh</span>
        </button>
      </template>
    </CommandBar>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Queue sections" />

    <p v-if="feedback" class="alert alert-ok font-mono text-xs" role="status">{{ feedback }}</p>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div
      v-if="unhealthyClients.length > 0"
      class="border border-warn/40 bg-warn-soft text-warn rounded-ui px-3.5 py-2.5 text-xs space-y-1"
      role="status"
    >
      <div class="flex items-center gap-2 font-semibold">
        <AlertTriangle class="h-4 w-4 shrink-0" />
        <span>{{ unhealthyClients.length }} download client(s) reporting errors</span>
      </div>
      <div v-for="c in unhealthyClients" :key="String(c.id)" class="font-mono text-[11px] text-fg">
        {{ c.name }}: {{ c.last_error }}
      </div>
    </div>

    <!-- Tab 1: Active Queue -->
    <section v-if="activeTab === 'active'" class="space-y-3">
      <!-- Client Telemetry Strip + Filters -->
      <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2.5">
        <div class="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            class="px-2.5 py-1 text-xs font-mono border rounded-ui cursor-pointer"
            :class="clientFilter === 'all' ? 'border-border-strong bg-obi text-fg font-semibold' : 'border-border bg-card text-muted'"
            @click="clientFilter = 'all'"
          >
            All Clients ({{ queueEntries.length }})
          </button>
          <button
            v-for="c in clients"
            :key="c.id"
            type="button"
            class="inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-mono border rounded-ui cursor-pointer tabular-nums"
            :class="clientFilter === c.id ? 'border-border-strong bg-obi text-fg font-semibold' : 'border-border bg-card text-muted'"
            @click="clientFilter = c.id"
          >
            <span class="h-1.5 w-1.5 rounded-full" :class="c.errors > 0 ? 'bg-err' : 'bg-ok'" />
            <span>{{ c.name }} ({{ c.count }})</span>
            <span v-if="c.speed > 0" class="text-subtle">{{ formatSpeed(c.speed) }}</span>
          </button>
        </div>

        <div class="relative w-full sm:w-56">
          <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-subtle" />
          <input
            v-model="searchQuery"
            type="search"
            class="field pl-8 text-base sm:text-sm"
            placeholder="Filter queue…"
          />
        </div>
      </div>

      <div
        v-if="!loading && filteredQueue.length === 0"
        class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
      >
        No active downloads in the queue.
      </div>

      <div v-else class="space-y-2.5">
        <article
          v-for="entry in filteredQueue"
          :key="`${entry.item.client_id}-${entry.item.external_id}`"
          class="relative border border-border bg-card rounded-ui p-3.5 pl-4 space-y-2 min-w-0"
        >
          <span
            class="absolute inset-y-0 left-0 w-[3px]"
            :style="{ backgroundColor: rowBarColor(entry) }"
            aria-hidden="true"
          />

          <div class="flex flex-col sm:flex-row sm:items-start justify-between gap-2 min-w-0">
            <div class="min-w-0 flex-1 space-y-1">
              <div class="font-mono text-xs font-medium text-fg break-all leading-snug">
                {{ entry.item.title }}
              </div>
              <div class="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-muted tabular-nums">
                <span>{{ entry.item.client_name }} ({{ entry.item.protocol }})</span>
                <span class="uppercase">{{ entry.tracked_download?.state || entry.item.status }}</span>
                <span v-if="entry.tracked_download?.quality">{{ entry.tracked_download.quality }}</span>
                <span>{{ formatBytes(entry.item.size_bytes) }}</span>
                <span v-if="entry.item.download_speed_bps > 0">{{ formatSpeed(entry.item.download_speed_bps) }}</span>
                <span v-if="entry.item.eta_seconds != null">ETA {{ formatDuration(entry.item.eta_seconds) }}</span>
              </div>
              <div
                v-if="entry.item.error_message || entry.tracked_download?.status_message"
                class="flex items-start gap-1.5 text-xs text-warn font-mono break-words"
              >
                <AlertTriangle class="h-3.5 w-3.5 shrink-0 mt-0.5" />
                <span>{{ entry.tracked_download?.status_message || entry.item.error_message }}</span>
              </div>
            </div>

            <div class="flex items-center gap-1.5 shrink-0">
              <button
                v-if="canManage && entry.tracked_download"
                type="button"
                class="btn btn-sm"
                title="Manual Import"
                @click="manualImportEntry = entry"
              >
                <FolderInput class="h-3.5 w-3.5" />
                <span>Manual Import</span>
              </button>
              <button
                v-if="canManage"
                type="button"
                class="btn btn-sm text-err hover:bg-err-soft"
                aria-label="Remove from queue"
                title="Remove from queue"
                @click="openRemove(entry)"
              >
                <Trash2 class="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          <div class="space-y-1">
            <div class="h-1.5 w-full bg-chip rounded-[1px] overflow-hidden">
              <div
                class="h-full transition-all"
                :style="{
                  width: `${Math.min(100, Math.max(0, entry.item.progress_pct))}%`,
                  backgroundColor: rowBarColor(entry),
                }"
              />
            </div>
            <div class="flex items-center justify-between font-mono text-[10px] tabular-nums text-muted">
              <span class="truncate">{{ entry.item.mapped_output_path || entry.item.status_detail || '' }}</span>
              <span class="shrink-0">{{ entry.item.progress_pct.toFixed(1) }}%</span>
            </div>
          </div>
        </article>
      </div>
    </section>

    <!-- Tab 2: Delayed Grabs -->
    <section v-else-if="activeTab === 'delayed'" class="space-y-2.5">
      <div
        v-if="!loading && delayedItems.length === 0"
        class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
      >
        No pending delayed grabs.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
        <div
          v-for="item in delayedItems"
          :key="String(item.id)"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 min-w-0"
        >
          <div class="min-w-0 flex-1 space-y-1">
            <div class="font-mono text-xs text-fg break-all">{{ item.release_title }}</div>
            <div class="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-muted tabular-nums">
              <span class="inline-flex items-center gap-1 text-warn">
                <Clock class="h-3 w-3" />
                Grab {{ formatRelative(item.grab_after_at) }}
              </span>
              <span v-if="item.quality">{{ item.quality }}</span>
              <span v-if="item.custom_format_score != null">CF {{ item.custom_format_score }}</span>
              <span>{{ item.reason }}</span>
            </div>
          </div>
          <div v-if="canManage" class="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              class="btn btn-sm btn-primary"
              :disabled="busyId === String(item.id)"
              @click="handleGrabDelayed(String(item.id))"
            >
              <Zap class="h-3.5 w-3.5" />
              <span>Grab Now</span>
            </button>
            <button
              type="button"
              class="btn btn-sm text-err"
              :disabled="busyId === String(item.id)"
              @click="handleCancelDelayed(String(item.id))"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- Tab 3: History -->
    <section v-else-if="activeTab === 'history'">
      <div
        v-if="!loading && historyItems.length === 0"
        class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
      >
        No activity history recorded yet.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
        <div
          v-for="ev in historyItems"
          :key="String(ev.id)"
          class="p-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-xs min-w-0"
        >
          <div class="min-w-0 flex-1 space-y-1">
            <div class="flex items-center gap-2 min-w-0">
              <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-fg rounded-chip shrink-0">
                {{ ev.event_type }}
              </span>
              <RouterLink
                v-if="ev.media_item_id"
                :to="`/media/${ev.media_item_id}`"
                class="font-mono text-xs text-fg hover:text-accent break-all"
              >
                {{ ev.source_title }}
              </RouterLink>
              <span v-else class="font-mono text-xs text-fg break-all">{{ ev.source_title }}</span>
            </div>
            <div class="flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-[11px] text-muted tabular-nums">
              <span v-if="ev.quality">{{ ev.quality }}</span>
              <span v-if="ev.custom_format_score != null">CF {{ ev.custom_format_score }}</span>
              <span v-if="ev.indexer_name">{{ ev.indexer_name }}</span>
              <span v-if="ev.download_client_name">{{ ev.download_client_name }}</span>
            </div>
          </div>
          <span class="font-mono text-[11px] tabular-nums text-subtle shrink-0">
            {{ formatRelative(ev.created_at) }}
          </span>
        </div>
      </div>
    </section>

    <!-- Tab 4: Blocklist -->
    <section v-else class="space-y-3">
      <div v-if="canManage && blocklistItems.length > 0" class="flex justify-end">
        <button type="button" class="btn btn-sm text-err" @click="clearBlocklistConfirm = true">
          <Trash2 class="h-3.5 w-3.5" />
          <span>Clear Blocklist</span>
        </button>
      </div>

      <div
        v-if="!loading && blocklistItems.length === 0"
        class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
      >
        Blocklist is empty.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
        <div
          v-for="b in blocklistItems"
          :key="String(b.id)"
          class="p-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-xs min-w-0"
        >
          <div class="min-w-0 flex-1 space-y-1">
            <div class="font-mono text-xs text-fg break-all">{{ b.release_title }}</div>
            <div class="flex flex-wrap items-center gap-x-3 font-mono text-[11px] text-muted">
              <span class="uppercase">{{ b.protocol }}</span>
              <span v-if="b.indexer_name">{{ b.indexer_name }}</span>
              <span>{{ b.reason }}</span>
              <span>{{ formatRelative(b.created_at) }}</span>
            </div>
          </div>
          <button
            v-if="canManage"
            type="button"
            class="btn btn-sm text-err shrink-0"
            :disabled="busyId === String(b.id)"
            @click="handleRemoveBlocklist(String(b.id))"
          >
            <Trash2 class="h-3.5 w-3.5" />
            <span>Remove</span>
          </button>
        </div>
      </div>
    </section>

    <!-- Remove Queue Item Confirmation -->
    <ConfirmModal
      :open="Boolean(removeTarget)"
      title="Remove from Queue"
      :message="removeTarget ? `Remove '${removeTarget.item.title}' from ${removeTarget.item.client_name}?` : null"
      confirm-label="Remove"
      danger
      :busy="removing"
      :error="removeError"
      @close="removeTarget = null"
      @confirm="confirmRemove"
    >
      <div class="space-y-2 pt-1">
        <label
          class="flex items-center gap-2 text-xs text-fg"
          :class="auth.readOnlyMode ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'"
        >
          <input
            v-model="removeDeleteFiles"
            type="checkbox"
            class="accent-[var(--accent)]"
            :disabled="auth.readOnlyMode"
          />
          <span>
            Delete downloaded files from client
            <span v-if="auth.readOnlyMode" class="text-muted">(disabled in Read-Only Safe Mode)</span>
          </span>
        </label>
        <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="removeBlocklist" type="checkbox" class="accent-[var(--accent)]" />
          <span>Add release to blocklist</span>
        </label>
      </div>
    </ConfirmModal>

    <!-- Clear Blocklist Confirmation -->
    <ConfirmModal
      :open="clearBlocklistConfirm"
      title="Clear Blocklist"
      message="Remove all entries from the blocklist? Previously rejected releases may be grabbed again."
      confirm-label="Clear All"
      danger
      :busy="clearingBlocklist"
      @close="clearBlocklistConfirm = false"
      @confirm="handleClearBlocklist"
    />

    <!-- Manual Import Modal -->
    <ManualImportModal
      :open="Boolean(manualImportEntry)"
      :entry="manualImportEntry"
      @close="manualImportEntry = null"
      @imported="loadTab()"
    />
  </div>
</template>

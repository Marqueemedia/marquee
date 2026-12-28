<script setup lang="ts">
/**
 * Activity downloads queue, delayed grabs, history, and blocklist view (`/queue`).
 *
 * Uses `useAuthStore` and `useSseEvent` for live queue updates and manual-import/removal modals.
 * Route requires `queue.view`; queue actions require `queue.manage`, manual imports require
 * `library.manage`, and deleting files requires `library.delete` (all gated by `auth.canWrite`).
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useDocumentVisibility, useIntervalFn } from '@vueuse/core';
import { AlertTriangle, Loader2, Pause, Play, RefreshCw } from 'lucide-vue-next';
import ManualImportModal from '@/components/activity/ManualImportModal.vue';
import ActiveQueueTab from '@/components/activity/queue/ActiveQueueTab.vue';
import DelayedGrabsTab from '@/components/activity/queue/DelayedGrabsTab.vue';
import ActivityHistoryTab from '@/components/activity/queue/ActivityHistoryTab.vue';
import BlocklistTab from '@/components/activity/queue/BlocklistTab.vue';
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
import { useAuthStore } from '@/stores/auth';

const auth = useAuthStore();
const canManageQueue = computed(() => auth.hasPermission('queue.manage'));
const canManage = computed(() => auth.hasPermission('queue.manage') && auth.canWrite);
const canManualImport = computed(
  () =>
    auth.hasPermission('queue.manage') &&
    auth.hasPermission('library.manage') &&
    auth.hasPermission('library.delete') &&
    auth.canWrite,
);

const activeTab = ref<'active' | 'delayed' | 'history' | 'blocklist'>('active');
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const queueEntries = ref<QueueEntryResponse[]>([]);
const delayedItems = ref<PendingDelayedGrabResponse[]>([]);
const delayedTotal = ref(0);
const delayedPage = ref(1);
const historyItems = ref<ActivityHistoryResponse[]>([]);
const historyTotal = ref<number | null>(null);
const historyPage = ref(1);
const blocklistItems = ref<BlocklistEntryResponse[]>([]);
const blocklistTotal = ref<number | null>(null);
const blocklistPage = ref(1);
const pageSize = 50;
const unhealthyClients = ref<DownloadClientResponse[]>([]);
const autoRefresh = ref(true);
let loadSeq = 0;

// Modals
const removeTarget = ref<QueueEntryResponse | null>(null);
const removeDeleteFiles = ref(false);
const removeBlocklist = ref(false);
const removing = ref(false);
const removeError = ref<string | null>(null);

const manualImportEntry = ref<QueueEntryResponse | null>(null);
const clearBlocklistConfirm = ref(false);
const clearingBlocklist = ref(false);
const clearBlocklistError = ref<string | null>(null);
const cancelDelayedTarget = ref<{ id: string; title: string } | null>(null);
const cancelDelayedError = ref<string | null>(null);
const removeBlocklistTarget = ref<{ id: string; title: string } | null>(null);
const removeBlocklistError = ref<string | null>(null);
const runningCdh = ref(false);
const busyId = ref<string | null>(null);

const tabs = computed(() => [
  { id: 'active', label: 'Active Queue', count: queueEntries.value.length },
  {
    id: 'delayed',
    label: 'Delayed Grabs',
    count: delayedTotal.value,
    tone: delayedTotal.value > 0 ? ('warn' as const) : undefined,
  },
  { id: 'history', label: 'History', count: historyTotal.value ?? undefined },
  { id: 'blocklist', label: 'Blocklist', count: blocklistTotal.value ?? undefined },
]);

const delayedTotalPages = computed(() => Math.max(1, Math.ceil(delayedTotal.value / pageSize)));
const historyTotalPages = computed(() =>
  Math.max(1, Math.ceil((historyTotal.value ?? 0) / pageSize)),
);
const blocklistTotalPages = computed(() =>
  Math.max(1, Math.ceil((blocklistTotal.value ?? 0) / pageSize)),
);

async function loadTab(includeCounts = true): Promise<void> {
  const seq = ++loadSeq;
  const tab = activeTab.value;
  loading.value = true;
  error.value = '';
  try {
    if (tab === 'history') {
      const hRes = await listHistory({ page: historyPage.value, page_size: pageSize });
      if (seq !== loadSeq) return;
      historyItems.value = hRes.items;
      historyTotal.value = hRes.total;
      if (includeCounts) {
        void Promise.allSettled([
          getQueue(),
          listDelayedGrabs({ state: 'pending', page: delayedPage.value, page_size: pageSize }),
        ]).then(([qSettled, dSettled]) => {
          if (seq !== loadSeq) return;
          if (qSettled.status === 'fulfilled') queueEntries.value = qSettled.value;
          if (dSettled.status === 'fulfilled') {
            delayedItems.value = dSettled.value.items;
            delayedTotal.value = dSettled.value.total;
          }
        });
      }
      return;
    }

    if (tab === 'blocklist') {
      const bRes = await listBlocklist({ page: blocklistPage.value, page_size: pageSize });
      if (seq !== loadSeq) return;
      blocklistItems.value = bRes.items;
      blocklistTotal.value = bRes.total;
      if (bRes.items.length === 0 && blocklistPage.value > 1) {
        blocklistPage.value = Math.max(1, Math.ceil(bRes.total / pageSize));
        return;
      }
      if (includeCounts) {
        void Promise.allSettled([
          getQueue(),
          listDelayedGrabs({ state: 'pending', page: delayedPage.value, page_size: pageSize }),
        ]).then(([qSettled, dSettled]) => {
          if (seq !== loadSeq) return;
          if (qSettled.status === 'fulfilled') queueEntries.value = qSettled.value;
          if (dSettled.status === 'fulfilled') {
            delayedItems.value = dSettled.value.items;
            delayedTotal.value = dSettled.value.total;
          }
        });
      }
      return;
    }

    const [qRes, dRes, dcRes] = await Promise.all([
      getQueue(),
      listDelayedGrabs({ state: 'pending', page: delayedPage.value, page_size: pageSize }),
      auth.hasPermission('system.settings')
        ? listDownloadClients().catch(() => [])
        : Promise.resolve([] as DownloadClientResponse[]),
    ]);
    if (seq !== loadSeq) return;
    queueEntries.value = qRes;
    delayedItems.value = dRes.items;
    delayedTotal.value = dRes.total;
    unhealthyClients.value = dcRes.filter((c) => c.enabled && Boolean(c.last_error));

    if (dRes.items.length === 0 && delayedPage.value > 1) {
      delayedPage.value = Math.max(1, Math.ceil(dRes.total / pageSize));
      return;
    }
  } catch (err) {
    if (seq !== loadSeq) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load queue data.';
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

watch(activeTab, () => void loadTab(true));
watch(delayedPage, () => void loadTab(true));
watch([historyPage, blocklistPage], () => void loadTab(false));

let queuePollInFlight = false;
const visibility = useDocumentVisibility();
useIntervalFn(() => {
  if (
    autoRefresh.value &&
    visibility.value === 'visible' &&
    activeTab.value === 'active' &&
    !queuePollInFlight
  ) {
    queuePollInFlight = true;
    const seq = loadSeq;
    void getQueue()
      .then((q) => {
        if (seq === loadSeq) queueEntries.value = q;
      })
      .catch(() => {})
      .finally(() => {
        queuePollInFlight = false;
      });
  }
}, 5000);

let sseReloadTimer: ReturnType<typeof setTimeout> | null = null;
function scheduleSseReload(): void {
  if (sseReloadTimer !== null) clearTimeout(sseReloadTimer);
  sseReloadTimer = setTimeout(() => {
    sseReloadTimer = null;
    void loadTab();
  }, 250);
}

useSseEvent('queue.updated', scheduleSseReload);
useSseEvent('download.imported', scheduleSseReload);
useSseEvent('download.failed', scheduleSseReload);

onMounted(() => void loadTab());
onBeforeUnmount(() => {
  if (sseReloadTimer !== null) {
    clearTimeout(sseReloadTimer);
    sseReloadTimer = null;
  }
});

function openRemove(entry: QueueEntryResponse): void {
  if (!canManageQueue.value) return;
  removeTarget.value = entry;
  removeDeleteFiles.value = false;
  removeBlocklist.value = false;
  removeError.value = null;
}

async function confirmRemove(): Promise<void> {
  if (!removeTarget.value || !canManageQueue.value) return;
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
  error.value = '';
  try {
    await runCompletedDownloadHandling();
    feedback.value = 'Completed Download Handling pass queued.';
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to queue Completed Download Handling.';
  } finally {
    runningCdh.value = false;
  }
}

async function handleGrabDelayed(id: string): Promise<void> {
  if (!canManage.value || busyId.value) return;
  busyId.value = id;
  error.value = '';
  try {
    await grabDelayedNow(id);
    await loadTab();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to grab delayed release.';
  } finally {
    busyId.value = null;
  }
}

function requestCancelDelayed(id: string): void {
  if (!canManageQueue.value || busyId.value) return;
  const match = delayedItems.value.find((item) => String(item.id) === id);
  cancelDelayedError.value = null;
  cancelDelayedTarget.value = { id, title: match?.release_title ?? `#${id}` };
}

function closeCancelDelayedModal(): void {
  if (busyId.value) return;
  cancelDelayedTarget.value = null;
  cancelDelayedError.value = null;
}

async function confirmCancelDelayed(): Promise<void> {
  if (!canManageQueue.value || !cancelDelayedTarget.value || busyId.value) return;
  const target = cancelDelayedTarget.value;
  busyId.value = target.id;
  cancelDelayedError.value = null;
  error.value = '';
  try {
    await cancelDelayedGrab(target.id);
    cancelDelayedTarget.value = null;
    await loadTab();
  } catch (err) {
    cancelDelayedError.value =
      err instanceof ApiClientError ? err.message : 'Failed to cancel delayed grab.';
  } finally {
    busyId.value = null;
  }
}

function requestRemoveBlocklist(id: string): void {
  if (!canManageQueue.value || busyId.value) return;
  const match = blocklistItems.value.find((entry) => String(entry.id) === id);
  removeBlocklistError.value = null;
  removeBlocklistTarget.value = { id, title: match?.release_title ?? `#${id}` };
}

function closeRemoveBlocklistModal(): void {
  if (busyId.value) return;
  removeBlocklistTarget.value = null;
  removeBlocklistError.value = null;
}

async function confirmRemoveBlocklist(): Promise<void> {
  if (!canManageQueue.value || !removeBlocklistTarget.value || busyId.value) return;
  const target = removeBlocklistTarget.value;
  busyId.value = target.id;
  removeBlocklistError.value = null;
  error.value = '';
  try {
    await removeBlocklistEntry(target.id);
    removeBlocklistTarget.value = null;
    await loadTab();
  } catch (err) {
    removeBlocklistError.value =
      err instanceof ApiClientError ? err.message : 'Failed to remove blocklist entry.';
  } finally {
    busyId.value = null;
  }
}

async function handleClearBlocklist(): Promise<void> {
  if (!canManageQueue.value || clearingBlocklist.value) return;
  clearingBlocklist.value = true;
  clearBlocklistError.value = null;
  try {
    await clearBlocklist();
    clearBlocklistConfirm.value = false;
    blocklistPage.value = 1;
    await loadTab();
  } catch (err) {
    clearBlocklistError.value =
      err instanceof ApiClientError ? err.message : 'Failed to clear blocklist.';
  } finally {
    clearingBlocklist.value = false;
  }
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
        <button type="button" class="btn" @click="autoRefresh = !autoRefresh">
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

        <button type="button" class="btn" :disabled="loading" @click="loadTab()">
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

    <ActiveQueueTab
      v-if="activeTab === 'active'"
      :queue-entries="queueEntries"
      :loading="loading"
      :can-manage="canManage"
      :can-manage-queue="canManageQueue"
      :can-manual-import="canManualImport"
      @manual-import="(entry) => (manualImportEntry = entry)"
      @remove="openRemove"
    />

    <DelayedGrabsTab
      v-else-if="activeTab === 'delayed'"
      :items="delayedItems"
      :loading="loading"
      :can-manage="canManage"
      :can-manage-queue="canManageQueue"
      :busy-id="busyId"
      :page="delayedPage"
      :total-pages="delayedTotalPages"
      @grab="handleGrabDelayed"
      @cancel="requestCancelDelayed"
      @update:page="(p) => (delayedPage = p)"
    />

    <ActivityHistoryTab
      v-else-if="activeTab === 'history'"
      :items="historyItems"
      :loading="loading"
      :page="historyPage"
      :total-pages="historyTotalPages"
      @update:page="(p) => (historyPage = p)"
    />

    <BlocklistTab
      v-else
      :items="blocklistItems"
      :loading="loading"
      :can-manage-queue="canManageQueue"
      :busy-id="busyId"
      :page="blocklistPage"
      :total-pages="blocklistTotalPages"
      @clear-all="clearBlocklistError = null; clearBlocklistConfirm = true"
      @remove="requestRemoveBlocklist"
      @update:page="(p) => (blocklistPage = p)"
    />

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

    <ConfirmModal
      :open="clearBlocklistConfirm"
      title="Clear Blocklist"
      message="Remove all entries from the blocklist? Previously rejected releases may be grabbed again."
      confirm-label="Clear All"
      danger
      :busy="clearingBlocklist"
      :error="clearBlocklistError"
      @close="clearBlocklistConfirm = false"
      @confirm="handleClearBlocklist"
    />

    <ConfirmModal
      :open="Boolean(cancelDelayedTarget)"
      title="Cancel Delayed Grab"
      :message="
        cancelDelayedTarget
          ? `Cancel delayed grab for '${cancelDelayedTarget.title}'? This release will not be sent to your download client.`
          : null
      "
      confirm-label="Cancel Grab"
      danger
      :busy="Boolean(cancelDelayedTarget && busyId === cancelDelayedTarget.id)"
      :error="cancelDelayedError"
      @close="closeCancelDelayedModal"
      @confirm="confirmCancelDelayed"
    />

    <ConfirmModal
      :open="Boolean(removeBlocklistTarget)"
      title="Remove Blocklist Entry"
      :message="
        removeBlocklistTarget
          ? `Remove '${removeBlocklistTarget.title}' from the blocklist? This release may be grabbed again by automatic searches.`
          : null
      "
      confirm-label="Remove"
      danger
      :busy="Boolean(removeBlocklistTarget && busyId === removeBlocklistTarget.id)"
      :error="removeBlocklistError"
      @close="closeRemoveBlocklistModal"
      @confirm="confirmRemoveBlocklist"
    />

    <ManualImportModal
      :open="Boolean(manualImportEntry)"
      :entry="manualImportEntry"
      @close="manualImportEntry = null"
      @imported="loadTab()"
    />
  </div>
</template>

<script setup lang="ts">
/**
 * Unmatched titles, unlinked episode files, and disk manual-import workbench (`/unmatched`).
 *
 * Uses `useAuthStore` and `useShellStore` to coordinate rematching, episode assignment,
 * tracked queue imports, and ad-hoc folder imports.
 * Route requires `library.manage`; queue import tabs check `queue.view` / `queue.manage`.
 */
import { computed, onMounted, ref, watch } from 'vue';
import { CheckCircle2, FolderInput, Loader2, RefreshCw } from 'lucide-vue-next';
import ManualImportModal from '@/components/activity/ManualImportModal.vue';
import UnmatchedTitlesTab from '@/components/activity/unmatched/UnmatchedTitlesTab.vue';
import UnmatchedEpisodesTab from '@/components/activity/unmatched/UnmatchedEpisodesTab.vue';
import DiskFileImportTab from '@/components/activity/unmatched/DiskFileImportTab.vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import CommandBar from '@/components/primitives/CommandBar.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import { getQueue, type QueueEntryResponse } from '@/api/acquisition';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import {
  deleteMediaFile,
  listUnmatched,
  type UnmatchedFileResponse,
  type UnmatchedItemResponse,
} from '@/api/media';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const auth = useAuthStore();
const shell = useShellStore();
const canManage = computed(() => auth.hasPermission('library.manage') && auth.canWrite);
const canDeleteFile = computed(() => auth.hasPermission('library.delete') && auth.canWrite);
const canManualImport = computed(
  () =>
    auth.hasPermission('queue.manage') &&
    auth.hasPermission('library.manage') &&
    auth.hasPermission('library.delete') &&
    auth.canWrite,
);

const activeTab = ref<'titles' | 'files' | 'queue' | 'disk'>('titles');
const loading = ref(false);
const error = ref('');
const feedback = ref('');

const libraries = ref<LibraryResponse[]>([]);
const selectedLibraryId = ref('');

const unmatchedItems = ref<UnmatchedItemResponse[]>([]);
const unmatchedFiles = ref<UnmatchedFileResponse[]>([]);
const deleteFileTarget = ref<UnmatchedFileResponse | null>(null);
const deletingFile = ref(false);
const deleteFileError = ref<string | null>(null);

const blockedQueue = ref<QueueEntryResponse[]>([]);
const manualImportEntry = ref<QueueEntryResponse | null>(null);
const diskTabRef = ref<InstanceType<typeof DiskFileImportTab> | null>(null);

let unmatchedSeq = 0;

const totalUnmatched = computed(
  () => unmatchedItems.value.length + unmatchedFiles.value.length + blockedQueue.value.length,
);

const tabs = computed(() => [
  {
    id: 'titles',
    label: 'Unmatched Titles',
    count: unmatchedItems.value.length,
    tone: unmatchedItems.value.length > 0 ? ('warn' as const) : undefined,
  },
  {
    id: 'files',
    label: 'Unmatched Episodes',
    count: unmatchedFiles.value.length,
    tone: unmatchedFiles.value.length > 0 ? ('warn' as const) : undefined,
  },
  {
    id: 'queue',
    label: 'Queue Manual Import',
    count: blockedQueue.value.length,
    tone: blockedQueue.value.length > 0 ? ('warn' as const) : undefined,
  },
  { id: 'disk', label: 'Disk File Import' },
]);

async function loadUnmatched(): Promise<void> {
  const seq = ++unmatchedSeq;
  loading.value = true;
  error.value = '';
  try {
    const [unm, qEntries] = await Promise.all([
      listUnmatched(selectedLibraryId.value ? { library_id: selectedLibraryId.value } : undefined),
      auth.hasPermission('queue.view') ? getQueue().catch(() => []) : Promise.resolve([]),
    ]);
    if (seq !== unmatchedSeq) return;
    unmatchedItems.value = unm.unmatched_items;
    unmatchedFiles.value = unm.unmatched_files;
    blockedQueue.value = qEntries.filter(
      (e) =>
        e.tracked_download?.state === 'needs_manual_import' ||
        e.tracked_download?.state === 'failed',
    );
  } catch (err) {
    if (seq !== unmatchedSeq) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load unmatched items.';
  } finally {
    if (seq === unmatchedSeq) {
      loading.value = false;
    }
  }
}

async function onItemResolved(msg: string): Promise<void> {
  feedback.value = msg;
  await loadUnmatched();
}

function requestDeleteFile(file: UnmatchedFileResponse): void {
  if (!canDeleteFile.value) return;
  deleteFileError.value = null;
  deleteFileTarget.value = file;
}

function closeDeleteFileModal(): void {
  deleteFileTarget.value = null;
  deleteFileError.value = null;
}

async function confirmDeleteFile(): Promise<void> {
  if (!deleteFileTarget.value || !canDeleteFile.value) return;
  deletingFile.value = true;
  deleteFileError.value = null;
  error.value = '';
  feedback.value = '';
  try {
    await deleteMediaFile(String(deleteFileTarget.value.file_id));
    feedback.value = `Deleted "${deleteFileTarget.value.relative_path}".`;
    closeDeleteFileModal();
    await loadUnmatched();
  } catch (err) {
    deleteFileError.value = err instanceof ApiClientError ? err.message : 'Failed to delete file.';
  } finally {
    deletingFile.value = false;
  }
}

function handleRefresh(): void {
  if (activeTab.value === 'disk') {
    diskTabRef.value?.refresh();
  } else {
    void loadUnmatched();
  }
}

watch(selectedLibraryId, () => void loadUnmatched());

onMounted(async () => {
  libraries.value = await listLibraries().catch(() => []);
  await loadUnmatched();
});
</script>

<template>
  <div class="space-y-4 min-w-0">
    <CommandBar
      :metrics="[
        { label: `${totalUnmatched} items needing attention`, tone: totalUnmatched > 0 ? 'warn' : 'ok' },
      ]"
    >
      <template #actions>
        <select
          v-if="activeTab === 'titles' || activeTab === 'files'"
          v-model="selectedLibraryId"
          class="field w-auto max-w-full min-w-0 text-base sm:text-sm"
          aria-label="Filter by library"
        >
          <option value="">All Libraries</option>
          <option v-for="lib in libraries" :key="String(lib.id)" :value="String(lib.id)">
            {{ lib.name }}
          </option>
        </select>

        <button
          type="button"
          class="btn"
          :disabled="loading"
          @click="handleRefresh"
        >
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Refresh</span>
        </button>
      </template>
    </CommandBar>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Unmatched & manual import sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <UnmatchedTitlesTab
      v-if="activeTab === 'titles'"
      :items="unmatchedItems"
      :loading="loading"
      :can-manage="canManage"
      @matched="onItemResolved"
      @error="(msg) => (error = msg)"
    />

    <UnmatchedEpisodesTab
      v-else-if="activeTab === 'files'"
      :files="unmatchedFiles"
      :loading="loading"
      :can-manage="canManage"
      :can-delete-file="canDeleteFile"
      @assigned="onItemResolved"
      @delete-file="requestDeleteFile"
      @error="(msg) => (error = msg)"
    />

    <section v-else-if="activeTab === 'queue'" class="space-y-2.5">
      <div
        v-if="!loading && blockedQueue.length === 0"
        class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
      >
        No downloads currently waiting for manual import.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
        <div
          v-for="entry in blockedQueue"
          :key="`${entry.item.client_id}-${entry.item.external_id}`"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 min-w-0"
        >
          <div class="min-w-0 flex-1 space-y-1">
            <div class="font-mono text-xs text-fg break-all">{{ entry.item.title }}</div>
            <div class="font-mono text-[11px] text-warn break-words">
              {{ entry.tracked_download?.status_message || entry.item.error_message || 'Manual import required' }}
            </div>
            <div class="font-mono text-[11px] text-muted">
              {{ entry.item.client_name }} · {{ formatBytes(entry.item.size_bytes) }}
            </div>
          </div>
          <button
            v-if="canManualImport && entry.tracked_download"
            type="button"
            class="btn btn-primary btn-sm shrink-0"
            @click="manualImportEntry = entry"
          >
            <FolderInput class="h-3.5 w-3.5" />
            <span>Resolve &amp; Import</span>
          </button>
        </div>
      </div>
    </section>

    <DiskFileImportTab
      v-else
      ref="diskTabRef"
      :initial-path="shell.libraries[0]?.root_folders[0]?.path"
      :can-manage="canManage"
      @imported="(msg) => (feedback = msg)"
      @error="(msg) => (error = msg)"
    />

    <ManualImportModal
      :open="Boolean(manualImportEntry)"
      :entry="manualImportEntry"
      @close="manualImportEntry = null"
      @imported="loadUnmatched()"
    />

    <ConfirmModal
      :open="Boolean(deleteFileTarget)"
      title="Delete Unmatched File"
      :message="deleteFileTarget ? `Delete '${deleteFileTarget.relative_path}' from disk?` : null"
      confirm-label="Delete File"
      danger
      :busy="deletingFile"
      :error="deleteFileError"
      @close="closeDeleteFileModal"
      @confirm="confirmDeleteFile"
    />
  </div>
</template>

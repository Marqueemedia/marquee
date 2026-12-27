<script setup lang="ts">
/**
 * Database & Configuration Backups tab for `SystemSettingsView`.
 *
 * Handles full SQLite database snapshot creation, JSON configuration exports, streaming download
 * links, upload-restore file selection, staged SQLite restore status/cancellation, and confirmed
 * restore/delete actions. Restores and `.sqlite` snapshot downloads/deletes are gated on
 * `canRestoreBackups` (effective `Admin` role with `system.settings` + `system.users`).
 */
import { computed, onMounted, ref } from 'vue';
import {
  AlertTriangle,
  Archive,
  Database,
  Download,
  Info,
  RotateCcw,
  Trash2,
  Upload,
  X,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import {
  backupDownloadUrl,
  cancelStagedDbRestore,
  createBackup,
  deleteBackup,
  getStagedDbRestore,
  restoreBackup,
  restoreBackupUpload,
  stageDbRestore,
  type BackupEntryResponse,
  type BackupKindDto,
  type StagedDbRestoreResponse,
} from '@/api/system';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatDateTime } from '@/lib/format';

const props = defineProps<{
  backups: BackupEntryResponse[];
  canRestoreBackups: boolean;
  databaseBackend: string | null;
}>();

const emit = defineEmits<{
  reload: [];
  feedback: [message: string];
  error: [message: string];
}>();

const isSqlite = computed(() => (props.databaseBackend ?? '').toLowerCase() === 'sqlite');
const isNonSqliteKnown = computed(
  () => Boolean(props.databaseBackend) && !isSqlite.value,
);

const uploadInput = ref<HTMLInputElement | null>(null);
const pendingUpload = ref<{ filename: string; content: string } | null>(null);
const stagedRestore = ref<StagedDbRestoreResponse | null>(null);
const busyKey = ref<string | null>(null);
const confirmAction = ref<{
  kind: 'restore' | 'stage_db_restore' | 'delete' | 'upload_restore';
  filename: string;
} | null>(null);
const confirmError = ref<string | null>(null);

async function loadStagedRestore(): Promise<void> {
  try {
    stagedRestore.value = await getStagedDbRestore();
  } catch {
    // Non-fatal: avoid disrupting backup listing if staged-restore probe fails transiently.
  }
}

onMounted(() => {
  void loadStagedRestore();
});

function requestBackupAction(action: {
  kind: 'restore' | 'stage_db_restore' | 'delete' | 'upload_restore';
  filename: string;
}): void {
  confirmError.value = null;
  confirmAction.value = action;
}

function closeConfirmModal(): void {
  confirmAction.value = null;
  confirmError.value = null;
  pendingUpload.value = null;
}

async function handleCreateBackup(kind: BackupKindDto): Promise<void> {
  busyKey.value = `backup:${kind}`;
  emit('feedback', '');
  emit('error', '');
  try {
    const res = await createBackup({ kind });
    const label = kind === 'sqlite_database' ? 'Full database backup' : 'Settings backup';
    emit('feedback', `${label} queued (job #${res.job_id}).`);
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Backup failed.');
  } finally {
    busyKey.value = null;
  }
}

async function handleCancelStagedRestore(): Promise<void> {
  busyKey.value = 'cancel_staged';
  emit('error', '');
  emit('feedback', '');
  try {
    await cancelStagedDbRestore();
    stagedRestore.value = null;
    emit('feedback', 'Cancelled pending database restore.');
  } catch (err) {
    emit(
      'error',
      err instanceof ApiClientError ? err.message : 'Failed to cancel pending database restore.',
    );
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
    emit('error', 'Failed to read selected backup file.');
  }
}

const confirmTitle = computed(() => {
  if (!confirmAction.value) return '';
  switch (confirmAction.value.kind) {
    case 'delete':
      return 'Delete Backup';
    case 'stage_db_restore':
      return 'Stage Database Restore';
    default:
      return 'Restore Backup';
  }
});

const confirmMessage = computed(() => {
  if (!confirmAction.value) return null;
  const { kind, filename } = confirmAction.value;
  if (kind === 'delete') {
    return `Delete backup '${filename}'?`;
  }
  if (kind === 'stage_db_restore') {
    return `Stage full SQLite database restore from '${filename}'? Marquee will verify snapshot integrity now and swap the database automatically on the next restart (a pre-restore safety backup will be saved automatically).`;
  }
  return `Restore settings from '${filename}'? This will overwrite current stored configuration.`;
});

const confirmLabel = computed(() => {
  if (!confirmAction.value) return 'Confirm';
  switch (confirmAction.value.kind) {
    case 'delete':
      return 'Delete';
    case 'stage_db_restore':
      return 'Stage Restore';
    default:
      return 'Restore';
  }
});

async function executeBackupAction(): Promise<void> {
  if (!confirmAction.value) return;
  const { kind, filename } = confirmAction.value;
  busyKey.value = filename;
  confirmError.value = null;
  emit('error', '');
  emit('feedback', '');
  try {
    if (kind === 'restore') {
      const res = await restoreBackup(filename);
      emit('feedback', `Restored ${res.settings_restored} settings from "${filename}".`);
    } else if (kind === 'stage_db_restore') {
      const res = await stageDbRestore(filename);
      stagedRestore.value = res;
      emit(
        'feedback',
        `Staged database restore from "${res.source_filename}". Restart Marquee to complete the restore.`,
      );
    } else if (kind === 'upload_restore') {
      if (!pendingUpload.value) {
        confirmError.value = 'No uploaded backup file is pending.';
        return;
      }
      const res = await restoreBackupUpload(pendingUpload.value);
      pendingUpload.value = null;
      emit(
        'feedback',
        `Restored ${res.settings_restored} settings from uploaded file "${filename}".`,
      );
    } else if (kind === 'delete') {
      await deleteBackup(filename);
      emit('feedback', `Deleted backup "${filename}".`);
    }
    closeConfirmModal();
    emit('reload');
  } catch (err) {
    confirmError.value = err instanceof ApiClientError ? err.message : 'Backup operation failed.';
  } finally {
    busyKey.value = null;
  }
}
</script>

<template>
  <section class="space-y-3">
    <!-- Pending staged SQLite DB restore banner -->
    <div
      v-if="stagedRestore"
      class="flex flex-col sm:flex-row sm:items-center justify-between gap-3 border border-warn/50 bg-warn-soft text-fg px-4 py-3 rounded-ui text-xs"
      role="status"
    >
      <div class="flex items-start gap-2.5 min-w-0">
        <AlertTriangle class="h-4 w-4 text-warn shrink-0 mt-0.5" />
        <div class="min-w-0 space-y-0.5">
          <div class="font-semibold text-warn">Pending Database Restore</div>
          <div class="font-mono break-all text-fg">
            {{ stagedRestore.source_filename }}
            <span class="text-muted">· staged {{ formatDateTime(stagedRestore.staged_at) }}</span>
          </div>
          <p class="text-muted">
            Restart Marquee to complete the database restore (a pre-restore safety backup will be
            saved automatically).
          </p>
        </div>
      </div>
      <button
        v-if="canRestoreBackups"
        type="button"
        class="btn btn-sm shrink-0"
        :disabled="busyKey === 'cancel_staged'"
        @click="handleCancelStagedRestore"
      >
        <X class="h-3.5 w-3.5" />
        <span>Cancel Pending Restore</span>
      </button>
    </div>

    <!-- PostgreSQL pg_dump info banner -->
    <div
      v-if="isNonSqliteKnown"
      class="flex items-start gap-2.5 border border-border bg-card px-4 py-3 rounded-ui text-xs text-muted"
    >
      <Info class="h-4 w-4 text-accent shrink-0 mt-0.5" />
      <p>
        Connected to <span class="font-mono text-fg uppercase">{{ databaseBackend }}</span>.
        In-app backups export encrypted application settings (<span class="font-mono">.json</span>);
        for full PostgreSQL database snapshots, use <span class="font-mono text-fg">pg_dump</span>.
      </p>
    </div>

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
        <span>Upload Settings (.json)</span>
      </button>
      <template v-if="isSqlite && canRestoreBackups">
        <button
          type="button"
          class="btn"
          :disabled="busyKey !== null"
          @click="handleCreateBackup('config_json')"
        >
          <Archive class="h-3.5 w-3.5" />
          <span>Export Settings (.json)</span>
        </button>
        <button
          type="button"
          class="btn btn-primary"
          :disabled="busyKey !== null"
          @click="handleCreateBackup('sqlite_database')"
        >
          <Database class="h-3.5 w-3.5" />
          <span>Create Full DB Backup</span>
        </button>
      </template>
      <button
        v-else
        type="button"
        class="btn btn-primary"
        :disabled="busyKey !== null"
        @click="handleCreateBackup('config_json')"
      >
        <Archive class="h-3.5 w-3.5" />
        <span>Create Settings Backup (.json)</span>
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
        <div class="min-w-0 space-y-1 font-mono">
          <div class="flex flex-wrap items-center gap-2 min-w-0">
            <span
              class="inline-flex items-center px-1.5 py-0.5 rounded-[2px] border text-[10px] font-semibold uppercase tracking-wide shrink-0"
              :class="
                b.kind === 'sqlite_database'
                  ? 'border-accent/40 bg-accent-soft text-accent'
                  : 'border-border bg-chip text-muted'
              "
            >
              {{ b.kind === 'sqlite_database' ? 'Full DB (.sqlite)' : 'Settings (.json)' }}
            </span>
            <span class="text-fg break-all">{{ b.filename }}</span>
          </div>
          <div class="text-[11px] text-muted tabular-nums">
            {{ formatBytes(b.size_bytes) }} · {{ formatDateTime(b.created_at) }}
          </div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <a
            v-if="canRestoreBackups || b.kind !== 'sqlite_database'"
            :href="backupDownloadUrl(b.filename)"
            :download="b.filename"
            class="btn btn-sm"
          >
            <Download class="h-3.5 w-3.5" />
            <span>Download</span>
          </a>
          <button
            v-if="canRestoreBackups && (b.kind === 'config_json' || isSqlite)"
            type="button"
            class="btn btn-sm"
            @click="
              requestBackupAction({
                kind: b.kind === 'sqlite_database' ? 'stage_db_restore' : 'restore',
                filename: b.filename,
              })
            "
          >
            <RotateCcw class="h-3.5 w-3.5" />
            <span>Restore</span>
          </button>
          <button
            v-if="canRestoreBackups || b.kind !== 'sqlite_database'"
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

    <ConfirmModal
      :open="Boolean(confirmAction)"
      :title="confirmTitle"
      :message="confirmMessage"
      :confirm-label="confirmLabel"
      danger
      :busy="Boolean(busyKey)"
      :error="confirmError"
      @close="closeConfirmModal"
      @confirm="executeBackupAction"
    />
  </section>
</template>

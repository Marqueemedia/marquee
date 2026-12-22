<script setup lang="ts">
/**
 * Configuration Backups tab for `SystemSettingsView`.
 *
 * Handles backup creation, download links, upload-restore file selection, and confirmed
 * restore/delete actions. Restore actions are gated on `canRestoreBackups` (`system.users`).
 */
import { ref } from 'vue';
import { Archive, Download, RotateCcw, Trash2, Upload } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import {
  backupDownloadUrl,
  createBackup,
  deleteBackup,
  restoreBackup,
  restoreBackupUpload,
  type BackupEntryResponse,
} from '@/api/system';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatDateTime } from '@/lib/format';

defineProps<{
  backups: BackupEntryResponse[];
  canRestoreBackups: boolean;
}>();

const emit = defineEmits<{
  reload: [];
  feedback: [message: string];
  error: [message: string];
}>();

const uploadInput = ref<HTMLInputElement | null>(null);
const pendingUpload = ref<{ filename: string; content: string } | null>(null);
const busyKey = ref<string | null>(null);
const confirmAction = ref<{
  kind: 'restore' | 'delete' | 'upload_restore';
  filename: string;
} | null>(null);
const confirmError = ref<string | null>(null);

function requestBackupAction(action: {
  kind: 'restore' | 'delete' | 'upload_restore';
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

async function handleCreateBackup(): Promise<void> {
  busyKey.value = 'backup';
  emit('feedback', '');
  try {
    const res = await createBackup();
    emit('feedback', `Backup queued (job #${res.job_id}).`);
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Backup failed.');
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
    } else if (kind === 'upload_restore' && pendingUpload.value) {
      const res = await restoreBackupUpload(pendingUpload.value);
      pendingUpload.value = null;
      emit(
        'feedback',
        `Restored ${res.settings_restored} settings from uploaded file "${filename}".`,
      );
    } else {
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
      <button
        type="button"
        class="btn btn-primary"
        :disabled="busyKey === 'backup'"
        @click="handleCreateBackup"
      >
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

    <ConfirmModal
      :open="Boolean(confirmAction)"
      :title="confirmAction?.kind === 'delete' ? 'Delete Backup' : 'Restore Backup'"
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
  </section>
</template>

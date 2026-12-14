<script setup lang="ts">
import { onMounted, ref } from 'vue';
import { ArrowUp, FileVideo, Folder, FolderInput, Loader2 } from 'lucide-vue-next';
import { importFile } from '@/api/mediaManagement';
import { browseFilesystem, type FsEntryResponse } from '@/api/system';
import type { VersionTargetSummaryResponse } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';

const props = defineProps<{
  initialPath?: string;
  targets: VersionTargetSummaryResponse[];
  canManage: boolean;
}>();

const emit = defineEmits<{
  imported: [message: string];
  error: [message: string];
}>();

const currentPath = ref('');
const parentPath = ref<string | null>(null);
const fsEntries = ref<FsEntryResponse[]>([]);
const fsLoading = ref(false);
const fsError = ref('');
const selectedFile = ref<FsEntryResponse | null>(null);
const selectedTargetId = ref('');
const importingFile = ref(false);
let fsSeq = 0;

async function browsePath(path?: string): Promise<void> {
  const seq = ++fsSeq;
  fsLoading.value = true;
  fsError.value = '';
  selectedFile.value = null;
  try {
    const res = await browseFilesystem({ path: path || undefined, include_files: true });
    if (seq !== fsSeq) return;
    currentPath.value = res.path;
    parentPath.value = res.parent ?? null;
    fsEntries.value = res.entries;
  } catch (err) {
    if (seq !== fsSeq) return;
    fsError.value = err instanceof ApiClientError ? err.message : 'Unable to browse filesystem path.';
  } finally {
    if (seq === fsSeq) {
      fsLoading.value = false;
    }
  }
}

async function handleDirectImport(): Promise<void> {
  if (!selectedFile.value || !selectedTargetId.value || !props.canManage) return;
  importingFile.value = true;
  emit('error', '');
  try {
    await importFile({
      source_path: selectedFile.value.path,
      version_target_id: selectedTargetId.value,
    });
    const name = selectedFile.value.name;
    selectedFile.value = null;
    emit('imported', `Imported "${name}" successfully.`);
    await browsePath(currentPath.value);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to import file.');
  } finally {
    importingFile.value = false;
  }
}

function refresh(): void {
  void browsePath(currentPath.value);
}

defineExpose({ refresh });

onMounted(() => void browsePath(props.initialPath));
</script>

<template>
  <section class="space-y-3">
    <p v-if="fsError" class="alert alert-err" role="alert">{{ fsError }}</p>
    <div class="flex flex-wrap items-center gap-2">
      <button
        v-if="parentPath"
        type="button"
        class="btn btn-sm"
        :disabled="fsLoading"
        @click="browsePath(parentPath)"
      >
        <ArrowUp class="h-3.5 w-3.5" />
        <span>Up</span>
      </button>
      <input
        v-model="currentPath"
        type="text"
        aria-label="Filesystem path"
        class="field font-mono text-base sm:text-sm flex-1 min-w-[200px]"
        placeholder="/path/to/media"
        @keydown.enter="browsePath(currentPath)"
      />
      <button type="button" class="btn btn-sm" :disabled="fsLoading" @click="browsePath(currentPath)">
        <Loader2 v-if="fsLoading" class="h-3.5 w-3.5 animate-spin" />
        <span>Open</span>
      </button>
    </div>

    <div class="border border-border rounded-ui bg-card divide-y divide-border max-h-[420px] overflow-y-auto">
      <div v-if="fsEntries.length === 0" class="py-8 text-center text-xs text-muted font-mono">
        Empty directory.
      </div>
      <button
        v-for="entry in fsEntries"
        :key="entry.path"
        type="button"
        class="w-full px-3.5 py-2 text-left flex items-center justify-between gap-2 text-xs font-mono hover:bg-obi cursor-pointer"
        :class="selectedFile?.path === entry.path ? 'bg-obi text-fg font-semibold' : 'text-fg'"
        @click="entry.is_dir ? browsePath(entry.path) : (selectedFile = entry)"
      >
        <span class="flex items-center gap-2 min-w-0">
          <Folder v-if="entry.is_dir" class="h-3.5 w-3.5 shrink-0 text-accent" />
          <FileVideo v-else class="h-3.5 w-3.5 shrink-0 text-muted" />
          <span class="truncate">{{ entry.name }}</span>
        </span>
        <span v-if="!entry.is_dir" class="tabular-nums text-muted shrink-0">
          {{ formatBytes(entry.size_bytes) }}
        </span>
      </button>
    </div>

    <div
      v-if="selectedFile && canManage"
      class="border border-border-strong bg-card rounded-ui p-3.5 space-y-3"
    >
      <div class="font-mono text-xs text-fg break-all">
        Selected: <strong>{{ selectedFile.path }}</strong>
      </div>
      <div class="flex flex-col sm:flex-row items-stretch sm:items-center gap-2">
        <select
          v-model="selectedTargetId"
          aria-label="Destination version target"
          class="field text-base sm:text-sm flex-1"
        >
          <option value="">Choose destination version target…</option>
          <option v-for="t in targets" :key="String(t.id)" :value="String(t.id)">
            {{ t.label }} — {{ t.folder_path }}
          </option>
        </select>
        <button
          type="button"
          class="btn btn-primary shrink-0"
          :disabled="!selectedTargetId || importingFile"
          @click="handleDirectImport"
        >
          <Loader2 v-if="importingFile" class="h-3.5 w-3.5 animate-spin" />
          <FolderInput v-else class="h-3.5 w-3.5" />
          <span>Import into Target</span>
        </button>
      </div>
    </div>
  </section>
</template>

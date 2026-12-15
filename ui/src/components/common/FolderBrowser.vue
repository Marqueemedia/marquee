<script setup lang="ts">
import { ArrowUp, Check, Folder, FolderOpen, Loader2 } from 'lucide-vue-next';
import { onMounted, ref } from 'vue';
import { browseFilesystem, type FsBrowseResponse } from '@/api/system';
import { ApiClientError } from '@/lib/api';

const props = withDefaults(
  defineProps<{
    initialPath?: string;
  }>(),
  { initialPath: '/' },
);

const emit = defineEmits<{
  select: [path: string];
  cancel: [];
}>();

const currentPath = ref(props.initialPath || '/');
const manualPath = ref(props.initialPath || '/');
const data = ref<FsBrowseResponse | null>(null);
const error = ref('');
const loading = ref(false);
let loadSeq = 0;

async function load(path: string): Promise<void> {
  const seq = ++loadSeq;
  const target = path.trim() || '/';
  loading.value = true;
  error.value = '';
  try {
    const res = await browseFilesystem({ path: target, include_files: false });
    if (seq !== loadSeq) return;
    data.value = res;
    currentPath.value = res.path;
    manualPath.value = res.path;
  } catch (err) {
    if (seq !== loadSeq) return;
    error.value = err instanceof ApiClientError ? err.message : `Unable to browse "${target}".`;
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

onMounted(() => {
  void load(currentPath.value);
});
</script>

<template>
  <div class="space-y-2.5 rounded-ui border border-border-strong bg-bg p-3">
    <div class="flex items-center gap-2">
      <input
        v-model="manualPath"
        type="text"
        aria-label="Directory path"
        placeholder="/media/movies"
        class="field flex-1 font-mono text-base sm:text-xs"
        @keyup.enter.prevent="load(manualPath)"
      />
      <button
        type="button"
        class="btn btn-sm shrink-0"
        :disabled="loading"
        @click="load(manualPath)"
      >
        <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
        <span>Go</span>
      </button>
      <button
        v-if="data?.parent"
        type="button"
        class="btn btn-sm shrink-0"
        title="Parent directory"
        aria-label="Parent directory"
        :disabled="loading"
        @click="load(data.parent)"
      >
        <ArrowUp class="h-3.5 w-3.5" />
      </button>
    </div>

    <p v-if="error" class="alert alert-err text-xs" role="alert">{{ error }}</p>

    <div v-if="data" class="flex items-center justify-between gap-2 font-mono text-[11px] text-muted">
      <span class="truncate">{{ data.path }}</span>
      <span class="shrink-0">{{ data.entries.filter((e) => e.is_dir).length }} folder(s)</span>
    </div>

    <div class="max-h-48 overflow-y-auto rounded-ui border border-border bg-card divide-y divide-border text-xs">
      <button
        v-for="dir in (data?.entries ?? []).filter((e) => e.is_dir)"
        :key="dir.path"
        type="button"
        class="flex min-h-10 sm:min-h-8 w-full items-center gap-2 px-3 py-1.5 text-left text-fg hover:bg-obi transition-colors cursor-pointer"
        @click="load(dir.path)"
      >
        <Folder class="h-3.5 w-3.5 shrink-0 text-muted" />
        <span class="truncate font-mono">{{ dir.name }}</span>
      </button>
      <div
        v-if="data && data.entries.filter((e) => e.is_dir).length === 0"
        class="flex items-center justify-center gap-2 py-5 text-muted"
      >
        <FolderOpen class="h-4 w-4" />
        <span>No subdirectories</span>
      </div>
      <div
        v-if="!data && loading"
        class="flex items-center justify-center gap-2 py-5 text-muted"
      >
        <Loader2 class="h-4 w-4 animate-spin" />
        <span>Reading directory…</span>
      </div>
    </div>

    <div class="flex items-center justify-end gap-2">
      <button type="button" class="btn btn-sm btn-ghost" @click="emit('cancel')">Cancel</button>
      <button
        type="button"
        class="btn btn-sm btn-primary"
        :disabled="loading || !data || Boolean(error)"
        @click="emit('select', currentPath)"
      >
        <Check class="h-3.5 w-3.5" />
        <span>Select This Folder</span>
      </button>
    </div>
  </div>
</template>

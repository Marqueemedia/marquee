<script setup lang="ts">
/**
 * Server-side filesystem directory picker backed by `/api/v1/system/filesystem`.
 *
 * When mounted with an `initialPath` that does not exist on disk, gracefully walks up
 * parent segments to the nearest readable directory (ultimately `/`) instead of leaving
 * the picker empty on an error state.
 */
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

function fallbackCandidates(startPath: string): string[] {
  const normalized = startPath.trim().replace(/\/+$/, '') || '/';
  const candidates: string[] = [normalized];
  let cursor = normalized;
  while (cursor !== '/' && cursor.includes('/')) {
    const idx = cursor.lastIndexOf('/');
    cursor = idx <= 0 ? '/' : cursor.slice(0, idx);
    if (!candidates.includes(cursor)) {
      candidates.push(cursor);
    }
  }
  if (!candidates.includes('/')) {
    candidates.push('/');
  }
  return candidates;
}

async function load(path: string, options?: { fallbackToParent?: boolean }): Promise<void> {
  const seq = ++loadSeq;
  const target = path.trim() || '/';
  const candidates = options?.fallbackToParent ? fallbackCandidates(target) : [target];
  loading.value = true;
  error.value = '';
  let lastErr: unknown = null;
  try {
    for (const candidate of candidates) {
      try {
        const res = await browseFilesystem({ path: candidate, include_files: false });
        if (seq !== loadSeq) return;
        data.value = res;
        currentPath.value = res.path;
        manualPath.value = res.path;
        error.value = '';
        return;
      } catch (err) {
        if (seq !== loadSeq) return;
        lastErr = err;
      }
    }
    error.value =
      lastErr instanceof ApiClientError ? lastErr.message : `Unable to browse "${target}".`;
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

onMounted(() => {
  void load(currentPath.value, { fallbackToParent: true });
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

<script setup lang="ts">
/**
 * 1-click scoped Community Profile Import modal (`Import TRaSH / Dictionarry…`).
 *
 * Pre-locks `media_type` to the active media tab (`movie`, `series`, or `anime`), hides raw GitHub
 * repository/branch fields behind an optional disclosure, and optionally registers a recurring
 * sync source when "Keep auto-synced" is checked.
 */
import { ChevronDown, ChevronRight, Download, Loader2, RefreshCw } from 'lucide-vue-next';
import { computed, ref, watch } from 'vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createSyncSource,
  importQualityCatalog,
  listQualityCatalog,
  type CatalogProfileEntryResponse,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  open: boolean;
  mediaType: 'movie' | 'series' | 'anime';
}>();

const emit = defineEmits<{
  close: [];
  imported: [];
  notify: [message: string];
  error: [message: string];
}>();

const kind = ref<'profilarr' | 'trash'>('profilarr');
const repoUrl = ref('https://github.com/Dictionarry-Hub/database');
const branch = ref('stable');
const showCustomRepo = ref(false);
const keepSynced = ref(false);
const loading = ref(false);
const importing = ref(false);
const modalError = ref('');
const entries = ref<CatalogProfileEntryResponse[]>([]);
const selectedUrls = ref<string[]>([]);
let loadSeq = 0;

const mediaLabel = computed(() =>
  props.mediaType === 'movie' ? 'Movies' : props.mediaType === 'anime' ? 'Anime' : 'TV & Daily',
);

function selectEcosystem(next: 'profilarr' | 'trash'): void {
  kind.value = next;
  if (next === 'profilarr') {
    repoUrl.value = 'https://github.com/Dictionarry-Hub/database';
    branch.value = 'stable';
  } else {
    repoUrl.value = 'https://github.com/TRaSH-Guides/Guides';
    branch.value = 'master';
  }
  void loadCatalog();
}

async function loadCatalog(): Promise<void> {
  if (!props.open) return;
  const seq = ++loadSeq;
  loading.value = true;
  modalError.value = '';
  entries.value = [];
  selectedUrls.value = [];
  try {
    const list = await listQualityCatalog({
      kind: kind.value,
      repo_url: repoUrl.value.trim(),
      branch: branch.value.trim() || (kind.value === 'trash' ? 'master' : 'stable'),
      media_type: props.mediaType,
    });
    if (seq !== loadSeq) return;
    entries.value = list;
  } catch (err) {
    if (seq !== loadSeq) return;
    modalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to load community profiles.';
  } finally {
    if (seq === loadSeq) loading.value = false;
  }
}

watch(
  () => [props.open, props.mediaType] as const,
  ([isOpen]) => {
    if (!isOpen) return;
    showCustomRepo.value = false;
    keepSynced.value = false;
    modalError.value = '';
    void loadCatalog();
  },
);

function toggleUrl(url: string): void {
  selectedUrls.value = selectedUrls.value.includes(url)
    ? selectedUrls.value.filter((u) => u !== url)
    : [...selectedUrls.value, url];
}

async function importSelected(): Promise<void> {
  if (!selectedUrls.value.length || importing.value) return;
  importing.value = true;
  modalError.value = '';
  try {
    const effectiveBranch = branch.value.trim() || (kind.value === 'trash' ? 'master' : 'stable');
    const res = await importQualityCatalog({
      kind: kind.value,
      repo_url: repoUrl.value.trim(),
      branch: effectiveBranch,
      media_type: props.mediaType,
      selected_urls: selectedUrls.value,
    });
    let syncWarning = '';
    if (keepSynced.value) {
      try {
        await createSyncSource({
          name: `${kind.value === 'trash' ? 'TRaSH Guides' : 'Profilarr / Dictionarry'} (${mediaLabel.value})`,
          kind: kind.value,
          repo_url: repoUrl.value.trim(),
          branch: effectiveBranch,
          media_type: props.mediaType,
          enabled: true,
          selected_profiles: selectedUrls.value,
        });
      } catch (syncErr) {
        syncWarning =
          syncErr instanceof ApiClientError
            ? syncErr.message
            : 'Auto-sync source could not be created.';
      }
    }
    emit('imported');
    if (syncWarning) {
      emit(
        'error',
        `Imported ${res.profiles_synced} ${mediaLabel.value} profile(s), but auto-sync setup failed: ${syncWarning}`,
      );
    } else {
      emit(
        'notify',
        `Imported ${res.profiles_synced} ${mediaLabel.value} profile(s) and ${res.formats_synced} custom format(s) from ${res.kind}.`,
      );
    }
    emit('close');
  } catch (err) {
    modalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to import selected profiles.';
  } finally {
    importing.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="`Import ${mediaLabel} Profiles (TRaSH / Dictionarry)`"
    size="lg"
    :busy="importing"
    @close="emit('close')"
  >
    <div class="space-y-3.5 text-xs">
      <p class="text-muted">
        Pick official community profiles built for <strong class="text-fg">{{ mediaLabel }}</strong>. Marquee automatically imports their Custom Formats and scores — no JSON editing required.
      </p>

      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="px-2.5 py-1.5 rounded-ui border text-xs font-medium cursor-pointer"
            :class="kind === 'profilarr' ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-bg text-muted'"
            @click="selectEcosystem('profilarr')"
          >
            Profilarr / Dictionarry
          </button>
          <button
            type="button"
            class="px-2.5 py-1.5 rounded-ui border text-xs font-medium cursor-pointer"
            :class="kind === 'trash' ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-bg text-muted'"
            @click="selectEcosystem('trash')"
          >
            TRaSH Guides
          </button>
        </div>

        <button type="button" class="btn btn-sm" :disabled="loading" @click="loadCatalog">
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Refresh List</span>
        </button>
      </div>

      <button
        type="button"
        class="inline-flex items-center gap-1 text-[11px] font-mono text-muted hover:text-fg cursor-pointer"
        @click="showCustomRepo = !showCustomRepo"
      >
        <ChevronDown v-if="showCustomRepo" class="h-3.5 w-3.5" />
        <ChevronRight v-else class="h-3.5 w-3.5" />
        <span>Custom GitHub fork</span>
      </button>

      <div v-if="showCustomRepo" class="grid grid-cols-1 sm:grid-cols-3 gap-2 rounded-ui border border-border bg-bg p-2.5">
        <label class="block space-y-1 sm:col-span-2">
          <span class="micro-label">Repository URL</span>
          <input v-model="repoUrl" type="url" class="field font-mono text-base sm:text-xs" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Branch</span>
          <input v-model="branch" type="text" class="field font-mono text-base sm:text-xs" />
        </label>
      </div>

      <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>

      <div v-if="loading" class="py-8 text-center text-muted font-mono">
        Fetching {{ mediaLabel }} profiles…
      </div>
      <div v-else-if="!entries.length" class="border border-dashed border-border rounded-ui py-6 text-center text-muted">
        No profiles found for {{ mediaLabel }} in this repository.
      </div>
      <div v-else class="space-y-2">
        <div class="flex items-center justify-between gap-2">
          <span class="font-mono text-[11px] text-muted">{{ entries.length }} available</span>
          <button
            type="button"
            class="text-[11px] font-mono text-muted hover:text-fg underline-offset-2 hover:underline cursor-pointer"
            @click="selectedUrls = entries.map((e) => e.download_url)"
          >
            Select all
          </button>
        </div>
        <div class="grid gap-2 sm:grid-cols-2 max-h-64 overflow-y-auto pr-0.5">
          <label
            v-for="entry in entries"
            :key="entry.download_url"
            class="flex items-center justify-between gap-2 rounded-ui border px-3 py-2 cursor-pointer"
            :class="
              selectedUrls.includes(entry.download_url)
                ? 'border-accent bg-accent/10'
                : 'border-border bg-bg hover:border-border-strong'
            "
          >
            <div class="flex items-center gap-2 min-w-0">
              <input
                type="checkbox"
                class="accent-[var(--accent)]"
                :checked="selectedUrls.includes(entry.download_url)"
                @change="toggleUrl(entry.download_url)"
              />
              <span class="font-medium text-fg truncate">{{ entry.name }}</span>
            </div>
            <span v-if="entry.already_imported" class="chip text-ok text-[10px] shrink-0">IMPORTED</span>
          </label>
        </div>
      </div>

      <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer pt-1">
        <input v-model="keepSynced" type="checkbox" class="accent-[var(--accent)]" />
        <span>Keep selected profiles auto-synced on schedule</span>
      </label>
    </div>

    <template #footer>
      <button type="button" class="btn btn-sm" :disabled="importing" @click="emit('close')">
        Cancel
      </button>
      <button
        type="button"
        class="btn btn-sm btn-primary"
        :disabled="importing || selectedUrls.length === 0"
        @click="importSelected"
      >
        <Loader2 v-if="importing" class="h-3.5 w-3.5 animate-spin" />
        <Download v-else class="h-3.5 w-3.5" />
        <span>Import Selected ({{ selectedUrls.length }})</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>

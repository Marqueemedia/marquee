<script setup lang="ts">
/**
 * Repository browser card for importing TRaSH Guides or Profilarr profiles.
 */
import { Download, Loader2, RefreshCw } from 'lucide-vue-next';
import { ref } from 'vue';
import {
  importQualityCatalog,
  listQualityCatalog,
  type CatalogProfileEntryResponse,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';

const kind = defineModel<'profilarr' | 'trash'>('kind', { required: true });
const repoUrl = defineModel<string>('repoUrl', { required: true });
const branch = defineModel<string>('branch', { required: true });
const mediaType = defineModel<string>('mediaType', { required: true });

const emit = defineEmits<{
  reload: [];
  notify: [message: string];
  error: [message: string];
}>();

const loading = ref(false);
const importing = ref(false);
const entries = ref<CatalogProfileEntryResponse[]>([]);
const selectedUrls = ref<string[]>([]);
const importWarnings = ref<string[]>([]);
let catalogSeq = 0;

function selectEcosystem(next: 'profilarr' | 'trash'): void {
  kind.value = next;
  entries.value = [];
  selectedUrls.value = [];
  if (next === 'profilarr') {
    repoUrl.value = 'https://github.com/Dictionarry-Hub/database';
    branch.value = 'stable';
  } else {
    repoUrl.value = 'https://github.com/TRaSH-Guides/Guides';
    branch.value = 'master';
  }
}

async function loadCatalog(): Promise<void> {
  const seq = ++catalogSeq;
  loading.value = true;
  try {
    const list = await listQualityCatalog({
      kind: kind.value,
      repo_url: repoUrl.value.trim(),
      branch: branch.value.trim() || (kind.value === 'trash' ? 'master' : 'stable'),
      media_type: mediaType.value,
    });
    if (seq !== catalogSeq) return;
    entries.value = list;
    selectedUrls.value = [];
    if (!list.length) {
      emit('notify', 'No profiles found in that repository path.');
    }
  } catch (err) {
    if (seq !== catalogSeq) return;
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to load community catalog.');
  } finally {
    if (seq === catalogSeq) {
      loading.value = false;
    }
  }
}

function toggleUrl(url: string): void {
  if (selectedUrls.value.includes(url)) {
    selectedUrls.value = selectedUrls.value.filter((u) => u !== url);
  } else {
    selectedUrls.value = [...selectedUrls.value, url];
  }
}

async function importSelected(): Promise<void> {
  if (!selectedUrls.value.length) return;
  importing.value = true;
  importWarnings.value = [];
  try {
    const res = await importQualityCatalog({
      kind: kind.value,
      repo_url: repoUrl.value.trim(),
      branch: branch.value.trim() || (kind.value === 'trash' ? 'master' : 'stable'),
      media_type: mediaType.value,
      selected_urls: selectedUrls.value,
    });
    importWarnings.value = res.warnings ?? [];
    const warnSuffix = importWarnings.value.length
      ? ` (${importWarnings.value.length} warning${importWarnings.value.length === 1 ? '' : 's'})`
      : '';
    emit(
      'notify',
      `Imported ${res.profiles_synced} profile(s) and ${res.formats_synced} custom format(s) from ${res.kind}${warnSuffix}.`,
    );
    selectedUrls.value = [];
    emit('reload');
    await loadCatalog();
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to import selected profiles.');
  } finally {
    importing.value = false;
  }
}
</script>

<template>
  <div class="plate">
    <div class="plate-header flex-wrap gap-2">
      <span class="micro-label">COMMUNITY PROFILE CATALOG (TRASH GUIDES &amp; PROFILARR)</span>
      <div class="flex items-center gap-1.5">
        <button
          type="button"
          class="px-2.5 py-1 rounded-ui border font-mono text-[11px] cursor-pointer"
          :class="kind === 'profilarr' ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted'"
          @click="selectEcosystem('profilarr')"
        >
          Profilarr / Dictionarry
        </button>
        <button
          type="button"
          class="px-2.5 py-1 rounded-ui border font-mono text-[11px] cursor-pointer"
          :class="kind === 'trash' ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted'"
          @click="selectEcosystem('trash')"
        >
          TRaSH Guides
        </button>
      </div>
    </div>

    <div class="plate-body space-y-3">
      <p class="text-xs text-muted">
        Browse community profiles and cherry-pick the exact ones you want — Marquee imports each selected profile along with its referenced Custom Formats.
      </p>

      <div class="grid grid-cols-1 sm:grid-cols-4 gap-2.5">
        <label class="block space-y-1 sm:col-span-2">
          <span class="micro-label">Repository URL</span>
          <input v-model="repoUrl" type="url" class="field font-mono text-base sm:text-xs" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Branch</span>
          <input v-model="branch" type="text" class="field font-mono text-base sm:text-xs" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Media Type</span>
          <select v-model="mediaType" class="field text-base sm:text-xs">
            <option value="movie">Movies (Radarr)</option>
            <option value="series">TV Series (Sonarr)</option>
            <option value="anime">Anime (Sonarr)</option>
          </select>
        </label>
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2">
        <button type="button" class="btn btn-sm btn-primary" :disabled="loading" @click="loadCatalog">
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Load Catalog</span>
        </button>

        <div v-if="entries.length" class="flex items-center gap-2">
          <button
            type="button"
            class="btn btn-sm"
            @click="selectedUrls = entries.map((e) => e.download_url)"
          >
            Select All ({{ entries.length }})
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
        </div>
      </div>

      <div
        v-if="entries.length"
        class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3 max-h-72 overflow-y-auto pr-0.5"
      >
        <label
          v-for="entry in entries"
          :key="entry.download_url"
          class="flex items-center justify-between gap-2 rounded-ui border px-3 py-2 text-xs cursor-pointer transition-colors"
          :class="
            selectedUrls.includes(entry.download_url)
              ? 'border-accent bg-accent/10'
              : 'border-border bg-bg hover:border-border-strong'
          "
        >
          <div class="flex items-center gap-2 min-w-0">
            <input
              type="checkbox"
              :checked="selectedUrls.includes(entry.download_url)"
              class="accent-[var(--accent)]"
              @change="toggleUrl(entry.download_url)"
            />
            <span class="font-medium text-fg truncate">{{ entry.name }}</span>
          </div>
          <span v-if="entry.already_imported" class="chip text-ok text-[10px] shrink-0">IMPORTED</span>
        </label>
      </div>
      <ul
        v-if="importWarnings.length"
        class="rounded-ui border border-warn/40 bg-warn-soft p-2.5 space-y-1 text-[11px] font-mono text-warn"
        role="status"
      >
        <li v-for="(w, idx) in importWarnings" :key="idx" class="break-words">
          {{ w }}
        </li>
      </ul>
    </div>
  </div>
</template>

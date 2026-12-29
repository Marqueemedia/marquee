<script setup lang="ts">
/**
 * Direct JSON/YAML paste import card for custom formats and quality profiles.
 */
import { Loader2, Upload } from 'lucide-vue-next';
import { ref } from 'vue';
import { importRawQualityPayload } from '@/api/quality';
import { ApiClientError } from '@/lib/api';

const emit = defineEmits<{
  reload: [];
  notify: [message: string];
  error: [message: string];
}>();

const importKind = ref<'profilarr' | 'trash'>('profilarr');
const importMediaType = ref('movie');
const importPayload = ref('');
const importing = ref(false);
const importWarnings = ref<string[]>([]);

async function handleImportRaw(): Promise<void> {
  if (!importPayload.value.trim()) return;
  importing.value = true;
  importWarnings.value = [];
  try {
    const res = await importRawQualityPayload({
      kind: importKind.value,
      media_type: importMediaType.value,
      payload: importPayload.value,
    });
    importPayload.value = '';
    importWarnings.value = res.warnings ?? [];
    const warnSuffix = importWarnings.value.length
      ? ` (${importWarnings.value.length} warning${importWarnings.value.length === 1 ? '' : 's'})`
      : '';
    emit(
      'notify',
      `Imported ${res.profiles_synced} profile(s) and ${res.formats_synced} custom format(s)${warnSuffix}.`,
    );
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to import pasted payload.');
  } finally {
    importing.value = false;
  }
}
</script>

<template>
  <div class="plate">
    <div class="plate-header">
      <span class="micro-label">DIRECT PASTE IMPORT</span>
    </div>
    <div class="plate-body space-y-2.5 text-xs">
      <p class="text-muted">
        Paste a single Profilarr YAML or TRaSH JSON Custom Format or Quality Profile to import immediately.
      </p>
      <div class="flex flex-wrap gap-2 min-w-0">
        <select v-model="importKind" aria-label="Import format kind" class="field w-auto max-w-full min-w-0 text-base sm:text-xs">
          <option value="profilarr">Profilarr YAML</option>
          <option value="trash">TRaSH JSON</option>
        </select>
        <select v-model="importMediaType" aria-label="Import media type" class="field w-auto max-w-full min-w-0 text-base sm:text-xs">
          <option value="movie">Movies</option>
          <option value="series">TV Series</option>
          <option value="anime">Anime</option>
          <option value="any">Any</option>
        </select>
      </div>
      <textarea
        v-model="importPayload" aria-label="Profile JSON or YAML payload"
        rows="4"
        placeholder="Paste Profilarr YAML or TRaSH JSON payload here…"
        class="field w-full font-mono text-base sm:text-xs"
      />
      <button
        type="button"
        class="btn btn-sm btn-primary"
        :disabled="importing || !importPayload.trim()"
        @click="handleImportRaw"
      >
        <Loader2 v-if="importing" class="h-3.5 w-3.5 animate-spin" />
        <Upload v-else class="h-3.5 w-3.5" />
        <span>Import Payload</span>
      </button>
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

<script setup lang="ts">
/**
 * Settings tab managing TMDB/TVDB import exclusions to prevent excluded titles from being re-added by lists or searches.
 */
import { computed, reactive, ref } from 'vue';
import { Plus, Trash2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  addImportExclusion,
  removeImportExclusion,
  type ImportExclusionResponse,
} from '@/api/mediaManagement';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

const auth = useAuthStore();
const canManageLibrary = computed(() => auth.hasPermission('library.manage'));

const props = defineProps<{
  exclusions: ImportExclusionResponse[];
}>();

const emit = defineEmits<{
  'update:exclusions': [items: ImportExclusionResponse[]];
  feedback: [message: string];
  error: [message: string];
}>();

const addOpen = ref(false);
const adding = ref(false);
const modalError = ref('');

const removeTarget = ref<ImportExclusionResponse | null>(null);
const removing = ref(false);
const removeError = ref<string | null>(null);

const form = reactive({
  media_type: 'movie' as 'movie' | 'series' | 'anime',
  tmdb_id: '' as string | number,
  tvdb_id: '' as string | number,
  title: '',
  year: '' as string | number,
});

function formatExclusionIds(ex: ImportExclusionResponse): string {
  const parts: string[] = [];
  if (ex.tmdb_id != null) parts.push(`TMDB #${ex.tmdb_id}`);
  if (ex.tvdb_id != null) parts.push(`TVDB #${ex.tvdb_id}`);
  return parts.join(' · ') || 'No ID';
}

async function handleAdd(): Promise<void> {
  if (adding.value || !canManageLibrary.value) return;
  const tmdbStr = String(form.tmdb_id ?? '').trim();
  const tvdbStr = String(form.tvdb_id ?? '').trim();
  const tmdbNum = tmdbStr ? Number(tmdbStr) : null;
  const tvdbNum = tvdbStr ? Number(tvdbStr) : null;
  const validTmdb = tmdbNum != null && Number.isFinite(tmdbNum) && tmdbNum > 0;
  const validTvdb = tvdbNum != null && Number.isFinite(tvdbNum) && tvdbNum > 0;
  if ((!validTmdb && !validTvdb) || !form.title.trim()) {
    modalError.value = 'Enter a title and at least one positive TMDB or TVDB ID.';
    return;
  }
  adding.value = true;
  modalError.value = '';
  emit('error', '');
  emit('feedback', '');
  try {
    const yearStr = String(form.year ?? '').trim();
    const yearNum = yearStr ? Number(yearStr) : null;
    const saved = await addImportExclusion({
      media_type: form.media_type,
      tmdb_id: validTmdb ? Math.trunc(tmdbNum!) : null,
      tvdb_id: validTvdb ? Math.trunc(tvdbNum!) : null,
      title: form.title.trim(),
      year: yearNum && Number.isFinite(yearNum) ? Math.trunc(yearNum) : null,
    });
    emit('update:exclusions', [saved, ...props.exclusions]);
    form.tmdb_id = '';
    form.tvdb_id = '';
    form.title = '';
    form.year = '';
    addOpen.value = false;
    emit('feedback', `Added import exclusion for "${saved.title}".`);
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to add import exclusion.';
  } finally {
    adding.value = false;
  }
}

function requestRemove(ex: ImportExclusionResponse): void {
  if (!canManageLibrary.value) return;
  removeError.value = null;
  removeTarget.value = ex;
}

function closeRemoveModal(): void {
  if (removing.value) return;
  removeTarget.value = null;
  removeError.value = null;
}

async function confirmRemove(): Promise<void> {
  if (!removeTarget.value || removing.value || !canManageLibrary.value) return;
  const target = removeTarget.value;
  const id = String(target.id);
  removing.value = true;
  removeError.value = null;
  try {
    await removeImportExclusion(id);
    emit(
      'update:exclusions',
      props.exclusions.filter((e) => String(e.id) !== id),
    );
    removeTarget.value = null;
    emit('feedback', `Removed import exclusion for "${target.title}".`);
  } catch (err) {
    removeError.value =
      err instanceof ApiClientError ? err.message : 'Failed to remove exclusion.';
  } finally {
    removing.value = false;
  }
}
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <span class="micro-label">IMPORT EXCLUSIONS ({{ exclusions.length }})</span>
      <button
        v-if="canManageLibrary"
        type="button"
        class="btn btn-sm btn-primary"
        @click="modalError = ''; addOpen = true"
      >
        <Plus class="h-3.5 w-3.5" />
        <span>Add Exclusion</span>
      </button>
    </header>
    <div v-if="exclusions.length === 0" class="py-10 text-center text-xs font-mono text-muted">
      No import exclusions configured.
    </div>
    <ul v-else class="divide-y divide-border">
      <li
        v-for="ex in exclusions"
        :key="String(ex.id)"
        class="px-4 py-2.5 flex items-center justify-between gap-2 text-xs"
      >
        <div class="min-w-0">
          <span class="font-medium text-fg">{{ ex.title }}</span>
          <span v-if="ex.year" class="font-mono text-muted ml-1">({{ ex.year }})</span>
          <span class="font-mono text-[10px] uppercase text-muted ml-2">{{ ex.media_type }} · {{ formatExclusionIds(ex) }}</span>
        </div>
        <button
          v-if="canManageLibrary"
          type="button"
          class="btn btn-sm text-err"
          :aria-label="`Remove exclusion for ${ex.title}`"
          @click="requestRemove(ex)"
        >
          <Trash2 class="h-3.5 w-3.5" />
        </button>
      </li>
    </ul>

    <ArchitecturalModal
      :open="addOpen"
      title="Add Import Exclusion"
      size="sm"
      :busy="adding"
      @close="addOpen = false"
    >
      <form id="add-exclusion-form" class="space-y-3" @submit.prevent="handleAdd">
        <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>
        <label class="block space-y-1">
          <span class="micro-label">Media Type</span>
          <select v-model="form.media_type" class="field text-base sm:text-sm">
            <option value="movie">Movie</option>
            <option value="series">Series</option>
            <option value="anime">Anime</option>
          </select>
        </label>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">TMDB ID (optional if TVDB set)</span>
            <input v-model="form.tmdb_id" type="number" min="1" class="field font-mono text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">TVDB ID (optional if TMDB set)</span>
            <input v-model="form.tvdb_id" type="number" min="1" class="field font-mono text-base sm:text-sm" />
          </label>
        </div>
        <label class="block space-y-1">
          <span class="micro-label">Title</span>
          <input v-model="form.title" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Year (optional)</span>
          <input v-model="form.year" type="number" min="1880" max="2100" class="field font-mono text-base sm:text-sm" />
        </label>
      </form>
      <template #footer>
        <button type="button" class="btn" :disabled="adding" @click="addOpen = false">Cancel</button>
        <button type="submit" form="add-exclusion-form" class="btn btn-primary" :disabled="adding">
          Add Exclusion
        </button>
      </template>
    </ArchitecturalModal>

    <ConfirmModal
      :open="Boolean(removeTarget)"
      title="Remove Import Exclusion"
      :message="
        removeTarget
          ? `Remove '${removeTarget.title}'${removeTarget.year ? ` (${removeTarget.year})` : ''} (${formatExclusionIds(removeTarget)}) from import exclusions? This title may be re-imported automatically by future scans or sync lists.`
          : null
      "
      confirm-label="Remove"
      danger
      :busy="removing"
      :error="removeError"
      @close="closeRemoveModal"
      @confirm="confirmRemove"
    />
  </section>
</template>

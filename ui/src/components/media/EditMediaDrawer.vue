<script setup lang="ts">
import { reactive, ref, watch } from 'vue';
import { Loader2, Plus, X } from 'lucide-vue-next';
import SlideOverInspector from '@/components/primitives/SlideOverInspector.vue';
import {
  updateMediaItem,
  type MediaAliasDto,
  type MediaItemDetailResponse,
} from '@/api/media';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  open: boolean;
  media: MediaItemDetailResponse | null;
}>();

const emit = defineEmits<{
  close: [];
  saved: [];
}>();

const saving = ref(false);
const error = ref('');
const newAlias = ref('');

const form = reactive({
  title: '',
  year: '' as string | number,
  status: '',
  overview: '',
  series_type: 'standard' as 'standard' | 'daily' | 'anime',
  episode_ordering: 'tmdb_aired' as 'tmdb_aired' | 'tmdb_episode_group' | 'absolute' | 'tvdb_aired',
  network_name: '',
  broadcast_type: '',
  in_cinemas_date: '',
  digital_release_date: '',
  physical_release_date: '',
  aliases: [] as MediaAliasDto[],
});

watch(
  () => [props.open, props.media] as const,
  ([isOpen, m]) => {
    if (!isOpen || !m) return;
    error.value = '';
    newAlias.value = '';
    form.title = m.title;
    form.year = m.year ?? '';
    form.status = m.status ?? '';
    form.overview = m.overview ?? '';
    form.series_type = m.series_details?.series_type ?? 'standard';
    form.episode_ordering = m.series_details?.episode_ordering ?? 'tmdb_aired';
    form.network_name = m.series_details?.network_name ?? '';
    form.broadcast_type = m.series_details?.broadcast_type ?? '';
    form.in_cinemas_date = m.movie_details?.in_cinemas_date ?? '';
    form.digital_release_date = m.movie_details?.digital_release_date ?? '';
    form.physical_release_date = m.movie_details?.physical_release_date ?? '';
    form.aliases = m.aliases.map((a) => ({ alias: a.alias, language: a.language ?? null, source: a.source }));
  },
  { immediate: true },
);

function addAlias(): void {
  const val = newAlias.value.trim();
  if (!val) return;
  if (!form.aliases.some((a) => a.alias.toLowerCase() === val.toLowerCase())) {
    form.aliases.push({ alias: val, language: null, source: 'manual' });
  }
  newAlias.value = '';
}

function removeAlias(idx: number): void {
  form.aliases.splice(idx, 1);
}

async function handleSave(): Promise<void> {
  if (!props.media) return;
  if (!form.title.trim()) {
    error.value = 'Title is required.';
    return;
  }
  saving.value = true;
  error.value = '';
  const m = props.media;
  const yearNum = form.year === '' ? null : Number(form.year);
  const aliases = form.aliases.map((a) => ({
    alias: a.alias,
    language: a.language ?? null,
    source: a.source,
  }));

  try {
    await updateMediaItem(String(m.id), {
      title: form.title.trim(),
      year: yearNum !== null && Number.isFinite(yearNum) ? yearNum : null,
      status: form.status.trim() || null,
      overview: form.overview.trim() || null,
      aliases,
      ...(m.media_type === 'movie'
        ? {
            in_cinemas_date: form.in_cinemas_date.trim() || null,
            digital_release_date: form.digital_release_date.trim() || null,
            physical_release_date: form.physical_release_date.trim() || null,
          }
        : {
            series_type: form.series_type,
            episode_ordering: form.episode_ordering,
            network_name: form.network_name.trim() || null,
            broadcast_type: form.broadcast_type.trim() || null,
          }),
    });
    emit('saved');
    emit('close');
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save media metadata.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <SlideOverInspector
    :open="open"
    title="Edit Media Metadata"
    :subtitle="media?.title"
    mode="overlay"
    width-class="sm:w-[460px]"
    @close="emit('close')"
  >
    <form v-if="media" class="space-y-4" @submit.prevent="handleSave">
      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1 sm:col-span-2">
          <span class="micro-label">Title</span>
          <input v-model="form.title" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Year</span>
          <input v-model="form.year" type="number" class="field font-mono text-base sm:text-sm" />
        </label>
      </div>

      <label class="block space-y-1">
        <span class="micro-label">Status</span>
        <input v-model="form.status" type="text" class="field text-base sm:text-sm" />
      </label>

      <template v-if="media.media_type !== 'movie'">
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Series Type</span>
            <select v-model="form.series_type" class="field text-base sm:text-sm">
              <option value="standard">Standard</option>
              <option value="daily">Daily</option>
              <option value="anime">Anime</option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Episode Ordering</span>
            <select v-model="form.episode_ordering" class="field text-base sm:text-sm">
              <option value="tmdb_aired">TMDB Aired</option>
              <option value="tmdb_episode_group">TMDB Episode Group</option>
              <option value="absolute">Absolute</option>
              <option value="tvdb_aired">TVDB Aired</option>
            </select>
          </label>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Network</span>
            <input v-model="form.network_name" type="text" class="field text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Broadcast Type</span>
            <input v-model="form.broadcast_type" type="text" class="field text-base sm:text-sm" />
          </label>
        </div>
      </template>

      <template v-else>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">In Cinemas</span>
            <input v-model="form.in_cinemas_date" type="date" class="field font-mono text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Digital</span>
            <input v-model="form.digital_release_date" type="date" class="field font-mono text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Physical</span>
            <input v-model="form.physical_release_date" type="date" class="field font-mono text-base sm:text-sm" />
          </label>
        </div>
      </template>

      <label class="block space-y-1">
        <span class="micro-label">Overview</span>
        <textarea v-model="form.overview" rows="3" class="field text-base sm:text-sm" />
      </label>

      <!-- Aliases -->
      <div class="space-y-2">
        <span class="micro-label">Search Aliases</span>
        <div class="flex items-center gap-2">
          <input
            v-model="newAlias"
            type="text"
            class="field text-base sm:text-sm flex-1"
            placeholder="Add alternate release title…"
            @keydown.enter.prevent="addAlias"
          />
          <button type="button" class="btn" @click="addAlias">
            <Plus class="h-3.5 w-3.5" />
          </button>
        </div>
        <div v-if="form.aliases.length > 0" class="flex flex-wrap gap-1.5">
          <span
            v-for="(alias, i) in form.aliases"
            :key="`${alias.alias}-${i}`"
            class="inline-flex items-center gap-1 px-2 py-0.5 font-mono text-xs border border-border bg-bg rounded-chip"
          >
            <span>{{ alias.alias }}</span>
            <button
              type="button"
              class="text-subtle hover:text-err cursor-pointer"
              aria-label="Remove alias"
              @click="removeAlias(i)"
            >
              <X class="h-3 w-3" />
            </button>
          </span>
        </div>
      </div>

      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
    </form>

    <template #footer>
      <div class="flex items-center justify-end gap-2">
        <button type="button" class="btn" :disabled="saving" @click="emit('close')">
          Cancel
        </button>
        <button type="button" class="btn btn-primary" :disabled="saving" @click="handleSave">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>Save Changes</span>
        </button>
      </div>
    </template>
  </SlideOverInspector>
</template>

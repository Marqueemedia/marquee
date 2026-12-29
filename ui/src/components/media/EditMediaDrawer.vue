<script setup lang="ts">
/**
 * Slide-over drawer for editing local media item metadata overrides and locks.
 */
import { reactive, ref, watch } from 'vue';
import { Loader2, Plus, X } from 'lucide-vue-next';
import SlideOverInspector from '@/components/primitives/SlideOverInspector.vue';
import {
  updateMediaItem,
  type MediaAliasDto,
  type MediaItemDetailResponse,
} from '@/api/media';
import { ApiClientError } from '@/lib/api';
import { isSafeHttpUrl } from '@/lib/navigation';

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
const newGenre = ref('');

const form = reactive({
  media_type: 'movie' as 'movie' | 'series' | 'anime',
  title: '',
  year: '' as string | number,
  status: '',
  overview: '',
  runtime_mins: '' as string | number,
  content_rating: '',
  original_language: '',
  poster_url: '',
  backdrop_url: '',
  series_type: 'standard' as 'standard' | 'daily' | 'anime',
  episode_ordering: 'tmdb_aired' as 'tmdb_aired' | 'tmdb_episode_group' | 'absolute' | 'tvdb_aired',
  tmdb_episode_group_id: '',
  network_name: '',
  broadcast_type: '',
  in_cinemas_date: '',
  digital_release_date: '',
  physical_release_date: '',
  aliases: [] as MediaAliasDto[],
  genres: [] as string[],
});

const hydratedMediaId = ref<string | null>(null);

function hydrateForm(m: MediaItemDetailResponse): void {
  error.value = '';
  newAlias.value = '';
  newGenre.value = '';
  form.media_type = m.media_type;
  form.title = m.title;
  form.year = m.year ?? '';
  form.status = m.status ?? '';
  form.overview = m.overview ?? '';
  form.runtime_mins = m.runtime_mins ?? '';
  form.content_rating = m.content_rating ?? '';
  form.original_language = m.original_language ?? '';
  form.poster_url = m.poster_url ?? '';
  form.backdrop_url = m.backdrop_url ?? '';
  form.series_type = m.series_details?.series_type ?? 'standard';
  form.episode_ordering = m.series_details?.episode_ordering ?? 'tmdb_aired';
  form.tmdb_episode_group_id = m.series_details?.tmdb_episode_group_id ?? '';
  form.network_name = m.series_details?.network_name ?? '';
  form.broadcast_type = m.series_details?.broadcast_type ?? '';
  form.in_cinemas_date = m.movie_details?.in_cinemas_date ?? '';
  form.digital_release_date = m.movie_details?.digital_release_date ?? '';
  form.physical_release_date = m.movie_details?.physical_release_date ?? '';
  form.aliases = m.aliases.map((a) => ({ alias: a.alias, language: a.language ?? null, source: a.source }));
  form.genres = m.genres.map((g) => g.name);
  hydratedMediaId.value = String(m.id);
}

watch(
  () => [props.open, props.media?.id ? String(props.media.id) : null] as const,
  ([isOpen, mediaId], prev) => {
    const wasOpen = prev?.[0] ?? false;
    if (!isOpen) {
      hydratedMediaId.value = null;
      return;
    }
    if (!props.media || !mediaId) return;
    if (!wasOpen || hydratedMediaId.value !== mediaId) {
      hydrateForm(props.media);
    }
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

function addGenre(): void {
  const val = newGenre.value.trim();
  if (!val) return;
  if (!form.genres.some((g) => g.toLowerCase() === val.toLowerCase())) {
    form.genres.push(val);
  }
  newGenre.value = '';
}

function removeGenre(idx: number): void {
  form.genres.splice(idx, 1);
}

async function handleSave(): Promise<void> {
  if (!props.media) return;
  if (!form.title.trim()) {
    error.value = 'Title is required.';
    return;
  }
  const posterUrl = form.poster_url.trim();
  const backdropUrl = form.backdrop_url.trim();
  if (posterUrl && !isSafeHttpUrl(posterUrl)) {
    error.value = 'Poster URL must use http:// or https://.';
    return;
  }
  if (backdropUrl && !isSafeHttpUrl(backdropUrl)) {
    error.value = 'Backdrop URL must use http:// or https://.';
    return;
  }
  saving.value = true;
  error.value = '';
  const m = props.media;
  const yearNum = form.year === '' ? null : Number(form.year);
  const runtimeNum = form.runtime_mins === '' ? null : Number(form.runtime_mins);
  const aliases = form.aliases.map((a) => ({
    alias: a.alias,
    language: a.language ?? null,
    source: a.source,
  }));

  try {
    await updateMediaItem(String(m.id), {
      ...(m.media_type !== 'movie' && form.media_type !== m.media_type
        ? { media_type: form.media_type }
        : {}),
      title: form.title.trim(),
      year: yearNum !== null && Number.isFinite(yearNum) ? yearNum : null,
      status: form.status.trim() || null,
      overview: form.overview.trim() || null,
      runtime_mins: runtimeNum !== null && Number.isFinite(runtimeNum) ? runtimeNum : null,
      content_rating: form.content_rating.trim() || null,
      original_language: form.original_language.trim() || null,
      poster_url: form.poster_url.trim() || null,
      backdrop_url: form.backdrop_url.trim() || null,
      aliases,
      genres: form.genres,
      ...(m.media_type === 'movie'
        ? {
            in_cinemas_date: form.in_cinemas_date.trim() || null,
            digital_release_date: form.digital_release_date.trim() || null,
            physical_release_date: form.physical_release_date.trim() || null,
          }
        : {
            series_type: form.series_type,
            episode_ordering: form.episode_ordering,
            tmdb_episode_group_id: form.tmdb_episode_group_id.trim() || null,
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
    :busy="saving"
    width-class="sm:w-[460px]"
    @close="emit('close')"
  >
    <form v-if="media" id="edit-media-form" class="space-y-4" @submit.prevent="handleSave">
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

      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Status</span>
          <input v-model="form.status" type="text" class="field text-base sm:text-sm" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Runtime (min)</span>
          <input v-model="form.runtime_mins" type="number" min="0" class="field font-mono text-base sm:text-sm" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Content Rating</span>
          <input v-model="form.content_rating" type="text" class="field font-mono text-base sm:text-sm" placeholder="PG-13 / TV-MA" />
        </label>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Original Language</span>
          <input v-model="form.original_language" type="text" class="field font-mono text-base sm:text-sm" placeholder="en / ja" />
        </label>
        <label v-if="media.media_type !== 'movie'" class="block space-y-1">
          <span class="micro-label">Media Type</span>
          <select v-model="form.media_type" class="field text-base sm:text-sm">
            <option value="series">TV Series</option>
            <option value="anime">Anime</option>
          </select>
        </label>
      </div>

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

        <label v-if="form.episode_ordering === 'tmdb_episode_group' || form.tmdb_episode_group_id" class="block space-y-1">
          <span class="micro-label">TMDB Episode Group ID</span>
          <input v-model="form.tmdb_episode_group_id" type="text" class="field font-mono text-base sm:text-sm" placeholder="e.g. 5f1a…" />
        </label>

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

      <!-- Artwork URLs -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Poster URL</span>
          <input v-model="form.poster_url" type="url" class="field font-mono text-base sm:text-sm" placeholder="https://…" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Backdrop URL</span>
          <input v-model="form.backdrop_url" type="url" class="field font-mono text-base sm:text-sm" placeholder="https://…" />
        </label>
      </div>

      <!-- Genres -->
      <div class="space-y-2">
        <span class="micro-label">Genres</span>
        <div class="flex items-center gap-2">
          <input
            v-model="newGenre"
            type="text"
            aria-label="New genre"
            class="field text-base sm:text-sm flex-1"
            placeholder="Add genre…"
            @keydown.enter.prevent="addGenre"
          />
          <button type="button" class="btn" aria-label="Add genre" @click="addGenre">
            <Plus class="h-3.5 w-3.5" />
          </button>
        </div>
        <div v-if="form.genres.length > 0" class="flex flex-wrap gap-1.5">
          <span
            v-for="(genre, i) in form.genres"
            :key="`${genre}-${i}`"
            class="inline-flex items-center gap-1 px-2 py-0.5 font-mono text-xs border border-border bg-bg rounded-chip"
          >
            <span>{{ genre }}</span>
            <button
              type="button"
              class="text-subtle hover:text-err cursor-pointer"
              aria-label="Remove genre"
              @click="removeGenre(i)"
            >
              <X class="h-3 w-3" />
            </button>
          </span>
        </div>
      </div>

      <!-- Aliases -->
      <div class="space-y-2">
        <span class="micro-label">Search Aliases</span>
        <div class="flex items-center gap-2">
          <input
            v-model="newAlias"
            type="text"
            aria-label="New search alias"
            class="field text-base sm:text-sm flex-1"
            placeholder="Add alternate release title…"
            @keydown.enter.prevent="addAlias"
          />
          <button type="button" class="btn" aria-label="Add search alias" @click="addAlias">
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
        <button type="submit" form="edit-media-form" class="btn btn-primary" :disabled="saving">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>Save Changes</span>
        </button>
      </div>
    </template>
  </SlideOverInspector>
</template>

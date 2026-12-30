<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createVirtualLibrary,
  updateVirtualLibrary,
  type LibraryResponse,
  type VirtualLibraryResponse,
  type VirtualMediaType,
} from '@/api/libraries';
import type { GenreResponse } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import type { TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import { qualityProfileOptionLabel } from '@/lib/quality';

const RESOLUTION_CHIPS = ['2160p', '1080p', '720p', '480p'] as const;
const HDR_CHIPS = ['DV', 'DV HDR10', 'HDR10+', 'HDR10', 'HLG', 'SDR'] as const;
const MOVIE_RATING_CHIPS = ['G', 'PG', 'PG-13', 'R', 'NC-17'] as const;
const TV_RATING_CHIPS = ['TV-Y', 'TV-G', 'TV-PG', 'TV-14', 'TV-MA'] as const;
const CONTENT_RATING_CHIPS = [...MOVIE_RATING_CHIPS, ...TV_RATING_CHIPS] as const;

const STATUS_OPTIONS = [
  { value: 'released', label: 'Released', scope: 'movie' },
  { value: 'continuing', label: 'Continuing', scope: 'episodic' },
  { value: 'ended', label: 'Ended', scope: 'episodic' },
  { value: 'upcoming', label: 'Upcoming', scope: 'any' },
  { value: 'in_production', label: 'In Production', scope: 'any' },
] as const;

const props = defineProps<{
  open: boolean;
  editing: VirtualLibraryResponse | null;
  libraries: LibraryResponse[];
  profiles: QualityProfileResponse[];
  tags: TagResponse[];
  genres: GenreResponse[];
  canManage: boolean;
}>();

const emit = defineEmits<{
  close: [];
  saved: [name: string];
}>();

const saving = ref(false);
const modalError = ref('');

const form = reactive({
  name: '',
  media_type: 'any' as VirtualMediaType,
  enabled: true,
  library_ids: [] as string[],
  quality_profile_ids: [] as string[],
  tag_ids: [] as string[],
  genre_ids: [] as string[],
  resolutions: [] as string[],
  custom_resolutions: '',
  hdr_formats: [] as string[],
  custom_hdr_formats: '',
  content_ratings: [] as string[],
  custom_content_ratings: '',
  status: '',
  monitored: 'any' as 'any' | 'true' | 'false',
  has_file: 'any' as 'any' | 'true' | 'false',
  cutoff_met: 'any' as 'any' | 'true' | 'false',
  year_min: '',
  year_max: '',
  search: '',
});

const compatibleLibraries = computed(() =>
  form.media_type === 'any'
    ? props.libraries
    : props.libraries.filter(
        (l) => l.media_type === form.media_type || form.library_ids.includes(String(l.id)),
      ),
);

const compatibleProfiles = computed(() =>
  form.media_type === 'any'
    ? props.profiles
    : props.profiles.filter(
        (p) =>
          p.media_type === 'any' ||
          p.media_type === form.media_type ||
          form.quality_profile_ids.includes(String(p.id)),
      ),
);

const compatibleRatingChips = computed<readonly string[]>(() => {
  if (form.media_type === 'movie') return MOVIE_RATING_CHIPS;
  if (form.media_type === 'series' || form.media_type === 'anime') return TV_RATING_CHIPS;
  return CONTENT_RATING_CHIPS;
});

const compatibleStatusOptions = computed(() => {
  if (form.media_type === 'movie') {
    return STATUS_OPTIONS.filter(
      (o) => o.scope === 'movie' || o.scope === 'any' || o.value === form.status,
    );
  }
  if (form.media_type === 'series' || form.media_type === 'anime') {
    return STATUS_OPTIONS.filter(
      (o) => o.scope === 'episodic' || o.scope === 'any' || o.value === form.status,
    );
  }
  return STATUS_OPTIONS;
});

let hydrating = false;

watch(
  () => form.media_type,
  () => {
    if (hydrating) return;
    const strictLibs =
      form.media_type === 'any'
        ? props.libraries
        : props.libraries.filter((l) => l.media_type === form.media_type);
    const validLibIds = new Set(strictLibs.map((l) => String(l.id)));
    form.library_ids = form.library_ids.filter((id) => validLibIds.has(id));

    const strictProfiles =
      form.media_type === 'any'
        ? props.profiles
        : props.profiles.filter((p) => p.media_type === 'any' || p.media_type === form.media_type);
    const validProfileIds = new Set(strictProfiles.map((p) => String(p.id)));
    form.quality_profile_ids = form.quality_profile_ids.filter((id) => validProfileIds.has(id));

    const validRatings = new Set(compatibleRatingChips.value);
    form.content_ratings = form.content_ratings.filter((r) => validRatings.has(r));

    const strictStatuses =
      form.media_type === 'movie'
        ? STATUS_OPTIONS.filter((o) => o.scope === 'movie' || o.scope === 'any')
        : form.media_type === 'series' || form.media_type === 'anime'
          ? STATUS_OPTIONS.filter((o) => o.scope === 'episodic' || o.scope === 'any')
          : STATUS_OPTIONS;
    if (form.status && !strictStatuses.some((s) => s.value === form.status)) {
      form.status = '';
    }
  },
  { flush: 'sync' },
);

function toggleStr(list: string[], val: string): void {
  const idx = list.indexOf(val);
  if (idx >= 0) list.splice(idx, 1);
  else list.push(val);
}

function triToBool(v: 'any' | 'true' | 'false'): boolean | null {
  return v === 'true' ? true : v === 'false' ? false : null;
}

function boolToTri(v: boolean | null | undefined): 'any' | 'true' | 'false' {
  return v === true ? 'true' : v === false ? 'false' : 'any';
}

function hydrate(v: VirtualLibraryResponse | null): void {
  hydrating = true;
  try {
    modalError.value = '';
    if (!v) {
      form.name = '';
      form.media_type = 'any';
      form.enabled = true;
      form.library_ids = [];
      form.quality_profile_ids = [];
      form.tag_ids = [];
      form.genre_ids = [];
      form.resolutions = [];
      form.custom_resolutions = '';
      form.hdr_formats = [];
      form.custom_hdr_formats = '';
      form.content_ratings = [];
      form.custom_content_ratings = '';
      form.status = '';
      form.monitored = 'any';
      form.has_file = 'any';
      form.cutoff_met = 'any';
      form.year_min = '';
      form.year_max = '';
      form.search = '';
      return;
    }

    form.name = v.name;
    form.media_type = v.media_type;
    form.enabled = v.enabled;
    const r = v.rules ?? {};
    form.library_ids = (r.library_ids ?? []).map(String);
    form.quality_profile_ids = (r.quality_profile_ids ?? []).map(String);
    form.tag_ids = (r.tag_ids ?? []).map(String);
    form.genre_ids = (r.genre_ids ?? []).map(String);

    const knownRes = new Set<string>(RESOLUTION_CHIPS);
    const resAll = r.resolutions ?? [];
    form.resolutions = resAll.filter((x) => knownRes.has(x));
    form.custom_resolutions = resAll.filter((x) => !knownRes.has(x)).join(', ');

    const knownHdr = new Set<string>(HDR_CHIPS);
    const hdrAll = r.hdr_formats ?? [];
    form.hdr_formats = hdrAll.filter((x) => knownHdr.has(x));
    form.custom_hdr_formats = hdrAll.filter((x) => !knownHdr.has(x)).join(', ');

    const knownRatings = new Set<string>(compatibleRatingChips.value);
    const ratingAll = r.content_ratings ?? [];
    form.content_ratings = ratingAll.filter((x) => knownRatings.has(x));
    form.custom_content_ratings = ratingAll.filter((x) => !knownRatings.has(x)).join(', ');

    form.status = r.status ?? '';
    form.monitored = boolToTri(r.monitored);
    form.has_file = boolToTri(r.has_file);
    form.cutoff_met = boolToTri(r.cutoff_met);
    form.year_min = r.year_min != null ? String(r.year_min) : '';
    form.year_max = r.year_max != null ? String(r.year_max) : '';
    form.search = r.search ?? '';
  } finally {
    hydrating = false;
  }
}

watch(
  () => [props.open, props.editing] as const,
  ([isOpen, target]) => {
    if (isOpen) hydrate(target);
  },
  { immediate: true },
);

async function save(): Promise<void> {
  if (!props.canManage) return;
  if (!form.name.trim()) {
    modalError.value = 'Virtual library name is required.';
    return;
  }
  saving.value = true;
  modalError.value = '';
  try {
    const split = (s: string) => s.split(',').map((x) => x.trim()).filter(Boolean);
    const parseYear = (s: string | number | null | undefined) => {
      const trimmed = String(s ?? '').trim();
      if (!trimmed) return null;
      const n = Number.parseInt(trimmed, 10);
      return Number.isFinite(n) && n > 1800 ? n : null;
    };
    const body = {
      name: form.name.trim(),
      media_type: form.media_type,
      enabled: form.enabled,
      rules: {
        library_ids: [...form.library_ids],
        quality_profile_ids: [...form.quality_profile_ids],
        tag_ids: [...form.tag_ids],
        genre_ids: [...form.genre_ids],
        resolutions: Array.from(new Set([...form.resolutions, ...split(form.custom_resolutions)])),
        hdr_formats: Array.from(new Set([...form.hdr_formats, ...split(form.custom_hdr_formats)])),
        content_ratings: Array.from(
          new Set([...form.content_ratings, ...split(form.custom_content_ratings)]),
        ),
        status: form.status.trim() || null,
        monitored: triToBool(form.monitored),
        has_file: triToBool(form.has_file),
        cutoff_met: triToBool(form.cutoff_met),
        year_min: parseYear(form.year_min),
        year_max: parseYear(form.year_max),
        search: form.search.trim() || null,
      },
    };
    if (props.editing) await updateVirtualLibrary(String(props.editing.id), body);
    else await createVirtualLibrary(body);
    emit('saved', body.name);
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to save virtual library.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editing ? 'Edit Virtual Library' : 'Add Virtual Library'"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="vlib-form" class="space-y-4" @submit.prevent="save">
      <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input v-model="form.name" type="text" placeholder="e.g. 4K Dolby Vision" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Media Type</span>
          <select v-model="form.media_type" class="field text-base sm:text-sm">
            <option value="any">Any (Movies, TV &amp; Anime)</option>
            <option value="movie">Movies</option>
            <option value="series">TV Series</option>
            <option value="anime">Anime</option>
          </select>
        </label>
      </div>

      <div v-if="compatibleLibraries.length" class="space-y-1.5">
        <span class="micro-label block">Source Libraries (empty = all)</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="lib in compatibleLibraries"
            :key="String(lib.id)"
            type="button"
            class="px-2.5 py-1 rounded-ui border text-xs cursor-pointer"
            :class="form.library_ids.includes(String(lib.id)) ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted hover:text-fg'"
            @click="toggleStr(form.library_ids, String(lib.id))"
          >
            {{ lib.name }}
          </button>
        </div>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div class="space-y-1.5">
          <span class="micro-label block">Resolutions</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="res in RESOLUTION_CHIPS"
              :key="res"
              type="button"
              class="px-2 py-1 rounded-ui border font-mono text-[11px] cursor-pointer"
              :class="form.resolutions.includes(res) ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted'"
              @click="toggleStr(form.resolutions, res)"
            >
              {{ res }}
            </button>
          </div>
          <input v-model="form.custom_resolutions" aria-label="Custom resolutions" type="text" placeholder="Extra (comma-separated)" class="field font-mono text-base sm:text-xs" />
        </div>

        <div class="space-y-1.5">
          <span class="micro-label block">HDR Formats</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="hdr in HDR_CHIPS"
              :key="hdr"
              type="button"
              class="px-2 py-1 rounded-ui border font-mono text-[11px] cursor-pointer"
              :class="form.hdr_formats.includes(hdr) ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted'"
              @click="toggleStr(form.hdr_formats, hdr)"
            >
              {{ hdr }}
            </button>
          </div>
          <input v-model="form.custom_hdr_formats" aria-label="Custom HDR formats" type="text" placeholder="Extra (comma-separated)" class="field font-mono text-base sm:text-xs" />
        </div>
      </div>

      <div class="space-y-1.5">
        <span class="micro-label block">Content Ratings</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="rating in compatibleRatingChips"
            :key="rating"
            type="button"
            class="px-2 py-1 rounded-ui border font-mono text-[11px] cursor-pointer"
            :class="form.content_ratings.includes(rating) ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted'"
            @click="toggleStr(form.content_ratings, rating)"
          >
            {{ rating }}
          </button>
        </div>
        <input v-model="form.custom_content_ratings" aria-label="Custom content ratings" type="text" placeholder="Extra ratings (comma-separated, e.g. U, 12A)" class="field font-mono text-base sm:text-xs" />
      </div>

      <div v-if="compatibleProfiles.length" class="space-y-1.5">
        <span class="micro-label block">Quality Profiles</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="p in compatibleProfiles"
            :key="String(p.id)"
            type="button"
            class="px-2.5 py-1 rounded-ui border text-xs cursor-pointer"
            :class="form.quality_profile_ids.includes(String(p.id)) ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted hover:text-fg'"
            @click="toggleStr(form.quality_profile_ids, String(p.id))"
          >
            {{ qualityProfileOptionLabel(p) }}
          </button>
        </div>
      </div>

      <div v-if="tags.length" class="space-y-1.5">
        <span class="micro-label block">Tags</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="t in tags"
            :key="String(t.id)"
            type="button"
            class="px-2.5 py-1 rounded-ui border font-mono text-[11px] cursor-pointer"
            :class="form.tag_ids.includes(String(t.id)) ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted hover:text-fg'"
            @click="toggleStr(form.tag_ids, String(t.id))"
          >
            #{{ t.name }}
          </button>
        </div>
      </div>

      <div v-if="genres.length" class="space-y-1.5">
        <span class="micro-label block">Genres</span>
        <div class="flex flex-wrap gap-1.5 max-h-28 overflow-y-auto">
          <button
            v-for="g in genres"
            :key="String(g.id)"
            type="button"
            class="px-2 py-0.5 rounded-ui border text-xs cursor-pointer"
            :class="form.genre_ids.includes(String(g.id)) ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted hover:text-fg'"
            @click="toggleStr(form.genre_ids, String(g.id))"
          >
            {{ g.name }}
          </button>
        </div>
      </div>

      <div class="grid grid-cols-2 sm:grid-cols-4 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Status</span>
          <select v-model="form.status" class="field text-base sm:text-xs">
            <option value="">Any</option>
            <option v-for="opt in compatibleStatusOptions" :key="opt.value" :value="opt.value">
              {{ opt.label }}
            </option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Monitored</span>
          <select v-model="form.monitored" class="field text-base sm:text-xs">
            <option value="any">Any</option>
            <option value="true">Monitored Only</option>
            <option value="false">Unmonitored Only</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">File Presence</span>
          <select v-model="form.has_file" class="field text-base sm:text-xs">
            <option value="any">Any</option>
            <option value="true">Has File</option>
            <option value="false">Missing File</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Quality Cutoff</span>
          <select v-model="form.cutoff_met" class="field text-base sm:text-xs">
            <option value="any">Any</option>
            <option value="true">Cutoff Met</option>
            <option value="false">Below Cutoff</option>
          </select>
        </label>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Year Min</span>
          <input v-model="form.year_min" type="number" min="1900" max="2100" placeholder="e.g. 2020" class="field font-mono text-base sm:text-xs" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Year Max</span>
          <input v-model="form.year_max" type="number" min="1900" max="2100" placeholder="e.g. 2026" class="field font-mono text-base sm:text-xs" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Title Contains</span>
          <input v-model="form.search" type="text" placeholder="Optional keyword" class="field text-base sm:text-xs" />
        </label>
      </div>

      <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
        <input v-model="form.enabled" type="checkbox" class="accent-[var(--accent)]" />
        <span>Enabled (show in sidebar)</span>
      </label>
    </form>
    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
      <button type="submit" form="vlib-form" class="btn btn-primary" :disabled="saving">Save</button>
    </template>
  </ArchitecturalModal>
</template>

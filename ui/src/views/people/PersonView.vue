<script setup lang="ts">
/**
 * Person biography and filmography view (`/person/:tmdbId`).
 *
 * Uses `useAuthStore` to cross-reference a person's TMDB cast/crew credits against local
 * libraries and open `AddMediaModal` for missing titles.
 * Route requires `library.view` or `requests.create`; adding titles requires `library.manage`.
 */
import { computed, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import {
  AlertCircle,
  ArrowLeft,
  Calendar,
  ExternalLink,
  Loader2,
  MapPin,
  Search,
} from 'lucide-vue-next';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import CommandBar from '@/components/primitives/CommandBar.vue';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import type { CommandMetric, LifecycleTone, ObiVersionChip } from '@/components/primitives/types';
import type { MediaLookupResult } from '@/api/media';
import {
  getPersonDetail,
  type PersonCreditItemResponse,
  type PersonDetailResponse,
} from '@/api/people';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

const props = defineProps<{
  tmdbId: string;
}>();

const router = useRouter();
const auth = useAuthStore();
const canManage = computed(() => auth.hasPermission('library.manage') && auth.canWrite);

const loading = ref(true);
const error = ref('');
const person = ref<PersonDetailResponse | null>(null);
const bioExpanded = ref(false);

type OwnershipFilter = 'all' | 'in_library' | 'missing';
type MediaFilter = 'all' | 'movie' | 'series';
type SortMode = 'year_desc' | 'year_asc' | 'popularity' | 'title';

const ownershipFilter = ref<OwnershipFilter>('all');
const mediaFilter = ref<MediaFilter>('all');
const roleFilter = ref<string>('all');
const searchQuery = ref('');
const sortMode = ref<SortMode>('year_desc');

const addModalOpen = ref(false);
const addSeed = ref<{
  mediaType?: 'movie' | 'series' | 'anime';
  query?: string;
  tmdbId?: number;
  selection?: MediaLookupResult;
}>({});

let loadSeq = 0;

async function loadPerson(): Promise<void> {
  const seq = ++loadSeq;
  const parsed = Number(props.tmdbId);
  if (!Number.isFinite(parsed) || parsed <= 0) {
    loading.value = false;
    person.value = null;
    error.value = 'Invalid person ID.';
    return;
  }
  loading.value = true;
  error.value = '';
  try {
    const res = await getPersonDetail(parsed);
    if (seq !== loadSeq) return;
    person.value = res;
  } catch (err) {
    if (seq !== loadSeq) return;
    person.value = null;
    error.value = errorMessage(err, 'Unable to load person filmography.');
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

watch(
  () => props.tmdbId,
  () => {
    bioExpanded.value = false;
    ownershipFilter.value = 'all';
    mediaFilter.value = 'all';
    roleFilter.value = 'all';
    searchQuery.value = '';
    void loadPerson();
  },
  { immediate: true },
);

function roleBucket(c: PersonCreditItemResponse): string {
  if (c.credit_type === 'cast') return 'Acting';
  const dept = (c.department ?? '').trim();
  const job = (c.job ?? '').toLowerCase();
  if (job.includes('director') && !job.includes('photography')) return 'Directing';
  if (dept === 'Directing' || dept === 'Writing' || dept === 'Sound' || dept === 'Camera' || dept === 'Production') {
    return dept;
  }
  return 'Crew';
}

const availableRoles = computed<string[]>(() => {
  if (!person.value) return [];
  const counts = new Map<string, number>();
  for (const c of person.value.credits) {
    const b = roleBucket(c);
    counts.set(b, (counts.get(b) ?? 0) + 1);
  }
  const order = ['Acting', 'Directing', 'Writing', 'Sound', 'Camera', 'Production', 'Crew'];
  return order.filter((r) => (counts.get(r) ?? 0) > 0);
});

interface MergedFilmographyItem {
  key: string;
  credit: PersonCreditItemResponse;
  roleLine: string | null;
}

const filteredCredits = computed<MergedFilmographyItem[]>(() => {
  if (!person.value) return [];
  const q = searchQuery.value.trim().toLowerCase();

  const matching = person.value.credits.filter((c) => {
    if (ownershipFilter.value === 'in_library' && !c.in_library) return false;
    if (ownershipFilter.value === 'missing' && c.in_library) return false;
    if (mediaFilter.value === 'movie' && c.media_type !== 'movie') return false;
    if (mediaFilter.value === 'series' && c.media_type === 'movie') return false;
    if (roleFilter.value !== 'all' && roleBucket(c) !== roleFilter.value) return false;
    if (q) {
      const inTitle = c.title.toLowerCase().includes(q);
      const inChar = (c.character_name ?? '').toLowerCase().includes(q);
      const inJob = (c.job ?? '').toLowerCase().includes(q);
      if (!inTitle && !inChar && !inJob) return false;
    }
    return true;
  });

  // Deduplicate titles where the person is both cast & crew (combine role captions)
  const byTitle = new Map<string, { credit: PersonCreditItemResponse; roles: string[] }>();
  for (const c of matching) {
    const k = `${c.media_type === 'movie' ? 'movie' : 'series'}:${c.tmdb_id || c.media_item_id || c.title}`;
    const roleText =
      c.credit_type === 'cast'
        ? c.character_name
          ? `as ${c.character_name}`
          : 'Actor'
        : c.job || c.department || 'Crew';
    const existing = byTitle.get(k);
    if (existing) {
      if (roleText && !existing.roles.includes(roleText)) {
        existing.roles.push(roleText);
      }
    } else {
      byTitle.set(k, { credit: c, roles: roleText ? [roleText] : [] });
    }
  }

  const list: MergedFilmographyItem[] = Array.from(byTitle.entries()).map(([key, v]) => ({
    key,
    credit: v.credit,
    roleLine: v.roles.length > 0 ? v.roles.join(' · ') : null,
  }));

  list.sort((a, b) => {
    if (sortMode.value === 'year_desc') {
      return (b.credit.year ?? -1) - (a.credit.year ?? -1) || b.credit.popularity - a.credit.popularity;
    }
    if (sortMode.value === 'year_asc') {
      return (a.credit.year ?? 9999) - (b.credit.year ?? 9999) || a.credit.title.localeCompare(b.credit.title);
    }
    if (sortMode.value === 'popularity') {
      return b.credit.popularity - a.credit.popularity || (b.credit.year ?? -1) - (a.credit.year ?? -1);
    }
    return a.credit.title.localeCompare(b.credit.title);
  });

  return list;
});

const missingCount = computed(() =>
  person.value ? Math.max(0, person.value.total_credits_count - person.value.in_library_count) : 0,
);

const commandMetrics = computed<CommandMetric[]>(() => {
  if (!person.value) return [];
  const m: CommandMetric[] = [{ label: `${filteredCredits.value.length} shown` }];
  if (person.value.in_library_count > 0) {
    m.push({ label: `${person.value.in_library_count} in library`, tone: 'ok' });
  }
  return m;
});

function creditTone(c: PersonCreditItemResponse): LifecycleTone {
  if (!c.in_library) return 'accent';
  if (c.monitored === false) return 'muted';
  if (c.cutoff_met) return 'ok';
  if (c.has_file) return 'warn';
  return 'err';
}

function creditVersions(c: PersonCreditItemResponse): ObiVersionChip[] {
  if (!c.in_library) {
    return [{ label: canManage.value ? '+ Add' : 'TMDB', status: 'accent' }];
  }
  const res = [c.best_resolution, c.best_hdr].filter(Boolean).join(' ');
  if (res) {
    return [{ label: res, status: c.cutoff_met ? 'ok' : 'warn' }];
  }
  if (c.monitored === false) {
    return [{ label: 'Unmonitored', status: 'muted' }];
  }
  if (c.has_file) {
    return [{ label: 'In Library', status: 'ok' }];
  }
  return [{ label: 'Wanted', status: 'err' }];
}

function handleCardSelect(c: PersonCreditItemResponse): void {
  if (c.in_library && c.media_item_id) {
    void router.push(`/media/${c.media_item_id}`);
    return;
  }
  if (!canManage.value || !c.tmdb_id) return;
  const mediaType: 'movie' | 'series' = c.media_type === 'movie' ? 'movie' : 'series';
  addSeed.value = {
    mediaType,
    query: c.title,
    tmdbId: c.tmdb_id,
    selection: {
      media_type: mediaType,
      title: c.title,
      year: c.year ?? null,
      overview: c.overview ?? null,
      poster_url: c.poster_url ?? null,
      tmdb_id: c.tmdb_id,
      tvdb_id: null,
      imdb_id: null,
      local_media_item_id: null,
    },
  };
  addModalOpen.value = true;
}

function goBack(): void {
  if (window.history.length > 1) {
    router.back();
  } else {
    void router.push('/search');
  }
}

function personInitials(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return '?';
  if (parts.length === 1) return parts[0]!.slice(0, 2).toUpperCase();
  return `${parts[0]![0] ?? ''}${parts[parts.length - 1]![0] ?? ''}`.toUpperCase();
}
</script>

<template>
  <div class="space-y-5 min-w-0">
    <!-- Loading -->
    <div
      v-if="loading"
      class="border border-border bg-card rounded-ui py-16 flex flex-col items-center justify-center gap-2 text-muted"
    >
      <Loader2 class="h-6 w-6 animate-spin text-accent" />
      <span class="font-mono text-xs">Loading filmography…</span>
    </div>

    <!-- Error -->
    <div
      v-else-if="error"
      class="border border-err/40 bg-err-soft text-err rounded-ui p-4 flex items-center justify-between gap-3"
      role="alert"
    >
      <div class="flex items-center gap-2 text-sm">
        <AlertCircle class="h-4 w-4 shrink-0" />
        <span>{{ error }}</span>
      </div>
      <button type="button" class="btn btn-sm" @click="loadPerson">Retry</button>
    </div>

    <!-- Loaded Person -->
    <template v-else-if="person">
      <!-- Person Hero Card -->
      <section class="border border-border bg-card rounded-ui p-4 sm:p-5 space-y-4">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <button
            type="button"
            class="inline-flex items-center gap-1.5 text-xs font-mono text-muted hover:text-fg transition-colors cursor-pointer"
            @click="goBack"
          >
            <ArrowLeft class="h-3.5 w-3.5" aria-hidden="true" />
            <span>Back</span>
          </button>

          <div class="flex flex-wrap items-center gap-1.5">
            <a
              :href="`https://www.themoviedb.org/person/${person.tmdb_id}`"
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex items-center gap-1 px-2 py-0.5 font-mono text-[11px] border border-border bg-bg text-fg hover:border-border-strong rounded-chip transition-colors"
            >
              <span>TMDB #{{ person.tmdb_id }}</span>
              <ExternalLink class="h-3 w-3 text-subtle" />
            </a>
            <a
              v-if="person.imdb_id"
              :href="`https://www.imdb.com/name/${encodeURIComponent(person.imdb_id)}`"
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex items-center gap-1 px-2 py-0.5 font-mono text-[11px] border border-border bg-bg text-fg hover:border-border-strong rounded-chip transition-colors"
            >
              <span>IMDb {{ person.imdb_id }}</span>
              <ExternalLink class="h-3 w-3 text-subtle" />
            </a>
          </div>
        </div>

        <div class="flex flex-col sm:flex-row gap-4 sm:gap-5 items-start min-w-0">
          <!-- Portrait Plate -->
          <div class="w-[120px] sm:w-[144px] shrink-0 overflow-hidden border border-border bg-obi rounded-ui">
            <div class="aspect-[2/3] w-full flex items-center justify-center">
              <img
                v-if="person.profile_url"
                :src="person.profile_url"
                :alt="person.name"
                decoding="async"
                fetchpriority="high"
                referrerpolicy="no-referrer"
                class="h-full w-full object-cover object-top"
              />
              <span
                v-else
                class="font-mono text-2xl font-semibold text-subtle select-none"
                aria-hidden="true"
              >
                {{ personInitials(person.name) }}
              </span>
            </div>
          </div>

          <!-- Bio & Stats -->
          <div class="min-w-0 flex-1 space-y-2.5">
            <div class="flex flex-wrap items-center gap-2">
              <span
                v-if="person.known_for_department"
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase tracking-wider border border-border bg-obi text-muted rounded-chip"
              >
                {{ person.known_for_department }}
              </span>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase tracking-wider border rounded-chip"
                :class="
                  person.in_library_count > 0
                    ? 'border-ok/40 bg-ok-soft text-ok'
                    : 'border-border bg-bg text-muted'
                "
              >
                {{ person.in_library_count }} in library
              </span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase tracking-wider border border-border bg-bg text-muted rounded-chip">
                {{ person.total_credits_count }} credits
              </span>
            </div>

            <h1 class="text-xl sm:text-2xl font-semibold tracking-tight text-fg break-words">
              {{ person.name }}
            </h1>

            <div
              v-if="person.birthday || person.place_of_birth"
              class="font-mono text-xs text-muted flex flex-wrap items-center gap-x-3 gap-y-1"
            >
              <span v-if="person.birthday" class="inline-flex items-center gap-1 tabular-nums">
                <Calendar class="h-3 w-3 text-subtle" aria-hidden="true" />
                <span>
                  {{ person.birthday }}<template v-if="person.deathday"> – {{ person.deathday }}</template>
                </span>
              </span>
              <span v-if="person.place_of_birth" class="inline-flex items-center gap-1">
                <MapPin class="h-3 w-3 text-subtle" aria-hidden="true" />
                <span>{{ person.place_of_birth }}</span>
              </span>
            </div>

            <div v-if="person.biography" class="space-y-1 max-w-[72ch]">
              <p
                class="text-sm text-muted leading-relaxed whitespace-pre-line break-words"
                :class="bioExpanded ? '' : 'line-clamp-4'"
              >
                {{ person.biography }}
              </p>
              <button
                v-if="person.biography.length > 260"
                type="button"
                class="font-mono text-[11px] text-accent hover:underline cursor-pointer"
                @click="bioExpanded = !bioExpanded"
              >
                {{ bioExpanded ? 'Show less' : 'Read full biography' }}
              </button>
            </div>
          </div>
        </div>
      </section>

      <!-- Filmography Filter Command Bar -->
      <CommandBar :metrics="commandMetrics">
        <template #filters>
          <div class="flex flex-wrap items-center gap-1">
            <button
              v-for="tab in [
                { id: 'all', label: `All (${person.total_credits_count})` },
                { id: 'in_library', label: `In Library (${person.in_library_count})` },
                { id: 'missing', label: `Not in Library (${missingCount})` },
              ] as const"
              :key="tab.id"
              type="button"
              class="h-8 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
              :class="
                ownershipFilter === tab.id
                  ? 'border-accent bg-accent text-accent-fg'
                  : 'border-border bg-card text-muted hover:text-fg hover:bg-obi'
              "
              @click="ownershipFilter = tab.id"
            >
              {{ tab.label }}
            </button>
          </div>
        </template>

        <template #actions>
          <div class="relative w-full sm:w-44">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted" />
            <input
              v-model="searchQuery"
              type="search"
              aria-label="Filter filmography"
              placeholder="Filter credits…"
              class="h-10 sm:h-8 w-full border border-border bg-card pl-8 pr-2.5 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
            />
          </div>

          <select
            v-model="mediaFilter"
            aria-label="Media type filter"
            class="h-10 sm:h-8 min-w-0 max-w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui"
          >
            <option value="all">All Media</option>
            <option value="movie">Movies</option>
            <option value="series">Series</option>
          </select>

          <select
            v-if="availableRoles.length > 1"
            v-model="roleFilter"
            aria-label="Role filter"
            class="h-10 sm:h-8 min-w-0 max-w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui"
          >
            <option value="all">All Roles</option>
            <option v-for="r in availableRoles" :key="r" :value="r">
              {{ r }}
            </option>
          </select>

          <select
            v-model="sortMode"
            aria-label="Sort credits"
            class="h-10 sm:h-8 min-w-0 max-w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui"
          >
            <option value="year_desc">Newest First</option>
            <option value="year_asc">Oldest First</option>
            <option value="popularity">Most Popular</option>
            <option value="title">Title A–Z</option>
          </select>
        </template>
      </CommandBar>

      <!-- Filmography Grid -->
      <div
        v-if="filteredCredits.length === 0"
        class="border border-border bg-card rounded-ui py-10 px-4 text-center text-xs text-muted font-mono"
      >
        No matching titles for the selected filters.
      </div>

      <div
        v-else
        class="grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6 gap-3"
      >
        <div v-for="entry in filteredCredits" :key="entry.key" class="flex flex-col gap-1 min-w-0">
          <ObiPosterPlate
            :title="entry.credit.title"
            :year="entry.credit.year"
            :poster-url="entry.credit.poster_url"
            :media-type="entry.credit.media_type"
            :status="creditTone(entry.credit)"
            :versions="creditVersions(entry.credit)"
            :monitored="entry.credit.monitored ?? true"
            @select="handleCardSelect(entry.credit)"
          />
          <p
            v-if="entry.roleLine"
            class="px-0.5 font-mono text-[10px] text-muted truncate"
            :title="entry.roleLine"
          >
            {{ entry.roleLine }}
          </p>
        </div>
      </div>

      <AddMediaModal
        :open="addModalOpen"
        :media-type="addSeed.mediaType ?? null"
        :initial-query="addSeed.query ?? null"
        :initial-tmdb-id="addSeed.tmdbId ?? null"
        :initial-selection="addSeed.selection ?? null"
        @close="addModalOpen = false"
        @added="() => { addModalOpen = false; void loadPerson(); }"
      />
    </template>
  </div>
</template>

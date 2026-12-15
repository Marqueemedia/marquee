<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import { Film, Loader2, Plus, Search, Tv, User } from 'lucide-vue-next';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import type { ObiVersionChip } from '@/components/primitives/types';
import { browseLibrary, type BrowseTargetCardResponse } from '@/api/libraries';
import { lookupMedia, type MediaLookupResult } from '@/api/media';
import { searchPeople, type PersonSearchResultResponse } from '@/api/people';
import { browseCardTone } from '@/api/search';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();

const queryInput = ref(typeof route.query.q === 'string' ? route.query.q : '');
const loading = ref(false);
const libraryError = ref<string | null>(null);
const peopleError = ref<string | null>(null);
const discoverError = ref<string | null>(null);
const libraryHits = ref<BrowseTargetCardResponse[]>([]);
const peopleHits = ref<PersonSearchResultResponse[]>([]);
const discoverHits = ref<MediaLookupResult[]>([]);
const searchedTerm = ref('');
let searchSeq = 0;

const addOpen = ref(false);
const addTarget = ref<{ mediaType: 'movie' | 'series' | 'anime'; tmdbId: number | null; title: string } | null>(null);

const canManage = computed(() => auth.hasPermission('library.manage') && auth.canWrite);

function cardTone(card: BrowseTargetCardResponse) {
  return browseCardTone(card);
}

function cardChips(card: BrowseTargetCardResponse): ObiVersionChip[] {
  const chips: ObiVersionChip[] = [];
  if (card.best_resolution) {
    chips.push({
      label: card.best_hdr ? `${card.best_resolution} ${card.best_hdr}` : card.best_resolution,
      status: card.cutoff_met ? 'ok' : 'warn',
    });
  } else if (card.monitored) {
    chips.push({ label: 'Wanted', status: 'err' });
  }
  return chips;
}

async function executeSearch(term: string): Promise<void> {
  const seq = ++searchSeq;
  const clean = term.trim();
  searchedTerm.value = clean;
  libraryError.value = null;
  peopleError.value = null;
  discoverError.value = null;
  if (!clean) {
    libraryHits.value = [];
    peopleHits.value = [];
    discoverHits.value = [];
    loading.value = false;
    return;
  }
  loading.value = true;
  try {
    const [browseRes, peopleRes, movieRes, seriesRes] = await Promise.allSettled([
      browseLibrary({ search: clean, page: 1, page_size: 48 }),
      searchPeople({ q: clean, limit: 12 }),
      lookupMedia({ term: clean, media_type: 'movie' }),
      lookupMedia({ term: clean, media_type: 'series' }),
    ]);
    if (seq !== searchSeq) return;

    if (browseRes.status === 'fulfilled') {
      libraryHits.value = browseRes.value.items;
    } else {
      libraryHits.value = [];
      libraryError.value = errorMessage(browseRes.reason, 'Failed to search your libraries.');
    }

    if (peopleRes.status === 'fulfilled') {
      peopleHits.value = peopleRes.value;
    } else {
      peopleHits.value = [];
      peopleError.value = errorMessage(peopleRes.reason, 'Failed to search people.');
    }

    const combined: MediaLookupResult[] = [];
    const seen = new Set<string>();
    const rawDiscover = [
      ...(movieRes.status === 'fulfilled' ? movieRes.value : []),
      ...(seriesRes.status === 'fulfilled' ? seriesRes.value : []),
    ];
    if (movieRes.status === 'rejected' && seriesRes.status === 'rejected') {
      discoverError.value = errorMessage(movieRes.reason, 'Failed to query TMDB discovery.');
    }
    for (const item of rawDiscover) {
      if (item.local_media_item_id) continue;
      const key = `${item.media_type}:${item.tmdb_id ?? item.title}`;
      if (seen.has(key)) continue;
      seen.add(key);
      combined.push(item);
    }
    discoverHits.value = combined;
  } finally {
    if (seq === searchSeq) {
      loading.value = false;
    }
  }
}

function submitSearch(): void {
  const clean = queryInput.value.trim();
  if (clean === searchedTerm.value) {
    void executeSearch(clean);
    return;
  }
  void router.replace({ path: '/search', query: clean ? { q: clean } : {} });
}

function openAdd(hit: MediaLookupResult): void {
  addTarget.value = {
    mediaType: hit.media_type,
    tmdbId: hit.tmdb_id ?? null,
    title: hit.title,
  };
  addOpen.value = true;
}

function handleAdded(mediaItemId: string): void {
  void router.push(`/media/${mediaItemId}`);
}

watch(
  () => route.query.q,
  (q) => {
    const str = typeof q === 'string' ? q : '';
    queryInput.value = str;
    void executeSearch(str);
  },
  { immediate: true },
);
</script>

<template>
  <div class="mx-auto max-w-7xl space-y-6">
    <!-- Command Search Bar -->
    <form class="flex flex-col gap-2 sm:flex-row" @submit.prevent="submitSearch">
      <div class="relative flex-1">
        <Search class="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-muted" />
        <input
          v-model="queryInput"
          type="search"
          aria-label="Search your libraries and TMDB"
          placeholder="Search titles, actors, directors, and TMDB..."
          class="h-10 sm:h-9 w-full border border-border bg-card pl-9 pr-3 text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none"
        />
      </div>
      <button
        type="submit"
        :disabled="loading"
        class="inline-flex h-10 sm:h-9 items-center justify-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50"
      >
        <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
        Search
      </button>
    </form>

    <div v-if="!searchedTerm" class="border border-border bg-card p-8 text-center text-xs text-muted rounded-ui">
      Enter a title, actor, or director above to search across your libraries and TMDB discovery.
    </div>

    <template v-else>
      <!-- People Results -->
      <section v-if="peopleHits.length > 0 || peopleError" class="space-y-3">
        <div class="flex items-center justify-between border-b border-border pb-2">
          <h2 class="font-mono text-xs font-semibold uppercase tracking-wider text-fg">
            People ({{ peopleHits.length }})
          </h2>
        </div>

        <div v-if="peopleError" role="alert" class="border border-err/40 bg-err-soft p-3 text-xs text-err rounded-ui">
          {{ peopleError }}
        </div>
        <div v-else class="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
          <RouterLink
            v-for="person in peopleHits"
            :key="person.tmdb_id"
            :to="`/person/${person.tmdb_id}`"
            class="group flex items-start gap-3 border border-border bg-card hover:border-border-strong p-3 rounded-ui transition-colors"
          >
            <img
              v-if="person.profile_url"
              :src="person.profile_url"
              :alt="person.name"
              loading="lazy"
              decoding="async"
              referrerpolicy="no-referrer"
              class="h-16 w-12 shrink-0 border border-border object-cover object-top rounded-ui"
            />
            <div
              v-else
              class="flex h-16 w-12 shrink-0 items-center justify-center border border-border bg-obi text-muted rounded-ui"
            >
              <User class="h-4 w-4" aria-hidden="true" />
            </div>
            <div class="min-w-0 flex-1 space-y-1">
              <div class="flex items-start justify-between gap-2">
                <div class="min-w-0">
                  <div class="truncate text-xs font-semibold text-fg group-hover:text-accent transition-colors">
                    {{ person.name }}
                  </div>
                  <div
                    v-if="person.known_for_department"
                    class="font-mono text-[10px] uppercase text-muted"
                  >
                    {{ person.known_for_department }}
                  </div>
                </div>
                <span
                  v-if="person.library_count > 0"
                  class="shrink-0 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] font-semibold text-ok rounded-chip"
                >
                  {{ person.library_count }} in library
                </span>
              </div>
              <p
                v-if="person.known_for_titles.length > 0"
                class="line-clamp-2 text-xs text-muted"
              >
                {{ person.known_for_titles.join(' · ') }}
              </p>
            </div>
          </RouterLink>
        </div>
      </section>

      <!-- In Library Results -->
      <section class="space-y-3">
        <div class="flex items-center justify-between border-b border-border pb-2">
          <h2 class="font-mono text-xs font-semibold uppercase tracking-wider text-fg">
            In Library ({{ libraryHits.length }})
          </h2>
        </div>

        <div v-if="libraryError" role="alert" class="border border-err/40 bg-err-soft p-3 text-xs text-err rounded-ui">
          {{ libraryError }}
        </div>
        <div v-else-if="loading && libraryHits.length === 0" class="text-xs text-muted">
          Searching libraries...
        </div>
        <div v-else-if="libraryHits.length === 0" class="border border-border bg-card p-4 text-xs text-muted rounded-ui">
          No matching titles in your libraries.
        </div>
        <div
          v-else
          class="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6"
        >
          <ObiPosterPlate
            v-for="card in libraryHits"
            :key="String(card.version_target_id)"
            :title="card.title"
            :year="card.year"
            :poster-url="card.poster_url"
            :media-type="card.media_type"
            :status="cardTone(card)"
            :versions="cardChips(card)"
            :monitored="card.monitored"
            @select="router.push(`/media/${card.media_item_id}`)"
          />
        </div>
      </section>

      <!-- Discover / TMDB Results -->
      <section class="space-y-3">
        <div class="flex items-center justify-between border-b border-border pb-2">
          <h2 class="font-mono text-xs font-semibold uppercase tracking-wider text-fg">
            Discover · TMDB ({{ discoverHits.length }})
          </h2>
        </div>

        <div v-if="discoverError" role="alert" class="border border-err/40 bg-err-soft p-3 text-xs text-err rounded-ui">
          {{ discoverError }}
        </div>
        <div v-else-if="loading && discoverHits.length === 0" class="text-xs text-muted">
          Searching TMDB...
        </div>
        <div v-else-if="discoverHits.length === 0" class="border border-border bg-card p-4 text-xs text-muted rounded-ui">
          No additional external matches found.
        </div>
        <div v-else class="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
          <div
            v-for="hit in discoverHits"
            :key="`${hit.media_type}:${hit.tmdb_id ?? hit.title}`"
            class="flex items-start gap-3 border border-border bg-card p-3 rounded-ui"
          >
            <img
              v-if="hit.poster_url"
              :src="hit.poster_url"
              :alt="hit.title"
              loading="lazy"
              decoding="async"
              referrerpolicy="no-referrer"
              class="h-20 w-14 shrink-0 border border-border object-cover rounded-ui"
            />
            <div v-else class="flex h-20 w-14 shrink-0 items-center justify-center border border-border bg-obi text-muted rounded-ui">
              <Film v-if="hit.media_type === 'movie'" class="h-4 w-4" />
              <Tv v-else class="h-4 w-4" />
            </div>
            <div class="min-w-0 flex-1 space-y-1.5">
              <div class="flex items-start justify-between gap-2">
                <div class="min-w-0">
                  <div class="truncate text-xs font-semibold text-fg">{{ hit.title }}</div>
                  <div class="font-mono text-[10px] uppercase text-muted tabular-nums">
                    {{ hit.media_type }}<span v-if="hit.year"> · {{ hit.year }}</span>
                  </div>
                </div>
                <button
                  v-if="canManage"
                  type="button"
                  class="inline-flex h-10 sm:h-8 shrink-0 items-center gap-1 bg-accent px-3 sm:px-2.5 text-xs sm:text-[11px] font-semibold text-accent-fg rounded-ui cursor-pointer"
                  @click="openAdd(hit)"
                >
                  <Plus class="h-3 w-3" />
                  Add
                </button>
              </div>
              <p v-if="hit.overview" class="line-clamp-2 text-xs text-muted">
                {{ hit.overview }}
              </p>
            </div>
          </div>
        </div>
      </section>
    </template>

    <AddMediaModal
      :open="addOpen"
      :media-type="addTarget?.mediaType ?? null"
      :initial-query="addTarget?.title ?? null"
      :initial-tmdb-id="addTarget?.tmdbId ?? null"
      @close="addOpen = false"
      @added="handleAdded"
    />
  </div>
</template>

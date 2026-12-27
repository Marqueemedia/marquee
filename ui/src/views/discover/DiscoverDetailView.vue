<script setup lang="ts">
/**
 * TMDB discover title detail view (`/discover/:mediaType/:tmdbId`).
 *
 * Uses `useAuthStore`, `useSseEvent`, and `useToastStore` to display metadata, credits,
 * local library availability, watchlist toggling, and Add/Request modals.
 * Route requires `library.view` or `requests.create`; adding requires `library.manage`.
 */
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { RouterLink, useRouter } from 'vue-router';
import {
  AlertCircle,
  Calendar,
  CheckCircle2,
  Clock,
  ExternalLink,
  Film,
  Inbox,
  Plus,
  Tv,
} from 'lucide-vue-next';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import MediaCreditsStrip from '@/components/media/MediaCreditsStrip.vue';
import MediaHero from '@/components/media/MediaHero.vue';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import type { LifecycleTone } from '@/components/primitives/types';
import { getDiscoverDetail, type DiscoverDetailResponse } from '@/api/dashboard';
import type { MediaCreditResponse, MediaItemDetailResponse, MediaLookupResult } from '@/api/media';
import { addWatchlistItem, removeWatchlistItem } from '@/api/watchlist';
import { useSseEvent } from '@/composables/useSseEvent';
import { errorMessage } from '@/lib/api';
import { formatDate } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useToastStore } from '@/stores/toasts';

const props = defineProps<{
  mediaType: string;
  tmdbId: string;
}>();

const router = useRouter();
const auth = useAuthStore();
const toasts = useToastStore();

const loading = ref(true);
const error = ref<string | null>(null);
const detail = ref<DiscoverDetailResponse | null>(null);
const watchlistBusy = ref(false);

const requestModalOpen = ref(false);
const requestPreselectedSeason = ref<number | null>(null);
const addModalOpen = ref(false);

const canManage = computed(() => auth.hasPermission('library.manage') && auth.canWrite);
const canCreateRequests = computed(() => auth.canCreateRequests);
const canViewLibrary = computed(() => auth.hasPermission('library.view'));

const normalizedMediaType = computed<'movie' | 'series'>(() => {
  const raw = props.mediaType.trim().toLowerCase();
  return raw === 'tv' || raw === 'series' || raw === 'anime' ? 'series' : 'movie';
});

let loadSeq = 0;
let sseReloadTimer: ReturnType<typeof setTimeout> | null = null;

async function loadDetail(): Promise<void> {
  const seq = ++loadSeq;
  const parsedId = Number(props.tmdbId);
  if (!Number.isFinite(parsedId) || parsedId <= 0) {
    loading.value = false;
    error.value = 'Invalid TMDB title ID.';
    detail.value = null;
    return;
  }

  loading.value = !detail.value;
  error.value = null;
  try {
    const res = await getDiscoverDetail(normalizedMediaType.value, parsedId);
    if (seq !== loadSeq) return;
    if (res.in_library && res.media_item_id && canViewLibrary.value) {
      void router.replace(`/media/${res.media_item_id}`);
      return;
    }
    detail.value = res;
  } catch (err) {
    if (seq !== loadSeq) return;
    error.value = errorMessage(err, 'Failed to load title details.');
    detail.value = null;
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
    }
  }
}

function scheduleSseReload(): void {
  if (sseReloadTimer !== null) clearTimeout(sseReloadTimer);
  sseReloadTimer = setTimeout(() => {
    sseReloadTimer = null;
    void loadDetail();
  }, 300);
}

onBeforeUnmount(() => {
  if (sseReloadTimer !== null) {
    clearTimeout(sseReloadTimer);
    sseReloadTimer = null;
  }
});

watch(
  () => [props.mediaType, props.tmdbId] as const,
  () => {
    requestModalOpen.value = false;
    addModalOpen.value = false;
    detail.value = null;
    void loadDetail();
  },
  { immediate: true },
);

useSseEvent('request.created', scheduleSseReload);
useSseEvent('request.updated', scheduleSseReload);
useSseEvent('watchlist.updated', scheduleSseReload);

const mappedCredits = computed<MediaCreditResponse[]>(() =>
  (detail.value?.credits ?? []).map((c) => ({
    person_id: String(c.tmdb_person_id),
    tmdb_person_id: c.tmdb_person_id,
    name: c.name,
    profile_url: c.profile_url ?? null,
    credit_type: c.credit_type,
    department: c.department ?? null,
    job: c.job ?? null,
    character_name: c.character_name ?? null,
    billing_order: c.billing_order,
  })),
);

const heroMedia = computed<MediaItemDetailResponse | null>(() => {
  const d = detail.value;
  if (!d) return null;
  const externalIds: MediaItemDetailResponse['external_ids'] = [
    {
      provider: d.media_type === 'movie' ? 'tmdb_movie' : 'tmdb_tv',
      external_id: String(d.tmdb_id),
    },
  ];
  if (d.imdb_id) {
    externalIds.push({ provider: 'imdb', external_id: d.imdb_id });
  }
  if (d.tvdb_id) {
    externalIds.push({ provider: 'tvdb', external_id: String(d.tvdb_id) });
  }
  return {
    id: d.media_item_id ?? '0',
    media_type: d.media_type,
    title: d.title,
    sort_title: d.title,
    original_title: d.original_title ?? null,
    year: d.year ?? null,
    overview: d.overview ?? null,
    status: d.status,
    poster_url: d.poster_url ?? null,
    backdrop_url: d.backdrop_url ?? null,
    runtime_mins: d.runtime_mins ?? null,
    content_rating: d.content_rating ?? null,
    original_language: d.original_language ?? null,
    imdb_rating: null,
    imdb_votes: null,
    tmdb_rating: d.tmdb_rating ?? null,
    tmdb_votes: d.tmdb_votes ?? null,
    collection_id: null,
    collection_name: d.collection_name ?? null,
    genres: d.genres.map((name, idx) => ({ id: String(idx), name })),
    external_ids: externalIds,
    aliases: [],
    ratings: [],
    credits: mappedCredits.value,
    movie_details:
      d.media_type === 'movie'
        ? {
            in_cinemas_date: d.in_cinemas_date ?? null,
            digital_release_date: d.digital_release_date ?? null,
            physical_release_date: d.physical_release_date ?? null,
          }
        : null,
    series_details:
      d.media_type !== 'movie'
        ? {
            network_name: d.network_name ?? null,
            series_type: 'standard',
            episode_ordering: 'tmdb_aired',
            broadcast_type: null,
            tmdb_episode_group_id: null,
          }
        : null,
    seasons: [],
    created_at: '',
    updated_at: '',
  };
});

const lifecycleSummary = computed<{ tone: LifecycleTone; label: string }>(() => {
  const d = detail.value;
  if (!d) return { tone: 'muted', label: 'Unknown' };
  if (d.in_library) return { tone: 'ok', label: 'In Library' };
  if (d.request_status) {
    switch (d.request_status) {
      case 'available':
        return { tone: 'ok', label: 'Available' };
      case 'partially_available':
        return { tone: 'accent', label: 'Partially Available' };
      case 'processing':
        return { tone: 'accent', label: 'Processing Request' };
      case 'approved':
        return { tone: 'accent', label: 'Request Approved' };
      case 'pending':
        return { tone: 'warn', label: 'Pending Request' };
      default:
        return { tone: 'muted', label: d.request_status.replace('_', ' ') };
    }
  }
  return { tone: 'accent', label: 'Not in Library' };
});

const visibleSeasons = computed(() => {
  const seasons = detail.value?.seasons ?? [];
  return [...seasons].sort((a, b) => {
    if (a.season_number === 0 && b.season_number !== 0) return 1;
    if (b.season_number === 0 && a.season_number !== 0) return -1;
    return a.season_number - b.season_number;
  });
});

const addSelection = computed<MediaLookupResult | null>(() => {
  const d = detail.value;
  if (!d) return null;
  return {
    media_type: d.media_type,
    title: d.title,
    year: d.year ?? null,
    overview: d.overview ?? null,
    poster_url: d.poster_url ?? null,
    tmdb_id: d.tmdb_id,
    tvdb_id: d.tvdb_id ?? null,
    imdb_id: d.imdb_id ?? null,
    local_media_item_id: d.media_item_id ?? null,
  };
});

const externalLinks = computed(() => {
  const d = detail.value;
  if (!d) return [];
  const links: Array<{ label: string; url: string }> = [
    {
      label: `TMDB #${d.tmdb_id}`,
      url: `https://www.themoviedb.org/${d.media_type === 'movie' ? 'movie' : 'tv'}/${encodeURIComponent(String(d.tmdb_id))}`,
    },
  ];
  if (d.imdb_id) {
    links.push({
      label: `IMDb ${d.imdb_id}`,
      url: `https://www.imdb.com/title/${encodeURIComponent(d.imdb_id)}/`,
    });
  }
  if (d.tvdb_id) {
    links.push({
      label: `TVDB #${d.tvdb_id}`,
      url: `https://thetvdb.com/dereferrer/series/${encodeURIComponent(String(d.tvdb_id))}`,
    });
  }
  return links;
});

function openRequestModal(seasonNumber: number | null = null): void {
  if (!canCreateRequests.value || !detail.value) return;
  requestPreselectedSeason.value = seasonNumber;
  requestModalOpen.value = true;
}

async function handleToggleWatchlist(): Promise<void> {
  const d = detail.value;
  if (!d || watchlistBusy.value) return;
  const prevVal = d.in_watchlist;
  const nextVal = !prevVal;
  d.in_watchlist = nextVal;
  watchlistBusy.value = true;
  const canonicalType: 'movie' | 'series' = d.media_type === 'movie' ? 'movie' : 'series';
  try {
    if (nextVal) {
      await addWatchlistItem({
        media_type: canonicalType,
        tmdb_id: d.tmdb_id,
        title: d.title,
        year: d.year ?? null,
        poster_url: d.poster_url ?? null,
      });
      toasts.success('Added to Watchlist', d.title);
    } else {
      await removeWatchlistItem(canonicalType, d.tmdb_id);
      toasts.info('Removed from Watchlist', d.title);
    }
  } catch (err) {
    d.in_watchlist = prevVal;
    toasts.error('Watchlist update failed', errorMessage(err, 'Could not update watchlist.'));
  } finally {
    watchlistBusy.value = false;
  }
}
</script>

<template>
  <div class="space-y-5 min-w-0">
    <!-- Loading -->
    <div
      v-if="loading"
      data-discover-detail-skeleton
      role="status"
      aria-label="Loading title details"
      class="space-y-4"
    >
      <span class="sr-only">Loading title details…</span>
      <section class="rounded-xl border border-border bg-card p-4 sm:p-6 space-y-4">
        <div class="flex items-center justify-between gap-2">
          <div class="skeleton h-8 w-24 rounded-md" />
          <div class="flex items-center gap-2">
            <div class="skeleton h-8 w-24 rounded-md" />
            <div class="skeleton h-8 w-28 rounded-md" />
          </div>
        </div>
        <div class="flex flex-col sm:flex-row gap-4 sm:gap-6 items-start">
          <div class="skeleton w-[112px] sm:w-[140px] aspect-[2/3] rounded-lg shrink-0" />
          <div class="flex-1 min-w-0 w-full space-y-3 pt-1">
            <div class="skeleton h-4 w-28 rounded" />
            <div class="skeleton h-7 w-2/3 max-w-md rounded" />
            <div class="skeleton h-3.5 w-1/2 max-w-sm rounded" />
            <div class="space-y-2 pt-2">
              <div class="skeleton h-3 w-full max-w-2xl rounded" />
              <div class="skeleton h-3 w-5/6 max-w-xl rounded" />
              <div class="skeleton h-3 w-2/3 max-w-lg rounded" />
            </div>
          </div>
        </div>
      </section>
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
      <button type="button" class="btn btn-sm" @click="loadDetail()">Retry</button>
    </div>

    <!-- Loaded Content -->
    <template v-else-if="detail && heroMedia">
      <MediaHero
        :media="heroMedia"
        :lifecycle-tone="lifecycleSummary.tone"
        :lifecycle-label="lifecycleSummary.label"
        :can-manage="false"
        :show-watchlist="true"
        :in-watchlist="detail.in_watchlist"
        :watchlist-busy="watchlistBusy"
        :can-request="canCreateRequests"
        :request-label="detail.media_type === 'movie' ? 'Request Movie' : 'Request Seasons'"
        @request="openRequestModal(null)"
        @toggle-watchlist="handleToggleWatchlist()"
      />

      <div class="grid grid-cols-1 xl:grid-cols-12 gap-5 items-start">
        <div class="xl:col-span-8 space-y-5 min-w-0">
          <!-- Request & Availability Strip -->
          <section
            data-discover-availability
            class="rounded-ui border border-border bg-card p-4 flex flex-wrap items-center justify-between gap-3"
          >
            <div class="space-y-1 min-w-0">
              <div class="micro-label">AVAILABILITY</div>
              <div v-if="detail.in_library" class="flex flex-wrap items-center gap-2">
                <span class="inline-flex items-center gap-1 rounded-full bg-ok-soft px-2.5 py-0.5 font-mono text-xs font-medium text-ok">
                  <CheckCircle2 class="h-3.5 w-3.5" />
                  In Library
                </span>
                <RouterLink
                  v-if="detail.media_item_id && canViewLibrary"
                  :to="`/media/${detail.media_item_id}`"
                  class="font-mono text-xs text-accent hover:underline"
                >
                  Open in Library →
                </RouterLink>
              </div>
              <div v-else-if="detail.request_status" class="flex flex-wrap items-center gap-2">
                <span class="inline-flex items-center gap-1 rounded-full bg-warn-soft px-2.5 py-0.5 font-mono text-xs font-medium text-warn uppercase">
                  <Clock class="h-3.5 w-3.5" />
                  {{ detail.request_status.replace('_', ' ') }}
                </span>
                <RouterLink
                  to="/requests"
                  class="font-mono text-xs text-accent hover:underline"
                >
                  View in My Requests →
                </RouterLink>
              </div>
              <p v-else class="text-xs text-muted">
                Not yet in the library. Submit a request to add it.
              </p>
            </div>

            <div class="flex flex-wrap items-center gap-2 shrink-0">
              <button
                v-if="canManage && !detail.in_library"
                type="button"
                class="btn btn-sm"
                @click="addModalOpen = true"
              >
                <Plus class="h-3.5 w-3.5" />
                <span>Add to Library</span>
              </button>
              <button
                v-if="canCreateRequests"
                type="button"
                class="btn btn-primary btn-sm"
                @click="openRequestModal(null)"
              >
                <Inbox class="h-3.5 w-3.5" />
                <span>{{ detail.media_type === 'movie' ? 'Request Movie' : 'Request Seasons' }}</span>
              </button>
            </div>
          </section>

          <!-- TV Seasons Overview -->
          <section
            v-if="detail.media_type !== 'movie' && visibleSeasons.length > 0"
            class="border border-border bg-card rounded-ui overflow-hidden"
          >
            <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2">
              <div class="flex items-center gap-1.5">
                <Tv class="h-3.5 w-3.5 text-muted" aria-hidden="true" />
                <span class="micro-label">SEASONS</span>
                <span class="font-mono text-[11px] text-muted tabular-nums">{{ visibleSeasons.length }}</span>
              </div>
            </header>
            <div class="divide-y divide-border">
              <div
                v-for="season in visibleSeasons"
                :key="season.season_number"
                class="flex items-start gap-3 p-3.5"
              >
                <div class="h-20 w-14 shrink-0 overflow-hidden rounded border border-border bg-obi flex items-center justify-center">
                  <img
                    v-if="season.poster_url"
                    :src="season.poster_url"
                    :alt="season.name || `Season ${season.season_number}`"
                    loading="lazy"
                    decoding="async"
                    referrerpolicy="no-referrer"
                    class="h-full w-full object-cover"
                  />
                  <Tv v-else class="h-4 w-4 text-subtle" aria-hidden="true" />
                </div>
                <div class="min-w-0 flex-1 space-y-1">
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <div class="flex flex-wrap items-center gap-2 min-w-0">
                      <span class="text-xs font-semibold text-fg">
                        {{ season.name || (season.season_number === 0 ? 'Specials' : `Season ${season.season_number}`) }}
                      </span>
                      <span
                        v-if="season.air_date"
                        class="inline-flex items-center gap-1 font-mono text-[11px] text-muted tabular-nums"
                      >
                        <Calendar class="h-3 w-3" aria-hidden="true" />
                        {{ formatDate(season.air_date) }}
                      </span>
                    </div>
                    <button
                      v-if="canCreateRequests && season.season_number > 0"
                      type="button"
                      class="btn btn-sm shrink-0"
                      @click="openRequestModal(season.season_number)"
                    >
                      Request S{{ String(season.season_number).padStart(2, '0') }}
                    </button>
                  </div>
                  <p v-if="season.overview" class="text-xs text-muted leading-relaxed line-clamp-3">
                    {{ season.overview }}
                  </p>
                </div>
              </div>
            </div>
          </section>

          <!-- Full Cast & Crew Strip -->
          <MediaCreditsStrip
            v-if="mappedCredits.length > 0"
            :credits="mappedCredits"
          />
        </div>

        <!-- Right Metadata Sidebar -->
        <aside class="xl:col-span-4 space-y-4 min-w-0">
          <section class="border border-border bg-card rounded-ui overflow-hidden">
            <header class="flex items-center gap-1.5 border-b border-border bg-obi px-3.5 py-2">
              <component :is="detail.media_type === 'movie' ? Film : Tv" class="h-3.5 w-3.5 text-muted" aria-hidden="true" />
              <span class="micro-label">TITLE DETAILS</span>
            </header>
            <dl class="divide-y divide-border text-xs">
              <div
                v-if="detail.original_title && detail.original_title !== detail.title"
                class="flex items-start justify-between gap-3 px-3.5 py-2.5"
              >
                <dt class="text-muted shrink-0">Original Title</dt>
                <dd class="text-fg text-right break-words">{{ detail.original_title }}</dd>
              </div>
              <div v-if="detail.status" class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <dt class="text-muted shrink-0">Status</dt>
                <dd class="font-mono text-fg capitalize">{{ detail.status }}</dd>
              </div>
              <div v-if="detail.original_language" class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <dt class="text-muted shrink-0">Language</dt>
                <dd class="font-mono text-fg uppercase">{{ detail.original_language }}</dd>
              </div>
              <div v-if="detail.network_name" class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <dt class="text-muted shrink-0">Network</dt>
                <dd class="text-fg text-right">{{ detail.network_name }}</dd>
              </div>
              <div v-if="detail.in_cinemas_date" class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <dt class="text-muted shrink-0">In Cinemas</dt>
                <dd class="font-mono text-fg tabular-nums">{{ formatDate(detail.in_cinemas_date) }}</dd>
              </div>
              <div v-if="detail.digital_release_date" class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <dt class="text-muted shrink-0">Digital Release</dt>
                <dd class="font-mono text-fg tabular-nums">{{ formatDate(detail.digital_release_date) }}</dd>
              </div>
              <div v-if="detail.physical_release_date" class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <dt class="text-muted shrink-0">Physical Release</dt>
                <dd class="font-mono text-fg tabular-nums">{{ formatDate(detail.physical_release_date) }}</dd>
              </div>
              <div v-if="detail.collection_name" class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <dt class="text-muted shrink-0">Collection</dt>
                <dd class="text-fg text-right">{{ detail.collection_name }}</dd>
              </div>
              <div v-if="detail.genres.length > 0" class="px-3.5 py-2.5 space-y-1.5">
                <dt class="text-muted">Genres</dt>
                <dd class="flex flex-wrap gap-1.5">
                  <span
                    v-for="genre in detail.genres"
                    :key="genre"
                    class="rounded-chip border border-border bg-obi px-2 py-0.5 font-mono text-[10px] text-fg"
                  >
                    {{ genre }}
                  </span>
                </dd>
              </div>
            </dl>
          </section>

          <section
            v-if="externalLinks.length > 0"
            class="border border-border bg-card rounded-ui overflow-hidden"
          >
            <header class="border-b border-border bg-obi px-3.5 py-2">
              <span class="micro-label">EXTERNAL LINKS</span>
            </header>
            <div class="p-3.5 flex flex-wrap gap-2">
              <a
                v-for="link in externalLinks"
                :key="link.url"
                :href="link.url"
                target="_blank"
                rel="noopener noreferrer"
                class="inline-flex items-center gap-1 rounded-chip border border-border bg-bg px-2.5 py-1 font-mono text-[11px] text-fg hover:border-accent hover:text-accent transition-colors"
              >
                <span>{{ link.label }}</span>
                <ExternalLink class="h-3 w-3 text-muted" aria-hidden="true" />
              </a>
            </div>
          </section>
        </aside>
      </div>

      <RequestMediaModal
        v-if="canCreateRequests"
        :open="requestModalOpen"
        :media-type="detail.media_type"
        :tmdb-id="detail.tmdb_id"
        :title="detail.title"
        :year="detail.year ?? null"
        :poster-url="detail.poster_url ?? null"
        :initial-in-watchlist="detail.in_watchlist"
        :preselected-season="requestPreselectedSeason"
        @close="requestModalOpen = false"
        @requested="() => { void loadDetail(); }"
        @watchlist-changed="() => { void loadDetail(); }"
      />

      <AddMediaModal
        v-if="canManage && addSelection"
        :open="addModalOpen"
        :media-type="detail.media_type"
        :initial-query="detail.title"
        :initial-tmdb-id="detail.tmdb_id"
        :initial-selection="addSelection"
        @close="addModalOpen = false"
        @added="() => { addModalOpen = false; void loadDetail(); }"
      />
    </template>
  </div>
</template>

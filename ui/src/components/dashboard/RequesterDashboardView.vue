<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { RouterLink, useRouter } from 'vue-router';
import {
  AlertTriangle,
  ArrowRight,
  Bookmark,
  BookmarkCheck,
  CheckCircle2,
  Clock,
  Compass,
  Film,
  Inbox,
  RefreshCw,
  Tv,
  XCircle,
} from 'lucide-vue-next';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import { getDiscoverShelves, type DiscoverEntryResponse } from '@/api/dashboard';
import { browseLibrary, type BrowseTargetCardResponse } from '@/api/libraries';
import {
  getMyRequestQuota,
  getRequestsSummary,
  listRequests,
  type MediaRequestResponse,
  type RequestStatus,
  type RequestSummaryResponse,
  type UserQuotaStatusResponse,
} from '@/api/requests';
import {
  addWatchlistItem,
  getAccountPlexStatus,
  listWatchlist,
  removeWatchlistItem,
  syncPlexWatchlist,
  type PlexAccountLinkStatusResponse,
  type WatchlistItemResponse,
} from '@/api/watchlist';
import { browseCardTone } from '@/api/search';
import { useSseEvent } from '@/composables/useSseEvent';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useToastStore } from '@/stores/toasts';

const router = useRouter();
const auth = useAuthStore();
const toasts = useToastStore();

const loading = ref(true);
const quota = ref<UserQuotaStatusResponse | null>(null);
const summary = ref<RequestSummaryResponse | null>(null);
const myRequests = ref<MediaRequestResponse[]>([]);
const watchlist = ref<WatchlistItemResponse[]>([]);
const plexStatus = ref<PlexAccountLinkStatusResponse | null>(null);
const syncingPlex = ref(false);
const discoverItems = ref<DiscoverEntryResponse[]>([]);
const recentItems = ref<BrowseTargetCardResponse[]>([]);
const discoverShelf = ref<'trending' | 'tv'>('trending');

const requestModal = ref<{
  open: boolean;
  mediaType: 'movie' | 'series' | 'anime';
  tmdbId: number;
  title: string;
  year: number | null;
  posterUrl: string | null;
  inWatchlist: boolean;
}>({
  open: false,
  mediaType: 'movie',
  tmdbId: 0,
  title: '',
  year: null,
  posterUrl: null,
  inWatchlist: false,
});

const canRequest = computed(() => auth.canCreateRequests);
const canViewLibrary = computed(() => auth.hasPermission('library.view'));
let discoverSeq = 0;

async function loadHome(): Promise<void> {
  loading.value = true;
  const discSeq = ++discoverSeq;
  const [qRes, sumRes, reqRes, wlRes, discRes, recRes, plexRes] = await Promise.allSettled([
    getMyRequestQuota(),
    getRequestsSummary(),
    listRequests({ mine: true, page: 1, page_size: 6 }),
    listWatchlist({ page: 1, page_size: 20 }),
    getDiscoverShelves({ shelf: discoverShelf.value, page: 1 }),
    canViewLibrary.value
      ? browseLibrary({ page: 1, page_size: 12, sort_by: 'added', sort_dir: 'desc' })
      : Promise.resolve({ items: [] as BrowseTargetCardResponse[], total: 0, page: 1, page_size: 12, has_more: false }),
    getAccountPlexStatus(),
  ]);

  if (qRes.status === 'fulfilled') quota.value = qRes.value;
  if (sumRes.status === 'fulfilled') summary.value = sumRes.value;
  if (reqRes.status === 'fulfilled') myRequests.value = reqRes.value.items;
  if (wlRes.status === 'fulfilled') watchlist.value = wlRes.value.items;
  if (discRes.status === 'fulfilled' && discSeq === discoverSeq) discoverItems.value = discRes.value;
  if (recRes.status === 'fulfilled') recentItems.value = recRes.value.items;
  if (plexRes.status === 'fulfilled') plexStatus.value = plexRes.value;
  loading.value = false;
}

async function handleSyncPlex(): Promise<void> {
  if (syncingPlex.value) return;
  syncingPlex.value = true;
  try {
    await syncPlexWatchlist();
    toasts.info('Plex Watchlist sync queued');
  } catch (err) {
    toasts.error('Plex Watchlist sync failed', errorMessage(err, 'Could not trigger Plex sync.'));
  } finally {
    syncingPlex.value = false;
  }
}

async function switchDiscover(shelf: 'trending' | 'tv'): Promise<void> {
  discoverShelf.value = shelf;
  const seq = ++discoverSeq;
  try {
    const items = await getDiscoverShelves({ shelf, page: 1 });
    if (seq !== discoverSeq) return;
    discoverItems.value = items;
  } catch {
    if (seq !== discoverSeq) return;
    discoverItems.value = [];
  }
}

function openRequestForDiscover(entry: DiscoverEntryResponse): void {
  if (entry.in_library && entry.media_item_id && canViewLibrary.value) {
    void router.push(`/media/${entry.media_item_id}`);
    return;
  }
  if (!canRequest.value) return;
  const mediaType = entry.media_type === 'tv' ? 'series' : 'movie';
  const year = entry.release_date ? Number(entry.release_date.slice(0, 4)) || null : entry.year ?? null;
  requestModal.value = {
    open: true,
    mediaType,
    tmdbId: entry.tmdb_id,
    title: entry.title,
    year,
    posterUrl: entry.poster_url ?? null,
    inWatchlist: entry.in_watchlist,
  };
}

function openWatchlistCard(item: WatchlistItemResponse): void {
  if (item.in_library && item.media_item_id && canViewLibrary.value) {
    void router.push(`/media/${item.media_item_id}`);
    return;
  }
  if (!canRequest.value) return;
  requestModal.value = {
    open: true,
    mediaType: item.media_type,
    tmdbId: item.tmdb_id,
    title: item.title,
    year: item.year ?? null,
    posterUrl: item.poster_url ?? null,
    inWatchlist: true,
  };
}

async function toggleDiscoverBookmark(entry: DiscoverEntryResponse, ev: Event): Promise<void> {
  ev.stopPropagation();
  const mediaType = entry.media_type === 'tv' ? 'series' : 'movie';
  const year = entry.release_date ? Number(entry.release_date.slice(0, 4)) || null : entry.year ?? null;
  const prevVal = entry.in_watchlist;
  const nextVal = !prevVal;
  entry.in_watchlist = nextVal;
  try {
    if (nextVal) {
      await addWatchlistItem({
        media_type: mediaType,
        tmdb_id: entry.tmdb_id,
        title: entry.title,
        year,
        poster_url: entry.poster_url ?? null,
      });
      toasts.success('Added to Watchlist', entry.title);
    } else {
      await removeWatchlistItem(mediaType, entry.tmdb_id);
      toasts.info('Removed from Watchlist', entry.title);
    }
    const wl = await listWatchlist({ page: 1, page_size: 20 });
    watchlist.value = wl.items;
  } catch (err) {
    entry.in_watchlist = prevVal;
    toasts.error('Watchlist update failed', errorMessage(err, 'Could not update watchlist.'));
  }
}

function requestStatusTone(status: RequestStatus): string {
  switch (status) {
    case 'available':
      return 'bg-ok-soft text-ok';
    case 'partially_available':
    case 'processing':
    case 'approved':
      return 'bg-accent-soft text-accent';
    case 'pending':
      return 'bg-warn-soft text-warn';
    case 'declined':
    case 'failed':
      return 'bg-err-soft text-err';
    default:
      return 'bg-obi text-muted';
  }
}

onMounted(() => {
  void loadHome();
});

useSseEvent('request.created', () => void loadHome());
useSseEvent('request.updated', () => void loadHome());
useSseEvent('watchlist.updated', () => void loadHome());
</script>

<template>
  <div class="space-y-5 min-w-0">
    <!-- Loading -->
    <div
      v-if="loading && !summary"
      data-requester-skeleton
      role="status"
      aria-label="Loading your home"
      class="space-y-5"
    >
      <span class="sr-only">Loading your home…</span>
      <div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <div
          v-for="n in 4"
          :key="`req-kpi-${n}`"
          class="rounded-ui border border-border bg-card p-3.5 space-y-2.5"
        >
          <div class="skeleton h-3 w-20 rounded" />
          <div class="skeleton h-6 w-24 rounded" />
          <div class="skeleton h-2.5 w-32 rounded" />
        </div>
      </div>
      <div class="rounded-ui border border-border bg-card overflow-hidden">
        <div class="border-b border-border bg-obi px-4 py-2.5">
          <div class="skeleton h-3 w-28 rounded" />
        </div>
        <div class="flex gap-3 overflow-hidden p-4">
          <div
            v-for="n in 6"
            :key="`req-poster-${n}`"
            class="w-[116px] sm:w-[144px] shrink-0 space-y-2"
          >
            <div class="skeleton aspect-[2/3] w-full rounded-ui" />
            <div class="skeleton h-3 w-4/5 rounded" />
          </div>
        </div>
      </div>
    </div>

    <template v-else>
      <!-- 1. Quota & Request Status Strip -->
      <section class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <div class="rounded-ui border border-border bg-card p-3.5 space-y-1">
          <div class="flex items-center justify-between text-xs text-muted">
            <span class="micro-label">MOVIE QUOTA</span>
            <Film class="h-4 w-4 text-accent" />
          </div>
          <div class="font-mono text-lg font-semibold text-fg tabular-nums">
            <template v-if="!quota || quota.movie.unlimited">Unlimited</template>
            <template v-else>{{ quota.movie.remaining ?? 0 }} / {{ quota.movie.limit }}</template>
          </div>
          <p class="text-[11px] text-muted">
            {{ quota && !quota.movie.unlimited ? `Rolling ${quota.movie.window_days}d window` : 'No movie request cap' }}
          </p>
        </div>

        <div class="rounded-ui border border-border bg-card p-3.5 space-y-1">
          <div class="flex items-center justify-between text-xs text-muted">
            <span class="micro-label">TV QUOTA</span>
            <Tv class="h-4 w-4 text-accent" />
          </div>
          <div class="font-mono text-lg font-semibold text-fg tabular-nums">
            <template v-if="!quota || quota.tv.unlimited">Unlimited</template>
            <template v-else>{{ quota.tv.remaining ?? 0 }} / {{ quota.tv.limit }}</template>
          </div>
          <p class="text-[11px] text-muted">
            {{
              quota && !quota.tv.unlimited
                ? `${quota.tv_quota_mode === 'season' ? 'Seasons' : 'Series'} per ${quota.tv.window_days}d`
                : 'No TV request cap'
            }}
          </p>
        </div>

        <RouterLink
          to="/requests"
          class="rounded-ui border border-border bg-card p-3.5 space-y-1 hover:border-accent/60 transition-colors"
        >
          <div class="flex items-center justify-between text-xs text-muted">
            <span class="micro-label">MY REQUESTS</span>
            <Inbox class="h-4 w-4 text-warn" />
          </div>
          <div class="font-mono text-lg font-semibold text-fg tabular-nums">
            {{ summary?.my_total ?? 0 }}
          </div>
          <p class="text-[11px] text-muted">
            {{ summary?.my_pending ?? 0 }} pending · {{ summary?.available ?? 0 }} available
          </p>
        </RouterLink>

        <RouterLink
          to="/discover"
          class="rounded-ui border border-accent/40 bg-accent-soft/40 p-3.5 flex flex-col justify-between hover:border-accent transition-colors"
        >
          <div class="flex items-center justify-between text-xs text-accent">
            <span class="micro-label text-accent">DISCOVER</span>
            <Compass class="h-4 w-4" />
          </div>
          <div class="mt-2 flex items-center justify-between text-sm font-semibold text-fg">
            <span>Request something new</span>
            <ArrowRight class="h-4 w-4 text-accent" />
          </div>
        </RouterLink>
      </section>

      <!-- 2. Your Watchlist Shelf -->
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2">
          <div class="flex items-center gap-2">
            <BookmarkCheck class="h-3.5 w-3.5 text-accent" />
            <span class="micro-label">YOUR WATCHLIST</span>
            <span class="font-mono text-[11px] text-muted tabular-nums">{{ watchlist.length }}</span>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <RouterLink
              v-if="plexStatus?.token_stale"
              to="/account/profile"
              class="inline-flex items-center gap-1 font-mono text-[11px] text-warn hover:underline"
            >
              <AlertTriangle class="h-3 w-3" />
              <span>Reconnect Plex</span>
            </RouterLink>
            <button
              v-else-if="plexStatus?.has_token"
              type="button"
              class="inline-flex items-center gap-1 border border-border bg-card px-2 py-0.5 font-mono text-[11px] text-fg hover:border-border-strong rounded-ui cursor-pointer"
              :disabled="syncingPlex"
              @click="handleSyncPlex"
            >
              <RefreshCw class="h-3 w-3" :class="{ 'animate-spin': syncingPlex }" />
              <span>{{ syncingPlex ? 'Syncing…' : 'Sync Plex' }}</span>
            </button>
            <RouterLink
              to="/discover"
              class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline"
            >
              <span>Browse Discover</span>
              <ArrowRight class="h-3 w-3" />
            </RouterLink>
          </div>
        </header>
        <div class="p-3 sm:p-4">
          <div v-if="watchlist.length === 0" class="py-6 text-center text-xs text-muted">
            Bookmark movies and shows from Discover or any title page to build your Watchlist.
          </div>
          <div v-else class="flex gap-2.5 sm:gap-3 overflow-x-auto snap-x snap-mandatory pb-1">
            <div
              v-for="item in watchlist"
              :key="`wl-${item.media_type}-${item.tmdb_id}`"
              class="w-[116px] sm:w-[144px] md:w-[156px] shrink-0 snap-start"
            >
              <ObiPosterPlate
                :title="item.title"
                :year="item.year ?? null"
                :poster-url="item.poster_url ?? null"
                :media-type="item.media_type"
                :status="item.in_library ? 'ok' : item.request_status ? 'warn' : 'accent'"
                :versions="[
                  {
                    label: item.in_library
                      ? 'Available'
                      : item.request_status
                        ? item.request_status
                        : '+ Request',
                    status: item.in_library ? 'ok' : item.request_status ? 'warn' : 'accent',
                  },
                ]"
                @select="openWatchlistCard(item)"
              />
            </div>
          </div>
        </div>
      </section>

      <!-- 3. My Recent Requests -->
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2">
          <span class="micro-label">MY RECENT REQUESTS</span>
          <RouterLink
            to="/requests"
            class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline"
          >
            <span>View all</span>
            <ArrowRight class="h-3 w-3" />
          </RouterLink>
        </header>
        <div class="p-3 sm:p-4">
          <div v-if="myRequests.length === 0" class="py-6 text-center text-xs text-muted">
            You haven't submitted any requests yet.
          </div>
          <div v-else class="grid grid-cols-1 gap-2.5 md:grid-cols-2">
            <div
              v-for="req in myRequests"
              :key="String(req.id)"
              class="flex items-start gap-3 rounded-lg border border-border bg-bg p-2.5"
            >
              <component
                :is="req.media_item_id && canViewLibrary ? RouterLink : 'div'"
                :to="req.media_item_id && canViewLibrary ? `/media/${req.media_item_id}` : undefined"
                class="h-16 w-11 shrink-0 overflow-hidden rounded border border-border bg-card flex items-center justify-center"
              >
                <img
                  v-if="req.poster_url"
                  :src="req.poster_url"
                  :alt="req.title"
                  class="h-full w-full object-cover"
                />
                <Film v-else-if="req.media_type === 'movie'" class="h-4 w-4 text-muted" />
                <Tv v-else class="h-4 w-4 text-muted" />
              </component>
              <div class="min-w-0 flex-1 space-y-1">
                <div class="flex items-center justify-between gap-2">
                  <RouterLink
                    v-if="req.media_item_id && canViewLibrary"
                    :to="`/media/${req.media_item_id}`"
                    class="truncate text-xs font-semibold text-fg hover:text-accent"
                  >
                    {{ req.title }}
                  </RouterLink>
                  <span v-else class="truncate text-xs font-semibold text-fg">{{ req.title }}</span>
                  <span
                    class="inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 font-mono text-[10px] font-semibold uppercase"
                    :class="requestStatusTone(req.status)"
                  >
                    <CheckCircle2 v-if="req.status === 'available'" class="h-3 w-3" />
                    <Clock v-else-if="req.status === 'pending'" class="h-3 w-3" />
                    <XCircle v-else-if="req.status === 'declined' || req.status === 'failed'" class="h-3 w-3" />
                    {{ req.status.replace('_', ' ') }}
                  </span>
                </div>
                <div class="text-[11px] text-muted font-mono">
                  {{ req.quality_profile_name }}
                  <span v-if="req.seasons.length > 0">
                    · {{ req.seasons.map((s) => `S${String(s.season_number).padStart(2, '0')}`).join(', ') }}
                  </span>
                </div>
                <p v-if="req.decline_reason" class="text-[11px] text-err truncate">
                  Declined: {{ req.decline_reason }}
                </p>
              </div>
            </div>
          </div>
        </div>
      </section>

      <!-- 4. Trending / Discover -->
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2">
          <span class="micro-label">DISCOVER</span>
          <div class="flex items-center gap-2">
            <button
              type="button"
              class="px-2 py-0.5 font-mono text-[10px] uppercase border rounded-chip cursor-pointer"
              :class="discoverShelf === 'trending' ? 'border-border-strong bg-card text-fg' : 'border-transparent text-muted hover:text-fg'"
              @click="switchDiscover('trending')"
            >
              Movies
            </button>
            <button
              type="button"
              class="px-2 py-0.5 font-mono text-[10px] uppercase border rounded-chip cursor-pointer"
              :class="discoverShelf === 'tv' ? 'border-border-strong bg-card text-fg' : 'border-transparent text-muted hover:text-fg'"
              @click="switchDiscover('tv')"
            >
              TV Shows
            </button>
          </div>
        </header>
        <div class="p-3 sm:p-4">
          <div v-if="discoverItems.length === 0" class="py-6 text-center text-xs text-muted font-mono">
            No trending titles available right now.
          </div>
          <div v-else class="flex gap-2.5 sm:gap-3 overflow-x-auto snap-x snap-mandatory pb-1">
            <div
              v-for="entry in discoverItems.slice(0, 16)"
              :key="`home-disc-${entry.media_type}-${entry.tmdb_id}`"
              class="relative w-[116px] sm:w-[144px] md:w-[156px] shrink-0 snap-start"
            >
              <button
                type="button"
                :aria-label="entry.in_watchlist ? `Remove ${entry.title} from watchlist` : `Add ${entry.title} to watchlist`"
                class="absolute top-1.5 right-1.5 z-10 flex h-7 w-7 items-center justify-center rounded-full border backdrop-blur-sm cursor-pointer transition-colors"
                :class="
                  entry.in_watchlist
                    ? 'border-accent bg-accent text-accent-fg'
                    : 'border-white/20 bg-black/60 text-white hover:bg-black/80'
                "
                @click="toggleDiscoverBookmark(entry, $event)"
              >
                <BookmarkCheck v-if="entry.in_watchlist" class="h-3.5 w-3.5" />
                <Bookmark v-else class="h-3.5 w-3.5" />
              </button>
              <ObiPosterPlate
                :title="entry.title"
                :year="entry.release_date ? Number(entry.release_date.slice(0, 4)) : entry.year ?? null"
                :poster-url="entry.poster_url"
                :media-type="entry.media_type === 'tv' ? 'series' : 'movie'"
                :status="entry.in_library ? 'ok' : entry.request_status ? 'warn' : 'accent'"
                :versions="[
                  {
                    label: entry.in_library
                      ? 'In Library'
                      : entry.request_status
                        ? entry.request_status
                        : '+ Request',
                    status: entry.in_library ? 'ok' : entry.request_status ? 'warn' : 'accent',
                  },
                ]"
                @select="openRequestForDiscover(entry)"
              />
            </div>
          </div>
        </div>
      </section>

      <!-- 5. Recently Added -->
      <section v-if="recentItems.length > 0" class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-3.5 py-2">
          <span class="micro-label">RECENTLY ADDED</span>
        </header>
        <div class="p-3 sm:p-4">
          <div class="flex gap-2.5 sm:gap-3 overflow-x-auto snap-x snap-mandatory pb-1">
            <div
              v-for="item in recentItems"
              :key="String(item.version_target_id)"
              class="w-[116px] sm:w-[144px] md:w-[156px] shrink-0 snap-start"
            >
              <ObiPosterPlate
                :title="item.title"
                :year="item.year"
                :poster-url="item.poster_url"
                :media-type="item.media_type"
                :status="browseCardTone(item)"
                :versions="[{ label: item.best_resolution || item.label, status: browseCardTone(item) }]"
                @select="router.push(`/media/${item.media_item_id}`)"
              />
            </div>
          </div>
        </div>
      </section>
    </template>

    <RequestMediaModal
      :open="requestModal.open"
      :media-type="requestModal.mediaType"
      :tmdb-id="requestModal.tmdbId"
      :title="requestModal.title"
      :year="requestModal.year"
      :poster-url="requestModal.posterUrl"
      :initial-in-watchlist="requestModal.inWatchlist"
      @close="requestModal.open = false"
      @requested="() => { void loadHome(); }"
      @watchlist-changed="() => { void loadHome(); }"
    />
  </div>
</template>

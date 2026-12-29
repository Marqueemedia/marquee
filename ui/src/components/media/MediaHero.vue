<script setup lang="ts">
/**
 * Media Detail hero banner with backdrop, poster plate, ratings, and primary action controls.
 *
 * Renders permission-gated actions (monitor, search, refresh, edit, delete, watchlist/request)
 * and emits user intent to `MediaDetailView` / `useMediaActions`.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import {
  ArrowLeft,
  Bookmark,
  BookmarkCheck,
  DownloadCloud,
  Film,
  Flag,
  FolderSync,
  Inbox,
  Layers,
  Link2,
  Loader2,
  MoreHorizontal,
  Pencil,
  RefreshCw,
  ShieldAlert,
  Star,
  Trash2,
  Tv,
} from 'lucide-vue-next';
import { type LifecycleTone, toneColorVar, toneSoftVar } from '@/components/primitives/types';
import type { MediaCreditResponse, MediaItemDetailResponse } from '@/api/media';
import { mediaBackdropUrl, mediaClearlogoUrl, mediaPosterUrl } from '@/lib/artwork';
import tmdbLogo from '@/assets/attributions/tmdb-blue-short.svg';
import tvdbLogo from '@/assets/attributions/tvdb.svg';
import { formatRuntime } from '@/lib/format';

const props = withDefaults(
  defineProps<{
    media: MediaItemDetailResponse;
    libraryId?: string | null;
    libraryName?: string | null;
    lifecycleTone: LifecycleTone;
    lifecycleLabel: string;
    canManage: boolean;
    canDelete?: boolean;
    readOnlyMode?: boolean;
    busyAction?: string | null;
    targetCount?: number;
    showWatchlist?: boolean;
    inWatchlist?: boolean;
    watchlistBusy?: boolean;
    canRequest?: boolean;
    requestLabel?: string | null;
    canReportIssue?: boolean;
  }>(),
  {
    libraryId: null,
    libraryName: null,
    canDelete: false,
    readOnlyMode: false,
    busyAction: null,
    targetCount: 1,
    showWatchlist: false,
    inWatchlist: false,
    watchlistBusy: false,
    canRequest: false,
    requestLabel: null,
    canReportIssue: false,
  },
);

const emit = defineEmits<{
  rescan: [];
  refreshMetadata: [];
  fixMatch: [];
  organize: [];
  edit: [];
  delete: [];
  request: [];
  reportIssue: [];
  toggleWatchlist: [];
}>();

const menuOpen = ref(false);
const menuContainerRef = ref<HTMLElement | null>(null);

function closeMenu(): void {
  menuOpen.value = false;
}

function handleDocumentClick(ev: MouseEvent): void {
  if (!menuOpen.value) return;
  if (menuContainerRef.value && !menuContainerRef.value.contains(ev.target as Node)) {
    menuOpen.value = false;
  }
}

function handleDocumentKeydown(ev: KeyboardEvent): void {
  if (menuOpen.value && ev.key === 'Escape') {
    menuOpen.value = false;
  }
}

onMounted(() => {
  document.addEventListener('click', handleDocumentClick);
  document.addEventListener('keydown', handleDocumentKeydown);
});

onBeforeUnmount(() => {
  document.removeEventListener('click', handleDocumentClick);
  document.removeEventListener('keydown', handleDocumentKeydown);
});

const effectiveCanDelete = computed(() => props.canDelete);
const isBusy = computed(() => Boolean(props.busyAction));
const clearlogoUrl = computed(() => mediaClearlogoUrl(props.media));
const clearlogoFailed = ref(false);
watch(clearlogoUrl, () => {
  clearlogoFailed.value = false;
});

const hasMetadataId = computed(() => {
  if (props.media.media_type === 'movie') {
    return props.media.external_ids.some(
      (e) => e.provider === 'tmdb_movie' && Number(e.external_id) > 0,
    );
  }
  return props.media.external_ids.some(
    (e) => (e.provider === 'tvdb' || e.provider === 'tmdb_tv') && Number(e.external_id) > 0,
  );
});

const refreshMetadataDisabledReason = computed(() => {
  if (hasMetadataId.value) return undefined;
  return props.media.media_type === 'movie'
    ? 'No TMDB ID linked — use Fix Match first'
    : 'No TVDB or TMDB ID linked — use Fix Match first';
});

const tmdbExternalUrl = computed(() => {
  const provider = props.media.media_type === 'movie' ? 'tmdb_movie' : 'tmdb_tv';
  const id = props.media.external_ids.find(
    (e) => e.provider === provider && Number(e.external_id) > 0,
  )?.external_id;
  if (!id) return null;
  const kind = props.media.media_type === 'movie' ? 'movie' : 'tv';
  return `https://www.themoviedb.org/${kind}/${encodeURIComponent(id)}`;
});

const imdbExternalUrl = computed(() => {
  const id = props.media.external_ids.find((e) => e.provider === 'imdb')?.external_id?.trim();
  if (!id) return null;
  return `https://www.imdb.com/title/${encodeURIComponent(id)}/`;
});

const hasTvdbId = computed(() =>
  props.media.external_ids.some((e) => e.provider === 'tvdb' && Number(e.external_id) > 0),
);

const hasTmdbId = computed(() => {
  const provider = props.media.media_type === 'movie' ? 'tmdb_movie' : 'tmdb_tv';
  return props.media.external_ids.some((e) => e.provider === provider && Number(e.external_id) > 0);
});

const hasTvmazeId = computed(() =>
  props.media.external_ids.some((e) => e.provider === 'tvmaze' && Number(e.external_id) > 0),
);

const showTvdbAttribution = computed(
  () => props.media.media_type !== 'movie' && hasTvdbId.value,
);

const showTmdbAttribution = computed(() => hasTmdbId.value);

const showMetadataAttribution = computed(
  () => showTvdbAttribution.value || showTmdbAttribution.value || hasTvmazeId.value,
);

function formatVoteCount(votes: number | null | undefined): string {
  if (typeof votes !== 'number' || votes <= 0) return '';
  if (votes >= 1_000_000) return `${(votes / 1_000_000).toFixed(1)}M`;
  if (votes >= 1_000) return `${(votes / 1_000).toFixed(votes >= 100_000 ? 0 : 1)}K`;
  return String(votes);
}

const mediaTypeBadge = computed(() => {
  if (props.media.media_type === 'movie') return 'MOVIE';
  if (props.media.media_type === 'anime') return 'ANIME · SERIES';
  return 'SERIES';
});

const formattedStatus = computed(() => {
  const s = props.media.status?.trim();
  if (!s) return null;
  return s.charAt(0).toUpperCase() + s.slice(1);
});

const metaTokens = computed(() => {
  const parts: string[] = [];
  if (props.media.year) parts.push(String(props.media.year));
  if (props.media.runtime_mins) parts.push(formatRuntime(props.media.runtime_mins));
  if (props.media.content_rating) parts.push(props.media.content_rating);
  if (props.media.genres?.length) {
    parts.push(
      props.media.genres
        .slice(0, 3)
        .map((g) => (typeof g === 'string' ? g : g.name))
        .filter(Boolean)
        .join(', '),
    );
  }
  if (props.media.series_details?.network_name) {
    parts.push(props.media.series_details.network_name);
  }
  if (formattedStatus.value) {
    parts.push(formattedStatus.value);
  }
  return parts;
});

const hairlineColor = computed(() => toneColorVar(props.lifecycleTone));
const badgeSoft = computed(() => toneSoftVar(props.lifecycleTone));

const allCredits = computed<MediaCreditResponse[]>(() => props.media.credits ?? []);

const leadCrewLabel = computed(() =>
  props.media.media_type === 'movie' ? 'Directed by' : 'Created by',
);

const leadCrew = computed<MediaCreditResponse[]>(() => {
  const crew = allCredits.value.filter((c) => c.credit_type === 'crew');
  if (props.media.media_type === 'movie') {
    const directors = crew.filter((c) => c.job?.toLowerCase().includes('director'));
    return (directors.length > 0 ? directors : crew).slice(0, 3);
  }
  const creators = crew.filter((c) => c.job?.toLowerCase().includes('creator'));
  if (creators.length > 0) return creators.slice(0, 3);
  const directors = crew.filter((c) => c.job?.toLowerCase().includes('director'));
  return directors.slice(0, 3);
});

function handleMenuKeydown(ev: KeyboardEvent): void {
  if (!menuOpen.value) return;
  const container = menuContainerRef.value;
  if (!container) return;
  const items = Array.from(container.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled)'));
  if (items.length === 0) return;
  const currentIdx = items.indexOf(document.activeElement as HTMLButtonElement);
  if (ev.key === 'ArrowDown') {
    ev.preventDefault();
    items[(currentIdx + 1) % items.length]?.focus();
  } else if (ev.key === 'ArrowUp') {
    ev.preventDefault();
    items[(currentIdx - 1 + items.length) % items.length]?.focus();
  } else if (ev.key === 'Home') {
    ev.preventDefault();
    items[0]?.focus();
  } else if (ev.key === 'End') {
    ev.preventDefault();
    items[items.length - 1]?.focus();
  }
}

function triggerMenuAction(action: () => void): void {
  closeMenu();
  action();
}
</script>

<template>
  <section class="relative rounded-xl border border-border bg-card shadow-xs">
    <!-- v1 Cinematic Backdrop Hero -->
    <div
      class="pointer-events-none absolute inset-0 overflow-hidden rounded-xl"
      aria-hidden="true"
    >
      <img
        v-if="mediaBackdropUrl(media, 'full')"
        :src="mediaBackdropUrl(media, 'full')!"
        alt=""
        decoding="async"
        fetchpriority="low"
        referrerpolicy="no-referrer"
        class="h-full w-full object-cover object-center opacity-35"
      />
      <div
        v-else
        class="h-full w-full opacity-35"
        style="background: radial-gradient(ellipse at 75% 20%, rgba(217, 119, 6, 0.22), transparent 60%), radial-gradient(ellipse at 20% 70%, rgba(59, 130, 246, 0.14), transparent 60%)"
      />
      <div class="absolute inset-0 hero-backdrop-scrim" />
    </div>

    <div class="relative z-10 p-4 sm:p-6 space-y-4">
      <!-- Top Row: Back link + Read-Only indicator + Utility Actions -->
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-2.5 min-w-0">
          <RouterLink
            v-if="libraryId"
            :to="`/library/${libraryId}`"
            class="inline-flex h-9 sm:h-8 items-center gap-1.5 rounded-md bg-bg/60 px-3 text-xs font-medium text-fg backdrop-blur-xs hover:bg-bg/85 transition-colors"
          >
            <ArrowLeft class="h-3.5 w-3.5" aria-hidden="true" />
            <span>{{ libraryName || 'Library' }}</span>
          </RouterLink>
          <RouterLink
            v-else
            to="/"
            class="inline-flex h-9 sm:h-8 items-center gap-1.5 rounded-md bg-bg/60 px-3 text-xs font-medium text-fg backdrop-blur-xs hover:bg-bg/85 transition-colors"
          >
            <ArrowLeft class="h-3.5 w-3.5" aria-hidden="true" />
            <span>Dashboard</span>
          </RouterLink>

          <span
            v-if="readOnlyMode"
            class="inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 border border-warn/40 bg-warn-soft text-warn font-mono text-[11px]"
          >
            <ShieldAlert class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
            <span>Read-Only Safe Mode</span>
          </span>
        </div>

        <!-- Title-Level Utility Actions (Watchlist + Report Issue + Request + library.manage gated) -->
        <div
          v-if="showWatchlist || canReportIssue || canRequest || canManage"
          class="flex flex-wrap items-center gap-1.5 shrink-0"
        >
          <button
            v-if="canReportIssue"
            type="button"
            class="inline-flex h-8 items-center gap-1.5 rounded-md border border-border/70 bg-bg/60 px-2.5 text-xs font-medium text-fg backdrop-blur-xs hover:bg-bg/85 transition-colors cursor-pointer"
            aria-label="Report an Issue"
            title="Report a playback issue"
            @click="emit('reportIssue')"
          >
            <Flag class="h-3.5 w-3.5 text-warn" />
            <span class="hidden sm:inline">Report Issue</span>
          </button>
          <button
            v-if="showWatchlist"
            type="button"
            class="inline-flex h-8 items-center gap-1.5 rounded-md border px-2.5 text-xs font-medium backdrop-blur-xs transition-colors cursor-pointer disabled:opacity-40"
            :class="
              inWatchlist
                ? 'border-accent/60 bg-accent-soft text-accent'
                : 'border-border/70 bg-bg/60 text-fg hover:bg-bg/85'
            "
            :disabled="watchlistBusy"
            :aria-pressed="inWatchlist"
            :aria-label="inWatchlist ? 'Remove from watchlist' : 'Add to watchlist'"
            @click="emit('toggleWatchlist')"
          >
            <Loader2 v-if="watchlistBusy" class="h-3.5 w-3.5 animate-spin" />
            <BookmarkCheck v-else-if="inWatchlist" class="h-3.5 w-3.5" />
            <Bookmark v-else class="h-3.5 w-3.5" />
            <span class="hidden sm:inline">{{ inWatchlist ? 'Watchlisted' : 'Watchlist' }}</span>
          </button>

          <button
            v-if="canRequest"
            type="button"
            class="inline-flex h-8 items-center gap-1.5 rounded-md bg-accent px-3 text-xs font-medium text-accent-fg hover:opacity-90 transition-opacity cursor-pointer"
            @click="emit('request')"
          >
            <Inbox class="h-3.5 w-3.5" />
            <span>{{ requestLabel || (media.media_type === 'movie' ? 'Request Version' : 'Request Seasons') }}</span>
          </button>

          <template v-if="canManage">
          <button
            type="button"
            class="inline-flex h-8 items-center gap-1.5 rounded-md border border-border/70 bg-bg/60 px-2.5 text-xs font-medium text-fg backdrop-blur-xs hover:bg-bg/85 transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
            :disabled="isBusy"
            title="Rescan disk folders"
            aria-label="Rescan disk folders"
            @click="emit('rescan')"
          >
            <Loader2 v-if="busyAction === 'rescan'" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span class="hidden sm:inline">Rescan</span>
          </button>

          <button
            type="button"
            class="inline-flex h-8 items-center gap-1.5 rounded-md border border-border/70 bg-bg/60 px-2.5 text-xs font-medium text-fg backdrop-blur-xs hover:bg-bg/85 transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
            :disabled="isBusy || Boolean(refreshMetadataDisabledReason)"
            :title="refreshMetadataDisabledReason || 'Refresh Metadata'"
            aria-label="Refresh Metadata"
            @click="emit('refreshMetadata')"
          >
            <Loader2 v-if="busyAction === 'refreshMetadata'" class="h-3.5 w-3.5 animate-spin" />
            <DownloadCloud v-else class="h-3.5 w-3.5" />
            <span class="hidden sm:inline">Refresh</span>
          </button>

          <div ref="menuContainerRef" class="relative">
            <button
              type="button"
              class="inline-flex items-center justify-center h-8 w-8 rounded-md border border-border/70 bg-bg/60 text-fg backdrop-blur-xs hover:bg-bg/85 transition-colors cursor-pointer disabled:opacity-40"
              :disabled="isBusy"
              aria-label="Title actions"
              title="Title actions"
              aria-haspopup="menu"
              :aria-expanded="menuOpen"
              @click.stop="menuOpen = !menuOpen"
            >
              <MoreHorizontal class="h-4 w-4" />
            </button>

            <Transition name="popover">
              <div
                v-if="menuOpen"
                role="menu"
                aria-label="Title actions"
                class="absolute right-0 mt-1.5 w-56 max-w-[calc(100vw-2rem)] rounded-xl border border-border bg-card shadow-lg py-1 z-30 text-xs overflow-hidden"
                @keydown="handleMenuKeydown"
              >
              <button
                v-if="targetCount > 0"
                type="button"
                role="menuitem"
                class="w-full flex items-center gap-2 px-3 py-1.5 text-left text-fg hover:bg-obi transition-colors cursor-pointer disabled:opacity-40"
                :disabled="isBusy"
                :aria-describedby="readOnlyMode ? 'media-hero-readonly-note' : undefined"
                :title="readOnlyMode ? 'Preview available; apply disabled in Read-Only Safe Mode' : undefined"
                @click="triggerMenuAction(() => emit('organize'))"
              >
                <FolderSync class="h-3.5 w-3.5 text-muted shrink-0" />
                <span>
                  {{ targetCount > 1 ? `Organize All Versions (${targetCount})` : 'Organize / Rename' }}
                </span>
              </button>

              <button
                type="button"
                role="menuitem"
                class="w-full flex items-center gap-2 px-3 py-1.5 text-left text-fg hover:bg-obi transition-colors cursor-pointer disabled:opacity-40"
                :disabled="isBusy"
                @click="triggerMenuAction(() => emit('fixMatch'))"
              >
                <Link2 class="h-3.5 w-3.5 text-muted shrink-0" />
                <span>Fix Match…</span>
              </button>

              <button
                type="button"
                role="menuitem"
                class="w-full flex items-center gap-2 px-3 py-1.5 text-left text-fg hover:bg-obi transition-colors cursor-pointer disabled:opacity-40"
                :disabled="isBusy"
                @click="triggerMenuAction(() => emit('edit'))"
              >
                <Pencil class="h-3.5 w-3.5 text-muted shrink-0" />
                <span>Edit Metadata…</span>
              </button>

              <template v-if="effectiveCanDelete">
                <div class="my-1 border-t border-border" />
                <button
                  type="button"
                  role="menuitem"
                  class="w-full flex items-center gap-2 px-3 py-1.5 text-left text-err hover:bg-err-soft transition-colors cursor-pointer disabled:opacity-40"
                  :disabled="isBusy"
                  :aria-describedby="readOnlyMode ? 'media-hero-readonly-note' : undefined"
                  :title="
                    readOnlyMode
                      ? 'Remove from library (deleting files from disk is disabled in Read-Only Safe Mode)'
                      : 'Delete title from library'
                  "
                  @click="triggerMenuAction(() => emit('delete'))"
                >
                  <Trash2 class="h-3.5 w-3.5 shrink-0" />
                  <span>Delete Title…</span>
                </button>
              </template>
              </div>
            </Transition>
          </div>
          </template>
        </div>
      </div>

      <!-- Main Hero Content: v1 Rounded Poster + Metadata -->
      <div class="flex flex-col sm:flex-row gap-4 sm:gap-6 items-start min-w-0">
        <!-- 2:3 Poster Card -->
        <div
          class="w-[112px] sm:w-[140px] shrink-0 overflow-hidden rounded-lg border border-border bg-obi shadow-md"
        >
          <div class="relative aspect-[2/3] w-full bg-obi flex items-center justify-center">
            <img
              v-if="mediaPosterUrl(media, 500)"
              :src="mediaPosterUrl(media, 500)!"
              :alt="media.title"
              decoding="async"
              fetchpriority="high"
              referrerpolicy="no-referrer"
              class="h-full w-full object-cover"
            />
            <component
              :is="media.media_type === 'movie' ? Film : Tv"
              v-else
              class="h-8 w-8 text-subtle"
              aria-hidden="true"
            />
          </div>
          <div
            class="h-[3px] w-full"
            :style="{ backgroundColor: hairlineColor }"
            aria-hidden="true"
          />
        </div>

        <!-- Text column -->
        <div class="min-w-0 flex-1 space-y-2.5">
          <!-- Status & type row -->
          <div class="flex flex-wrap items-center gap-2">
            <span
              class="rounded-full px-2.5 py-0.5 text-[11px] font-semibold border"
              :style="{
                color: hairlineColor,
                backgroundColor: badgeSoft,
                borderColor: 'var(--border)',
              }"
            >
              {{ lifecycleLabel }}
            </span>
            <span class="font-mono text-[11px] uppercase tracking-wider text-muted">
              {{ mediaTypeBadge }}
            </span>
            <template v-if="media.collection_id">
              <span class="text-subtle" aria-hidden="true">·</span>
              <RouterLink
                :to="{ path: '/collections', query: { id: String(media.collection_id) } }"
                class="inline-flex items-center gap-1 font-mono text-[11px] text-accent hover:underline transition-colors"
              >
                <Layers class="h-3 w-3 shrink-0" aria-hidden="true" />
                <span>{{ media.collection_name || 'Collection' }}</span>
              </RouterLink>
            </template>
          </div>

          <template v-if="clearlogoUrl && !clearlogoFailed">
            <img
              :src="clearlogoUrl"
              :alt="media.title"
              decoding="async"
              class="max-h-14 sm:max-h-16 w-auto max-w-[260px] sm:max-w-[340px] object-contain object-left drop-shadow-[0_1px_6px_rgba(0,0,0,0.45)]"
              @error="clearlogoFailed = true"
            />
            <h1 class="sr-only">{{ media.title }}</h1>
          </template>
          <h1 v-else class="text-xl sm:text-2xl font-semibold tracking-tight text-fg break-words">
            {{ media.title }}
          </h1>

          <!-- Metadata tokens + Inline Ratings -->
          <div
            v-if="metaTokens.length || media.imdb_rating != null || media.tmdb_rating != null || (media.ratings && media.ratings.length > 0)"
            class="font-mono text-xs text-muted tabular-nums flex flex-wrap items-center gap-x-3 gap-y-1"
          >
            <span v-if="metaTokens.length" class="inline-flex flex-wrap items-center gap-x-2">
              <template v-for="(token, idx) in metaTokens" :key="`${token}-${idx}`">
                <span v-if="idx > 0" class="text-subtle" aria-hidden="true">·</span>
                <span>{{ token }}</span>
              </template>
            </span>

            <div
              v-if="media.imdb_rating != null || media.tmdb_rating != null || (media.ratings && media.ratings.length > 0)"
              data-hero-ratings
              class="inline-flex flex-wrap items-center gap-x-3 gap-y-1"
            >
              <component
                :is="imdbExternalUrl ? 'a' : 'span'"
                v-if="media.imdb_rating != null"
                :href="imdbExternalUrl || undefined"
                :target="imdbExternalUrl ? '_blank' : undefined"
                :rel="imdbExternalUrl ? 'noopener noreferrer' : undefined"
                :title="
                  media.imdb_votes
                    ? `IMDb ${media.imdb_rating.toFixed(1)} / 10 (${media.imdb_votes.toLocaleString()} votes)`
                    : `IMDb ${media.imdb_rating.toFixed(1)} / 10`
                "
                class="inline-flex items-center gap-1 text-fg font-mono text-xs transition-colors"
                :class="imdbExternalUrl ? 'hover:underline' : ''"
              >
                <Star class="h-3 w-3 shrink-0 text-warn fill-current" aria-hidden="true" />
                <span class="font-semibold">{{ media.imdb_rating.toFixed(1) }}</span>
                <span class="text-muted">IMDb</span>
                <span v-if="media.imdb_votes" class="text-[11px] text-subtle">
                  ({{ formatVoteCount(media.imdb_votes) }})
                </span>
              </component>

              <component
                :is="tmdbExternalUrl ? 'a' : 'span'"
                v-if="media.tmdb_rating != null"
                :href="tmdbExternalUrl || undefined"
                :target="tmdbExternalUrl ? '_blank' : undefined"
                :rel="tmdbExternalUrl ? 'noopener noreferrer' : undefined"
                :title="
                  media.tmdb_votes
                    ? `TMDB ${media.tmdb_rating.toFixed(1)} / 10 (${media.tmdb_votes.toLocaleString()} votes)`
                    : `TMDB ${media.tmdb_rating.toFixed(1)} / 10`
                "
                class="inline-flex items-center gap-1 text-fg font-mono text-xs transition-colors"
                :class="tmdbExternalUrl ? 'hover:underline' : ''"
              >
                <Star class="h-3 w-3 shrink-0 text-accent fill-current" aria-hidden="true" />
                <span class="font-semibold">{{ media.tmdb_rating.toFixed(1) }}</span>
                <span class="text-muted">TMDB</span>
                <span v-if="media.tmdb_votes" class="text-[11px] text-subtle">
                  ({{ formatVoteCount(media.tmdb_votes) }})
                </span>
              </component>

              <template v-for="r in media.ratings ?? []" :key="r.source">
                <span
                  :title="`${r.source} (${r.normalized_score}/100${r.votes ? `, ${r.votes.toLocaleString()} votes` : ''})`"
                  class="inline-flex items-center gap-1 text-fg font-mono text-xs"
                >
                  <span class="font-semibold">
                    {{
                      r.source === 'rt_critics' || r.source === 'rt_audience' || r.source === 'trakt' || r.source === 'mdblist'
                        ? `${Math.round(r.score)}%`
                        : r.source === 'metacritic'
                          ? `${Math.round(r.score)}`
                          : r.score.toFixed(1)
                    }}
                  </span>
                  <span class="text-muted">
                    {{
                      r.source === 'rt_critics'
                        ? 'RT'
                        : r.source === 'rt_audience'
                          ? 'Audience'
                          : r.source === 'metacritic'
                            ? 'MC'
                            : r.source === 'letterboxd'
                              ? 'LB'
                              : r.source === 'trakt'
                                ? 'Trakt'
                                : r.source === 'mal'
                                  ? 'MAL'
                                  : r.source === 'rogerebert'
                                    ? 'Ebert'
                                    : 'MDBList'
                    }}
                  </span>
                </span>
              </template>
            </div>
          </div>

          <p
            v-if="media.overview"
            class="text-sm text-muted leading-relaxed max-w-[68ch] break-words"
          >
            {{ media.overview }}
          </p>

          <!-- Quiet Plain-Text Lead Crew Line (Full Cast & Crew lives once in MediaCreditsStrip) -->
          <div
            v-if="leadCrew.length > 0"
            class="pt-0.5 text-xs text-muted flex flex-wrap items-center gap-x-1"
          >
            <span>{{ leadCrewLabel }}</span>
            <template v-for="(person, idx) in leadCrew" :key="`crew-${person.tmdb_person_id}`">
              <span v-if="idx > 0" aria-hidden="true">,</span>
              <RouterLink
                :to="`/person/${person.tmdb_person_id}`"
                :title="person.job ? `${person.name} (${person.job})` : person.name"
                class="font-medium text-fg hover:underline transition-colors"
              >
                {{ person.name }}
              </RouterLink>
            </template>
          </div>

          <!-- End-User Metadata Provider Attribution (TheTVDB / TMDB / TVMaze) -->
          <div
            v-if="showMetadataAttribution"
            data-hero-attribution
            class="pt-1 text-[11px] text-muted flex flex-wrap items-center gap-x-2 gap-y-1"
          >
            <span>Metadata provided by</span>
            <a
              v-if="showTvdbAttribution"
              href="https://thetvdb.com/"
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex items-center gap-1.5 text-fg/90 hover:text-fg hover:underline transition-colors"
              title="Metadata provided by TheTVDB.com — please consider adding missing information or subscribing"
            >
              <img :src="tvdbLogo" alt="" class="h-3.5 w-3.5 rounded-[2px] shrink-0" aria-hidden="true" />
              <span>TheTVDB.com</span>
            </a>
            <span
              v-if="showTvdbAttribution && showTmdbAttribution"
              class="text-subtle"
              aria-hidden="true"
            >·</span>
            <a
              v-if="showTmdbAttribution"
              href="https://www.themoviedb.org/"
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex items-center gap-1.5 text-fg/90 hover:text-fg hover:underline transition-colors"
              title="This product uses the TMDB API but is not endorsed or certified by TMDB"
              aria-label="TMDB"
            >
              <img :src="tmdbLogo" alt="TMDB" class="h-2.5 w-auto shrink-0" />
            </a>
            <span
              v-if="(showTvdbAttribution || showTmdbAttribution) && hasTvmazeId"
              class="text-subtle"
              aria-hidden="true"
            >·</span>
            <a
              v-if="hasTvmazeId"
              href="https://www.tvmaze.com/"
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex items-center text-fg/90 hover:text-fg hover:underline transition-colors"
              title="Schedule and network metadata provided by TVMaze under CC BY-SA 4.0"
            >
              TVMaze
            </a>
          </div>
        </div>
      </div>

      <p
        v-if="readOnlyMode"
        id="media-hero-readonly-note"
        class="text-xs text-warn font-mono"
      >
        Read-Only Safe Mode: disk writes are disabled; DB-only actions and rename previews remain available.
      </p>
    </div>
  </section>
</template>

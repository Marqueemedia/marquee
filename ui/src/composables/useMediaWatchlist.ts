/**
 * Composable for personal Watchlist membership & optimistic toggle on `MediaDetailView.vue`.
 *
 * Owns `mediaTmdbId` derivation, `listWatchlist` membership lookup guarded by a sequence counter,
 * and optimistic `addWatchlistItem` / `removeWatchlistItem` toggling with rollback on error.
 */
import { computed, ref, watch, type Ref } from 'vue';
import type { MediaItemDetailResponse } from '@/api/media';
import { addWatchlistItem, listWatchlist, removeWatchlistItem } from '@/api/watchlist';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useToastStore } from '@/stores/toasts';

function normalizeWatchlistMediaType(mediaType: 'movie' | 'series' | 'anime'): 'movie' | 'series' {
  return mediaType === 'movie' ? 'movie' : 'series';
}

export function useMediaWatchlist(media: Ref<MediaItemDetailResponse | null>) {
  const auth = useAuthStore();
  const toasts = useToastStore();

  const inWatchlist = ref(false);
  const watchlistBusy = ref(false);
  const matchedWatchlistMediaType = ref<'movie' | 'series' | 'anime' | null>(null);
  let watchlistSeq = 0;

  const mediaTmdbId = computed<number | null>(() => {
    if (!media.value) return null;
    const provider = media.value.media_type === 'movie' ? 'tmdb_movie' : 'tmdb_tv';
    const raw = media.value.external_ids.find((e) => e.provider === provider)?.external_id;
    const parsed = raw ? Number(raw) : NaN;
    return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
  });

  watch(
    () => [media.value?.id, mediaTmdbId.value] as const,
    async ([, tmdbId]) => {
      const seq = ++watchlistSeq;
      inWatchlist.value = false;
      matchedWatchlistMediaType.value = null;
      const currentMedia = media.value;
      if (!currentMedia || !tmdbId) return;
      const targetType = normalizeWatchlistMediaType(currentMedia.media_type);
      try {
        const wl = await listWatchlist({ page: 1, page_size: 200 });
        if (seq !== watchlistSeq) return;
        const matched = wl.items.find(
          (item) =>
            normalizeWatchlistMediaType(item.media_type) === targetType && item.tmdb_id === tmdbId,
        );
        inWatchlist.value = Boolean(matched);
        matchedWatchlistMediaType.value = matched?.media_type ?? null;
      } catch {
        if (seq !== watchlistSeq) return;
        inWatchlist.value = false;
        matchedWatchlistMediaType.value = null;
      }
    },
    { immediate: true },
  );

  async function handleToggleWatchlist(): Promise<void> {
    if (!auth.canWriteWatchlist || !media.value || !mediaTmdbId.value || watchlistBusy.value) return;
    const capturedMediaId = media.value.id;
    const seq = ++watchlistSeq;
    const prevVal = inWatchlist.value;
    const prevMatchedType = matchedWatchlistMediaType.value;
    const nextVal = !prevVal;
    const title = media.value.title;
    const canonicalType = normalizeWatchlistMediaType(media.value.media_type);
    inWatchlist.value = nextVal;
    watchlistBusy.value = true;
    try {
      if (nextVal) {
        await addWatchlistItem({
          media_type: canonicalType,
          tmdb_id: mediaTmdbId.value,
          title,
          year: media.value.year ?? null,
          poster_url: media.value.poster_url ?? null,
        });
        if (seq !== watchlistSeq || media.value?.id !== capturedMediaId) return;
        matchedWatchlistMediaType.value = canonicalType;
        toasts.success('Added to Watchlist', title);
      } else {
        await removeWatchlistItem(prevMatchedType ?? canonicalType, mediaTmdbId.value);
        if (seq !== watchlistSeq || media.value?.id !== capturedMediaId) return;
        matchedWatchlistMediaType.value = null;
        toasts.info('Removed from Watchlist', title);
      }
    } catch (err) {
      if (seq === watchlistSeq && media.value?.id === capturedMediaId) {
        inWatchlist.value = prevVal;
        matchedWatchlistMediaType.value = prevMatchedType;
      }
      toasts.error('Watchlist update failed', errorMessage(err, 'Could not update watchlist.'));
    } finally {
      watchlistBusy.value = false;
    }
  }

  return {
    mediaTmdbId,
    inWatchlist,
    watchlistBusy,
    handleToggleWatchlist,
  };
}

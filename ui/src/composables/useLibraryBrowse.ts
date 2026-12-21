/**
 * Composable for paginated library and virtual-library browsing with infinite scroll and SSE refresh.
 *
 * Owns `browseLibrary` fetching with `AbortController` cancellation, `IntersectionObserver` sentinel
 * loading, facet/scrubber state, duplicate-target deduplication, and debounced SSE updates.
 */
import { nextTick, onUnmounted, ref, shallowRef, watch, type ComputedRef, type Ref } from 'vue';
import { useDebounceFn } from '@vueuse/core';
import {
  browseLibrary,
  type BrowseFacetsResponse,
  type BrowseTargetCardResponse,
  type ScrubberBucketResponse,
} from '@/api/libraries';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';

export interface UseLibraryBrowseOptions {
  buildBrowseQuery: (targetPage: number) => Parameters<typeof browseLibrary>[0];
  yearRangeInvalid: ComputedRef<boolean>;
  activeScanJobId: Ref<string | null>;
  activeLibraryScan: ComputedRef<unknown>;
  scanNotice: Ref<string>;
  onFirstPageLoaded: (res: { items: BrowseTargetCardResponse[]; has_more: boolean }) => void;
}

export const LIBRARY_SCROLL_ROOT_MARGIN = '0px 0px 1400px 0px';

export function useLibraryBrowse(opts: UseLibraryBrowseOptions) {
  const items = shallowRef<BrowseTargetCardResponse[]>([]);
  const total = ref(0);
  const totalSizeBytes = ref<number | null>(null);
  const totalMissingCount = ref<number | null>(null);
  const page = ref(1);
  const hasMore = ref(false);
  const facets = shallowRef<BrowseFacetsResponse | null>(null);
  const scrubber = shallowRef<ScrubberBucketResponse[]>([]);
  const loading = ref(false);
  const loadingMore = ref(false);
  const errorMsg = ref('');
  const loadMoreError = ref('');
  const loadMoreSentinelRef = ref<HTMLElement | null>(null);

  let activeAbort: AbortController | null = null;
  let loadMoreObserver: IntersectionObserver | null = null;
  let seenTargetIds = new Set<string>();

  function canAutoLoadMore(): boolean {
    return (
      hasMore.value &&
      !loading.value &&
      !loadingMore.value &&
      !loadMoreError.value &&
      !opts.yearRangeInvalid.value &&
      items.value.length > 0
    );
  }

  function disconnectLoadMoreObserver(): void {
    if (loadMoreObserver) {
      loadMoreObserver.disconnect();
      loadMoreObserver = null;
    }
  }

  function observeLoadMoreSentinel(): void {
    disconnectLoadMoreObserver();
    const el = loadMoreSentinelRef.value;
    if (!el || typeof IntersectionObserver === 'undefined') return;
    loadMoreObserver = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting) && canAutoLoadMore()) {
          void fetchBrowse(true);
        }
      },
      {
        root: null,
        rootMargin: LIBRARY_SCROLL_ROOT_MARGIN,
        threshold: 0,
      },
    );
    loadMoreObserver.observe(el);
  }

  async function fetchBrowse(append = false): Promise<void> {
    if (opts.yearRangeInvalid.value) return;
    if (append && (loading.value || loadingMore.value || !hasMore.value)) return;
    if (activeAbort) activeAbort.abort();
    const controller = new AbortController();
    activeAbort = controller;

    const hadSentinelBefore = loadMoreSentinelRef.value !== null;
    const targetPage = append ? page.value + 1 : 1;
    if (append) {
      loadingMore.value = true;
      loadMoreError.value = '';
    } else {
      loading.value = true;
      loadingMore.value = false;
      errorMsg.value = '';
      loadMoreError.value = '';
    }

    try {
      const res = await browseLibrary(opts.buildBrowseQuery(targetPage), controller.signal);
      if (controller.signal.aborted) return;
      page.value = res.page;
      total.value = res.total;
      totalSizeBytes.value = typeof res.total_size_bytes === 'number' ? res.total_size_bytes : null;
      totalMissingCount.value = typeof res.missing_count === 'number' ? res.missing_count : null;
      hasMore.value = res.has_more;
      if (append) {
        const fresh: BrowseTargetCardResponse[] = [];
        for (const card of res.items) {
          const id = String(card.version_target_id);
          if (!seenTargetIds.has(id)) {
            seenTargetIds.add(id);
            fresh.push(card);
          }
        }
        if (fresh.length > 0) {
          items.value = [...items.value, ...fresh];
        }
        if (res.items.length === 0) {
          hasMore.value = false;
        }
      } else {
        seenTargetIds = new Set(res.items.map((c) => String(c.version_target_id)));
        items.value = res.items;
        facets.value = res.facets ?? null;
        scrubber.value = res.scrubber ?? [];
        opts.onFirstPageLoaded(res);
      }
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') return;
      const message =
        err instanceof ApiClientError ? err.message : 'Unable to load library titles.';
      if (append) {
        loadMoreError.value = message;
      } else {
        errorMsg.value = message;
      }
    } finally {
      if (!controller.signal.aborted) {
        loading.value = false;
        loadingMore.value = false;
        if (hadSentinelBefore && hasMore.value && !loadMoreError.value && items.value.length > 0) {
          void nextTick(() => {
            if (loadMoreObserver && loadMoreSentinelRef.value) {
              loadMoreObserver.unobserve(loadMoreSentinelRef.value);
              loadMoreObserver.observe(loadMoreSentinelRef.value);
            }
          });
        }
      }
    }
  }

  const scheduleSseRefresh = useDebounceFn(() => {
    void fetchBrowse(false);
  }, 350);

  useSseEvent('job.completed', (ev) => {
    const isOurJob = opts.activeScanJobId.value && String(ev.job_id) === opts.activeScanJobId.value;
    if (isOurJob) {
      opts.activeScanJobId.value = null;
      opts.scanNotice.value = '';
      void fetchBrowse(false);
    } else if (ev.kind.includes('scan') || ev.kind.includes('rescan')) {
      if (!opts.activeLibraryScan.value) {
        opts.scanNotice.value = '';
      }
      scheduleSseRefresh();
    }
  });

  useSseEvent('job.failed', (ev) => {
    const isOurJob = opts.activeScanJobId.value && String(ev.job_id) === opts.activeScanJobId.value;
    if (isOurJob) {
      opts.activeScanJobId.value = null;
      opts.scanNotice.value = '';
      errorMsg.value = ev.error ? `Library scan failed: ${ev.error}` : 'Library scan failed.';
    }
  });

  useSseEvent('media.updated', () => scheduleSseRefresh());
  useSseEvent('download.imported', () => scheduleSseRefresh());
  useSseEvent('system.resync', () => scheduleSseRefresh());

  watch(loadMoreSentinelRef, () => {
    observeLoadMoreSentinel();
  });

  onUnmounted(() => {
    disconnectLoadMoreObserver();
    if (activeAbort) activeAbort.abort();
  });

  return {
    items,
    total,
    totalSizeBytes,
    totalMissingCount,
    page,
    hasMore,
    facets,
    scrubber,
    loading,
    loadingMore,
    errorMsg,
    loadMoreError,
    loadMoreSentinelRef,
    canAutoLoadMore,
    fetchBrowse,
  };
}

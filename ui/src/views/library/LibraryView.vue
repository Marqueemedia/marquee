<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import { RouterLink, useRoute, useRouter } from 'vue-router';
import { onKeyStroke, useDebounceFn, useMediaQuery, useStorage } from '@vueuse/core';
import {
  ArrowDown,
  ArrowUp,
  CheckSquare,
  Columns2,
  Grid3x3,
  LayoutList,
  List,
  Loader2,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Table2,
  X,
} from 'lucide-vue-next';
import LibraryQuickInspector from '@/components/library/LibraryQuickInspector.vue';
import LibraryScrubber from '@/components/library/LibraryScrubber.vue';
import MassEditModal from '@/components/library/MassEditModal.vue';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import CommandBar from '@/components/primitives/CommandBar.vue';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import type { CommandMetric, LifecycleTone, ObiVersionChip } from '@/components/primitives/types';
import {
  browseLibrary,
  scanLibrary,
  type BrowseFacetsResponse,
  type BrowseTargetCardResponse,
  type ScrubberBucketResponse,
} from '@/api/libraries';
import { listGenres, type GenreResponse, type MediaType } from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { listTags, type TagResponse } from '@/api/tags';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatNumber } from '@/lib/format';
import { qualityProfileOptionLabel } from '@/lib/quality';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';

const props = withDefaults(
  defineProps<{
    libraryId?: string | null;
    virtualLibraryId?: string | null;
  }>(),
  { libraryId: null, virtualLibraryId: null },
);

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const jobs = useJobsStore();
const shell = useShellStore();
const isDesktopViewport = useMediaQuery('(min-width: 768px)');
const isLgViewport = useMediaQuery('(min-width: 1024px)');

type ViewMode = 'shelf' | 'overview' | 'ledger' | 'compact' | 'split';
type QuickStatus = 'all' | 'available' | 'upgrades' | 'missing' | 'unmonitored';

const viewMode = useStorage<ViewMode>('marquee.v2.library.viewMode', 'shelf');
const density = useStorage<1 | 2 | 3>('marquee.v2.library.density', 2);
const showScrubber = useStorage<boolean>('marquee.v2.library.scrubber', true);

const PAGE_SIZE = 60;

function queryStr(key: string): string {
  const v = route.query[key];
  return typeof v === 'string' ? v : Array.isArray(v) && typeof v[0] === 'string' ? v[0] : '';
}

const VALID_QUICK_STATUS: readonly QuickStatus[] = ['all', 'available', 'upgrades', 'missing', 'unmonitored'];
const VALID_SORT_BY = ['sort_title', 'year', 'added', 'size'] as const;
type SortByKey = (typeof VALID_SORT_BY)[number];
const VALID_MEDIA_TYPES: readonly MediaType[] = ['movie', 'series', 'anime'];

function initialQuickStatus(): QuickStatus {
  const raw = queryStr('qs') as QuickStatus;
  return VALID_QUICK_STATUS.includes(raw) ? raw : 'all';
}

function initialSortBy(): SortByKey {
  const raw = queryStr('sort') as SortByKey;
  return (VALID_SORT_BY as readonly string[]).includes(raw) ? raw : 'sort_title';
}

function initialMediaType(): '' | MediaType {
  const raw = queryStr('type') as MediaType;
  return VALID_MEDIA_TYPES.includes(raw) ? raw : '';
}

// Filters & sort (hydrated from URL query for Back-navigation preservation)
const searchText = ref(queryStr('q'));
const debouncedSearch = ref(searchText.value);
const quickStatus = ref<QuickStatus>(initialQuickStatus());
const filterProfileId = ref(queryStr('profile'));
const filterResolution = ref(queryStr('res'));
const filterHdr = ref(queryStr('hdr'));
const filterGenreId = ref(queryStr('genre'));
const filterTagId = ref(queryStr('tag'));
const filterStatus = ref(queryStr('status'));
const filterMediaType = ref<'' | MediaType>(initialMediaType());
const filterYearMin = ref(queryStr('ymin'));
const filterYearMax = ref(queryStr('ymax'));
const debouncedYearMin = ref(filterYearMin.value);
const debouncedYearMax = ref(filterYearMax.value);
const startsWith = ref<string | null>(queryStr('letter') || null);
const sortBy = ref<SortByKey>(initialSortBy());
const sortDir = ref<'asc' | 'desc'>(queryStr('dir') === 'desc' ? 'desc' : 'asc');

// Data
const items = ref<BrowseTargetCardResponse[]>([]);
const total = ref(0);
const totalSizeBytes = ref<number | null>(null);
const totalMissingCount = ref<number | null>(null);
const page = ref(1);
const hasMore = ref(false);
const facets = ref<BrowseFacetsResponse | null>(null);
const scrubber = ref<ScrubberBucketResponse[]>([]);
const loading = ref(false);
const loadingMore = ref(false);
const errorMsg = ref('');
const loadMoreError = ref('');
const loadMoreSentinelRef = ref<HTMLElement | null>(null);

// Filter metadata
const profiles = ref<QualityProfileResponse[]>([]);
const genres = ref<GenreResponse[]>([]);
const tags = ref<TagResponse[]>([]);

// Inspector, selection & modals
const inspectedCard = ref<BrowseTargetCardResponse | null>(null);
const selectMode = ref(false);
const selectedIds = ref<Set<string>>(new Set());
const addModalOpen = ref(false);
const massEditOpen = ref(false);
const scanning = ref(false);
const scanNotice = ref('');
const activeScanJobId = ref<string | null>(null);

let activeAbort: AbortController | null = null;
let loadMoreObserver: IntersectionObserver | null = null;

function canAutoLoadMore(): boolean {
  return (
    hasMore.value &&
    !loading.value &&
    !loadingMore.value &&
    !loadMoreError.value &&
    !yearRangeInvalid.value &&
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
      rootMargin: '0px 0px 400px 0px',
      threshold: 0,
    },
  );
  loadMoreObserver.observe(el);
}

function setViewMode(mode: ViewMode): void {
  viewMode.value = mode;
  if (mode === 'split') {
    if (isLgViewport.value) {
      if (!inspectedCard.value && items.value.length > 0) {
        inspectedCard.value = items.value[0] ?? null;
      }
    } else {
      inspectedCard.value = null;
    }
  } else {
    // Never pop open the slide-up overlay modal just from switching views.
    inspectedCard.value = null;
  }
}

function openCard(card: BrowseTargetCardResponse): void {
  if (isDesktopViewport.value) {
    void router.push(`/media/${card.media_item_id}?target=${card.version_target_id}`);
    return;
  }
  inspectedCard.value = card;
}

watch(isDesktopViewport, (desktop) => {
  if (desktop && viewMode.value !== 'split') {
    inspectedCard.value = null;
  }
});

const showOverlayInspector = computed(() => {
  if (!inspectedCard.value) return false;
  if (viewMode.value === 'split') return !isLgViewport.value;
  return !isDesktopViewport.value;
});

const canManage = computed(() => auth.hasPermission('library.manage'));
const canDelete = computed(() => auth.hasPermission('library.delete'));
const canGrab = computed(() => auth.hasPermission('queue.manage'));
const readOnlyMode = computed(() => auth.readOnlyMode);
const recycleBinPath = computed(() => auth.recycleBinPath);

const currentLibrary = computed(() =>
  props.libraryId
    ? shell.libraries.find((l) => String(l.id) === props.libraryId) ?? null
    : null,
);

const currentVirtualLibrary = computed(() =>
  props.virtualLibraryId
    ? shell.virtualLibraries.find((v) => String(v.id) === props.virtualLibraryId) ?? null
    : null,
);

const isDisabledVirtualLibrary = computed(
  () => currentVirtualLibrary.value !== null && !currentVirtualLibrary.value.enabled,
);

const activeLibraryScan = computed(() => {
  if (activeScanJobId.value) {
    const tracked = jobs.get(activeScanJobId.value);
    if (tracked && tracked.state === 'running') return tracked;
  }
  return props.libraryId ? jobs.activeScanForLibrary(props.libraryId) : null;
});

const profileNames = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const p of profiles.value) map[String(p.id)] = p.name;
  return map;
});

const libraryNames = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const l of shell.libraries) map[String(l.id)] = l.name;
  return map;
});

const yearRangeInvalid = computed(() => {
  const yMin = filterYearMin.value.trim() ? Number(filterYearMin.value) : null;
  const yMax = filterYearMax.value.trim() ? Number(filterYearMax.value) : null;
  return (
    yMin !== null &&
    yMax !== null &&
    Number.isFinite(yMin) &&
    Number.isFinite(yMax) &&
    yMin > yMax
  );
});

const secondaryFilterCount = computed(() => {
  let n = 0;
  if (filterProfileId.value) n++;
  if (filterResolution.value) n++;
  if (filterHdr.value) n++;
  if (filterGenreId.value) n++;
  if (filterTagId.value) n++;
  if (filterStatus.value) n++;
  if (filterMediaType.value) n++;
  if (filterYearMin.value.trim()) n++;
  if (filterYearMax.value.trim()) n++;
  if (startsWith.value) n++;
  return n;
});

const hasAnyFilter = computed(
  () =>
    Boolean(debouncedSearch.value.trim()) ||
    quickStatus.value !== 'all' ||
    secondaryFilterCount.value > 0,
);

const showStatusFilter = computed(
  () => (facets.value?.statuses?.length ?? 0) > 1 || Boolean(filterStatus.value),
);

const showMediaTypeFilter = computed(
  () => !props.libraryId && ((facets.value?.media_types?.length ?? 0) > 1 || Boolean(filterMediaType.value)),
);

const effectiveSizeBytes = computed(() =>
  totalSizeBytes.value !== null
    ? totalSizeBytes.value
    : items.value.reduce((acc, c) => acc + (c.total_size_bytes || 0), 0),
);

function isCardMissing(c: BrowseTargetCardResponse): boolean {
  return (
    c.monitored &&
    (c.missing_monitored_count > 0 || (c.file_count === 0 && c.monitored_episode_count === 0))
  );
}

const effectiveMissingCount = computed(() =>
  totalMissingCount.value !== null
    ? totalMissingCount.value
    : items.value.filter((c) => isCardMissing(c)).length,
);

const commandMetrics = computed<CommandMetric[]>(() => {
  const m: CommandMetric[] = [
    { label: `${formatNumber(total.value)} titles` },
  ];
  if (effectiveSizeBytes.value > 0) {
    m.push({ label: formatBytes(effectiveSizeBytes.value) });
  }
  if (effectiveMissingCount.value > 0) {
    m.push({ label: `${formatNumber(effectiveMissingCount.value)} missing`, tone: 'err' });
  }
  return m;
});

const shelfGridClass = computed(() => {
  if (density.value === 1) {
    return 'grid-cols-4 gap-1.5 sm:grid-cols-5 md:grid-cols-6 lg:grid-cols-7 xl:grid-cols-8 sm:gap-2.5';
  }
  if (density.value === 3) {
    return 'grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6 sm:gap-4';
  }
  return 'grid-cols-3 gap-2 sm:grid-cols-4 md:grid-cols-5 lg:grid-cols-6 xl:grid-cols-7 sm:gap-3';
});

function cardTone(c: BrowseTargetCardResponse): LifecycleTone {
  if (!c.monitored) return 'muted';
  if (c.cutoff_met) return 'ok';
  if (isCardMissing(c)) return 'err';
  if (c.file_count > 0) return 'warn';
  return 'muted';
}

function cardStatusLabel(c: BrowseTargetCardResponse): string {
  if (!c.monitored) return 'Unmonitored';
  if (c.cutoff_met) return 'Cutoff Met';
  if (isCardMissing(c)) {
    return c.media_type !== 'movie' && c.missing_monitored_count > 0
      ? `Missing (${c.missing_monitored_count})`
      : 'Missing';
  }
  if (c.file_count > 0) return 'Upgrade';
  return 'Unaired';
}

function cardVersions(c: BrowseTargetCardResponse): ObiVersionChip[] {
  const chips: ObiVersionChip[] = [];
  if (!props.libraryId) {
    const libName = libraryNames.value[String(c.library_id)];
    if (libName) {
      chips.push({ label: libName, status: 'accent' });
    }
  }
  if (c.best_resolution) {
    chips.push({
      label: c.best_hdr ? `${c.best_resolution} ${c.best_hdr}` : c.best_resolution,
      status: c.cutoff_met ? 'ok' : isCardMissing(c) ? 'err' : 'warn',
    });
  } else if (isCardMissing(c)) {
    chips.push({ label: 'Wanted', status: 'err' });
  }
  if (
    c.label &&
    c.label.toLowerCase() !== 'default' &&
    (!libraryNames.value[String(c.library_id)] ||
      c.label.toLowerCase() !== libraryNames.value[String(c.library_id)]?.toLowerCase())
  ) {
    chips.push({ label: c.label, status: 'muted' });
  }
  return chips;
}

function cardProgress(c: BrowseTargetCardResponse): string | null {
  if (c.media_type === 'movie' || c.monitored_episode_count <= 0) return null;
  return `${c.available_episode_count}/${c.monitored_episode_count}`;
}

function buildBrowseQuery(targetPage: number) {
  let monitored: boolean | undefined;
  let has_file: boolean | undefined;
  let wanted_missing: boolean | undefined;
  let wanted_cutoff: boolean | undefined;
  if (quickStatus.value === 'available') has_file = true;
  else if (quickStatus.value === 'upgrades') {
    wanted_cutoff = true;
  } else if (quickStatus.value === 'missing') {
    wanted_missing = true;
  } else if (quickStatus.value === 'unmonitored') {
    monitored = false;
  }

  const yMin = debouncedYearMin.value.trim() ? Number(debouncedYearMin.value) : undefined;
  const yMax = debouncedYearMax.value.trim() ? Number(debouncedYearMax.value) : undefined;
  const validRange =
    !(yMin !== undefined && yMax !== undefined && Number.isFinite(yMin) && Number.isFinite(yMax) && yMin > yMax);

  return {
    library_id: props.libraryId ? Number(props.libraryId) : undefined,
    virtual_library_id: props.virtualLibraryId ? Number(props.virtualLibraryId) : undefined,
    media_type: filterMediaType.value || undefined,
    search: debouncedSearch.value.trim() || undefined,
    monitored,
    has_file,
    wanted_missing,
    wanted_cutoff,
    status: filterStatus.value || undefined,
    quality_profile_id: filterProfileId.value ? Number(filterProfileId.value) : undefined,
    resolution: filterResolution.value || undefined,
    hdr: filterHdr.value || undefined,
    genre_id: filterGenreId.value ? Number(filterGenreId.value) : undefined,
    tag_id: filterTagId.value ? Number(filterTagId.value) : undefined,
    year_min: validRange && Number.isFinite(yMin) ? yMin : undefined,
    year_max: validRange && Number.isFinite(yMax) ? yMax : undefined,
    starts_with: startsWith.value ?? undefined,
    sort_by: sortBy.value,
    sort_dir: sortDir.value,
    page: targetPage,
    page_size: PAGE_SIZE,
    include_facets: targetPage === 1,
    include_scrubber: targetPage === 1 && sortBy.value === 'sort_title',
  };
}

function syncQueryParams(): void {
  const nextQuery: Record<string, string> = {};
  if (debouncedSearch.value.trim()) nextQuery.q = debouncedSearch.value.trim();
  if (quickStatus.value !== 'all') nextQuery.qs = quickStatus.value;
  if (filterProfileId.value) nextQuery.profile = filterProfileId.value;
  if (filterResolution.value) nextQuery.res = filterResolution.value;
  if (filterHdr.value) nextQuery.hdr = filterHdr.value;
  if (filterGenreId.value) nextQuery.genre = filterGenreId.value;
  if (filterTagId.value) nextQuery.tag = filterTagId.value;
  if (filterStatus.value) nextQuery.status = filterStatus.value;
  if (filterMediaType.value) nextQuery.type = filterMediaType.value;
  if (debouncedYearMin.value.trim()) nextQuery.ymin = debouncedYearMin.value.trim();
  if (debouncedYearMax.value.trim()) nextQuery.ymax = debouncedYearMax.value.trim();
  if (startsWith.value) nextQuery.letter = startsWith.value;
  if (sortBy.value !== 'sort_title') nextQuery.sort = sortBy.value;
  if (sortDir.value !== 'asc') nextQuery.dir = sortDir.value;

  const currentKeys = Object.keys(route.query).filter((k) => route.query[k] !== undefined);
  const nextKeys = Object.keys(nextQuery);
  const same =
    currentKeys.length === nextKeys.length &&
    nextKeys.every((k) => String(route.query[k] ?? '') === nextQuery[k]);
  if (!same) {
    void router.replace({ query: nextQuery });
  }
}

async function fetchBrowse(append = false): Promise<void> {
  if (yearRangeInvalid.value) return;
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
    const res = await browseLibrary(buildBrowseQuery(targetPage), controller.signal);
    if (controller.signal.aborted) return;
    page.value = res.page;
    total.value = res.total;
    totalSizeBytes.value = typeof res.total_size_bytes === 'number' ? res.total_size_bytes : null;
    totalMissingCount.value = typeof res.missing_count === 'number' ? res.missing_count : null;
    hasMore.value = res.has_more;
    if (append) {
      const seen = new Set(items.value.map((c) => String(c.version_target_id)));
      const fresh = res.items.filter((c) => !seen.has(String(c.version_target_id)));
      if (fresh.length > 0) {
        items.value = [...items.value, ...fresh];
      }
      if (res.items.length === 0) {
        hasMore.value = false;
      }
    } else {
      items.value = res.items;
      facets.value = res.facets ?? null;
      scrubber.value = res.scrubber ?? [];
      if (inspectedCard.value) {
        const refreshed = res.items.find(
          (c) => String(c.version_target_id) === String(inspectedCard.value?.version_target_id),
        );
        if (refreshed) {
          inspectedCard.value = refreshed;
        } else if (viewMode.value === 'split' && isLgViewport.value) {
          inspectedCard.value = res.items[0] ?? null;
        } else {
          inspectedCard.value = null;
        }
      } else if (viewMode.value === 'split' && isLgViewport.value && res.items.length > 0) {
        inspectedCard.value = res.items[0] ?? null;
      }
      if (selectMode.value && selectedIds.value.size > 0 && !res.has_more) {
        const present = new Set(res.items.map((i) => String(i.version_target_id)));
        const pruned = new Set([...selectedIds.value].filter((id) => present.has(id)));
        if (pruned.size !== selectedIds.value.size) {
          selectedIds.value = pruned;
        }
      }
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

const scheduleSearch = useDebounceFn((val: string) => {
  debouncedSearch.value = val;
}, 140);

const scheduleYearMin = useDebounceFn((val: string) => {
  debouncedYearMin.value = val;
}, 250);

const scheduleYearMax = useDebounceFn((val: string) => {
  debouncedYearMax.value = val;
}, 250);

watch(searchText, (val) => {
  scheduleSearch(val);
});

watch(filterYearMin, (val) => {
  scheduleYearMin(val);
});

watch(filterYearMax, (val) => {
  scheduleYearMax(val);
});

watch(sortBy, (next) => {
  if (next !== 'sort_title' && startsWith.value) {
    startsWith.value = null;
  }
});

watch(
  [
    () => props.libraryId,
    () => props.virtualLibraryId,
    debouncedSearch,
    quickStatus,
    filterProfileId,
    filterResolution,
    filterHdr,
    filterGenreId,
    filterTagId,
    filterStatus,
    filterMediaType,
    debouncedYearMin,
    debouncedYearMax,
    startsWith,
    sortBy,
    sortDir,
  ],
  () => {
    syncQueryParams();
    void fetchBrowse(false);
  },
  { immediate: true },
);

watch(
  () => [props.libraryId, props.virtualLibraryId],
  () => {
    inspectedCard.value = null;
    selectedIds.value = new Set();
    selectMode.value = false;
    startsWith.value = null;
    activeScanJobId.value = null;
    scanNotice.value = '';
  },
);

function resetFilters(): void {
  searchText.value = '';
  debouncedSearch.value = '';
  quickStatus.value = 'all';
  filterProfileId.value = '';
  filterResolution.value = '';
  filterHdr.value = '';
  filterGenreId.value = '';
  filterTagId.value = '';
  filterStatus.value = '';
  filterMediaType.value = '';
  filterYearMin.value = '';
  filterYearMax.value = '';
  debouncedYearMin.value = '';
  debouncedYearMax.value = '';
  startsWith.value = null;
}

const allLoadedSelected = computed(
  () =>
    items.value.length > 0 &&
    items.value.every((i) => selectedIds.value.has(String(i.version_target_id))),
);

function toggleSelectAllLoaded(): void {
  if (allLoadedSelected.value) {
    selectedIds.value = new Set();
  } else {
    selectAllLoaded();
  }
}

const selectedLibraryForMassEdit = computed(() => {
  if (props.libraryId) return currentLibrary.value;
  const libIds = new Set<string>();
  for (const item of items.value) {
    if (selectedIds.value.has(String(item.version_target_id))) {
      libIds.add(String(item.library_id));
    }
  }
  if (libIds.size !== 1) return null;
  const onlyId = Array.from(libIds)[0];
  return shell.libraries.find((l) => String(l.id) === onlyId) ?? null;
});

function handleMassRemoved(removedIds: string[]): void {
  if (removedIds.length === 0) return;
  const removedSet = new Set(removedIds);
  const remaining = new Set([...selectedIds.value].filter((id) => !removedSet.has(id)));
  selectedIds.value = remaining;
  if (remaining.size === 0) {
    selectMode.value = false;
  }
  void fetchBrowse(false);
}

function toggleSelectCard(targetId: string): void {
  const next = new Set(selectedIds.value);
  if (next.has(targetId)) next.delete(targetId);
  else next.add(targetId);
  selectedIds.value = next;
}

function selectAllLoaded(): void {
  selectedIds.value = new Set(items.value.map((i) => String(i.version_target_id)));
}

function clearSelection(): void {
  selectedIds.value = new Set();
  selectMode.value = false;
}

async function triggerLibraryScan(): Promise<void> {
  if (!props.libraryId || !canManage.value) return;
  scanning.value = true;
  scanNotice.value = '';
  errorMsg.value = '';
  try {
    const accepted = await scanLibrary(props.libraryId);
    activeScanJobId.value = String(accepted.job_id);
    jobs.track(String(accepted.job_id), accepted.kind, props.libraryId);
    scanNotice.value = 'Library scan queued — titles will refresh automatically when finished.';
  } catch (err) {
    errorMsg.value = err instanceof ApiClientError ? err.message : 'Failed to start library scan.';
  } finally {
    scanning.value = false;
  }
}

// Keyboard navigation in Split Studio
onKeyStroke(['ArrowDown', 'ArrowUp'], (e) => {
  if (viewMode.value !== 'split' || items.value.length === 0) return;
  const tag = (e.target as HTMLElement | null)?.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
  e.preventDefault();
  const curIdx = inspectedCard.value
    ? items.value.findIndex(
        (c) => String(c.version_target_id) === String(inspectedCard.value?.version_target_id),
      )
    : -1;
  const nextIdx =
    e.key === 'ArrowDown'
      ? Math.min(items.value.length - 1, curIdx + 1)
      : Math.max(0, curIdx - 1);
  inspectedCard.value = items.value[nextIdx] ?? null;
  if (e.key === 'ArrowDown' && nextIdx >= items.value.length - 5 && canAutoLoadMore()) {
    void fetchBrowse(true);
  }
});

const scheduleSseRefresh = useDebounceFn(() => {
  void fetchBrowse(false);
}, 350);

useSseEvent('job.completed', (ev) => {
  const isOurJob = activeScanJobId.value && String(ev.job_id) === activeScanJobId.value;
  if (isOurJob) {
    activeScanJobId.value = null;
    scanNotice.value = '';
    void fetchBrowse(false);
  } else if (ev.kind.includes('scan') || ev.kind.includes('rescan')) {
    if (!activeLibraryScan.value) {
      scanNotice.value = '';
    }
    scheduleSseRefresh();
  }
});

useSseEvent('job.failed', (ev) => {
  const isOurJob = activeScanJobId.value && String(ev.job_id) === activeScanJobId.value;
  if (isOurJob) {
    activeScanJobId.value = null;
    scanNotice.value = '';
    errorMsg.value = ev.error ? `Library scan failed: ${ev.error}` : 'Library scan failed.';
  }
});

useSseEvent('media.updated', () => {
  scheduleSseRefresh();
});

watch(loadMoreSentinelRef, () => {
  observeLoadMoreSentinel();
});

onMounted(async () => {
  const [pRes, gRes, tRes] = await Promise.allSettled([
    listQualityProfiles(),
    listGenres(),
    listTags(),
  ]);
  if (pRes.status === 'fulfilled') profiles.value = pRes.value;
  if (gRes.status === 'fulfilled') genres.value = gRes.value;
  if (tRes.status === 'fulfilled') tags.value = tRes.value;
});

onUnmounted(() => {
  disconnectLoadMoreObserver();
  if (activeAbort) activeAbort.abort();
});
</script>

<template>
  <div class="mx-auto max-w-[1600px] px-4 py-4 sm:px-6 space-y-4">
    <!-- Command Bar (No duplicate H1 — Topbar owns LIBRARIES / <Name>) -->
    <CommandBar
      :metrics="commandMetrics"
      :secondary-filter-count="secondaryFilterCount"
      show-secondary-toggle
    >
      <template #filters>
        <div class="flex flex-wrap items-center gap-1">
          <button
            v-for="tab in [
              { id: 'all', label: 'All' },
              { id: 'available', label: 'Available' },
              { id: 'upgrades', label: 'Upgrades' },
              { id: 'missing', label: 'Missing' },
              { id: 'unmonitored', label: 'Unmonitored' },
            ] as const"
            :key="tab.id"
            type="button"
            class="h-8 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
            :class="
              quickStatus === tab.id
                ? 'border-accent bg-accent text-accent-fg'
                : 'border-border bg-card text-muted hover:text-fg hover:bg-obi'
            "
            @click="quickStatus = tab.id"
          >
            {{ tab.label }}
          </button>
        </div>
      </template>

      <template #actions>
        <!-- Instant Search -->
        <div class="relative w-full sm:w-48">
          <Search class="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
          <input
            v-model="searchText"
            type="search"
            placeholder="Filter titles..."
            class="h-10 sm:h-8 w-full border border-border bg-card pl-8 pr-2.5 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none"
          />
        </div>

        <!-- Sort -->
        <div class="flex items-center">
          <select
            v-model="sortBy"
            aria-label="Sort by"
            class="h-10 sm:h-8 border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-l-ui"
          >
            <option value="sort_title">Title</option>
            <option value="year">Year</option>
            <option value="added">Added</option>
            <option value="size">Size</option>
          </select>
          <button
            type="button"
            :aria-label="sortDir === 'asc' ? 'Ascending' : 'Descending'"
            class="flex h-10 w-9 sm:h-8 sm:w-8 items-center justify-center border border-l-0 border-border bg-card text-muted hover:text-fg rounded-r-ui cursor-pointer"
            @click="sortDir = sortDir === 'asc' ? 'desc' : 'asc'"
          >
            <ArrowUp v-if="sortDir === 'asc'" class="h-3.5 w-3.5" />
            <ArrowDown v-else class="h-3.5 w-3.5" />
          </button>
        </div>

        <!-- Poster Size Slider (visible on mobile & desktop in Poster Grid view) -->
        <div
          v-if="viewMode === 'shelf'"
          class="inline-flex h-10 sm:h-8 items-center gap-2 border border-border bg-card px-2.5 text-xs rounded-ui"
        >
          <span class="font-mono text-[10px] uppercase text-muted">Size</span>
          <input
            v-model.number="density"
            type="range"
            min="1"
            max="3"
            step="1"
            class="w-16 sm:w-20 cursor-pointer accent-accent"
            aria-label="Poster size"
          />
        </div>

        <!-- View Mode Switcher (v1 4-way: Poster, Overview, Table, Compact + Desktop Split) -->
        <div class="inline-flex border border-border bg-card rounded-ui overflow-hidden" role="group" aria-label="View mode">
          <button
            type="button"
            title="Poster Grid"
            aria-label="Poster Grid"
            :aria-pressed="viewMode === 'shelf'"
            class="flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center cursor-pointer"
            :class="viewMode === 'shelf' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="setViewMode('shelf')"
          >
            <Grid3x3 class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Overview Cards"
            aria-label="Overview Cards"
            :aria-pressed="viewMode === 'overview'"
            class="flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center border-l border-border cursor-pointer"
            :class="viewMode === 'overview' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="setViewMode('overview')"
          >
            <LayoutList class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Ledger Table"
            aria-label="Ledger Table"
            :aria-pressed="viewMode === 'ledger'"
            class="flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center border-l border-border cursor-pointer"
            :class="viewMode === 'ledger' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="setViewMode('ledger')"
          >
            <Table2 class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Compact List"
            aria-label="Compact List"
            :aria-pressed="viewMode === 'compact'"
            class="flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center border-l border-border cursor-pointer"
            :class="viewMode === 'compact' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="setViewMode('compact')"
          >
            <List class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            title="Split Studio"
            aria-label="Split Studio"
            :aria-pressed="viewMode === 'split'"
            class="hidden lg:flex h-8 w-8 items-center justify-center border-l border-border cursor-pointer"
            :class="viewMode === 'split' ? 'bg-obi text-fg' : 'text-muted hover:text-fg'"
            @click="setViewMode('split')"
          >
            <Columns2 class="h-3.5 w-3.5" />
          </button>
        </div>

        <!-- RBAC-gated Actions -->
        <template v-if="canManage">
          <button
            type="button"
            class="inline-flex h-10 sm:h-8 items-center gap-1.5 border px-2.5 text-xs font-medium rounded-ui cursor-pointer"
            :class="
              selectMode
                ? 'border-accent bg-accent-soft text-accent'
                : 'border-border bg-card text-fg hover:border-border-strong'
            "
            @click="selectMode ? clearSelection() : (selectMode = true)"
          >
            <CheckSquare class="h-3.5 w-3.5" />
            Select
          </button>
          <button
            v-if="libraryId"
            type="button"
            :disabled="scanning"
            class="inline-flex h-10 sm:h-8 items-center gap-1.5 border border-border bg-card px-2.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50"
            @click="triggerLibraryScan"
          >
            <RefreshCw class="h-3.5 w-3.5" :class="scanning ? 'animate-spin' : ''" />
            Scan
          </button>
          <button
            type="button"
            class="inline-flex h-10 sm:h-8 items-center gap-1.5 bg-accent px-3 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer"
            @click="addModalOpen = true"
          >
            <Plus class="h-3.5 w-3.5" />
            Add Title
          </button>
        </template>
      </template>

      <!-- Collapsible Secondary Filters -->
      <template #secondary>
        <div class="grid gap-3 sm:grid-cols-2 md:grid-cols-4 lg:grid-cols-6">
          <div class="space-y-1">
            <label class="block micro-label">Quality Profile</label>
            <select
              v-model="filterProfileId"
              class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            >
              <option value="">All Profiles</option>
              <option v-for="p in profiles" :key="String(p.id)" :value="String(p.id)">
                {{ qualityProfileOptionLabel(p) }}
              </option>
            </select>
          </div>

          <div class="space-y-1">
            <label class="block micro-label">Resolution</label>
            <select
              v-model="filterResolution"
              class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            >
              <option value="">Any</option>
              <option v-for="b in facets?.resolutions ?? []" :key="b.value" :value="b.value">
                {{ b.value }} ({{ b.count }})
              </option>
            </select>
          </div>

          <div class="space-y-1">
            <label class="block micro-label">HDR</label>
            <select
              v-model="filterHdr"
              class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            >
              <option value="">Any</option>
              <option v-for="b in facets?.hdr_formats ?? []" :key="b.value" :value="b.value">
                {{ b.value }} ({{ b.count }})
              </option>
            </select>
          </div>

          <div class="space-y-1">
            <label class="block micro-label">Genre</label>
            <select
              v-model="filterGenreId"
              class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            >
              <option value="">All Genres</option>
              <option v-for="g in genres" :key="String(g.id)" :value="String(g.id)">
                {{ g.name }}
              </option>
            </select>
          </div>

          <div class="space-y-1">
            <label class="block micro-label">Tag</label>
            <select
              v-model="filterTagId"
              class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            >
              <option value="">All Tags</option>
              <option v-for="t in tags" :key="String(t.id)" :value="String(t.id)">
                {{ t.name }}
              </option>
            </select>
          </div>

          <div v-if="showStatusFilter" class="space-y-1">
            <label class="block micro-label">Status</label>
            <select
              v-model="filterStatus"
              class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            >
              <option value="">Any Status</option>
              <option v-for="b in facets?.statuses ?? []" :key="b.value" :value="b.value">
                {{ b.value }} ({{ b.count }})
              </option>
            </select>
          </div>

          <div v-if="showMediaTypeFilter" class="space-y-1">
            <label class="block micro-label">Media Type</label>
            <select
              v-model="filterMediaType"
              class="h-10 sm:h-8 w-full border border-border bg-bg px-2 text-base sm:text-xs text-fg rounded-ui"
            >
              <option value="">All Types</option>
              <option v-for="b in facets?.media_types ?? []" :key="b.value" :value="b.value">
                {{ b.value.toUpperCase() }} ({{ b.count }})
              </option>
            </select>
          </div>

          <div class="space-y-1">
            <label class="block micro-label">A–Z Scrubber</label>
            <button
              type="button"
              class="h-10 sm:h-8 w-full border px-2.5 font-mono text-xs uppercase rounded-ui cursor-pointer"
              :class="
                showScrubber
                  ? 'border-border-strong bg-obi text-fg'
                  : 'border-border bg-bg text-muted'
              "
              @click="showScrubber = !showScrubber"
            >
              {{ showScrubber ? 'Scrubber: On' : 'Scrubber: Off' }}
            </button>
          </div>
        </div>

        <div class="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2.5">
          <div class="flex flex-wrap items-center gap-2">
            <input
              v-model="filterYearMin"
              type="number"
              aria-label="Minimum release year"
              placeholder="Year min"
              class="field w-28 font-mono tabular-nums text-base sm:text-xs"
            />
            <span class="text-xs text-muted" aria-hidden="true">–</span>
            <input
              v-model="filterYearMax"
              type="number"
              aria-label="Maximum release year"
              placeholder="Year max"
              class="field w-28 font-mono tabular-nums text-base sm:text-xs"
            />
            <span v-if="yearRangeInvalid" role="alert" class="text-xs text-err">
              Min year must be ≤ max year.
            </span>
          </div>
          <button
            v-if="hasAnyFilter"
            type="button"
            class="inline-flex h-8 items-center gap-1.5 text-xs text-muted hover:text-fg cursor-pointer"
            @click="resetFilters"
          >
            <RotateCcw class="h-3.5 w-3.5" />
            Reset Filters
          </button>
        </div>
      </template>

      <template #banner>
        <div
          v-if="activeLibraryScan"
          role="status"
          class="space-y-1.5 border border-accent/40 bg-accent-soft px-3 py-2 text-xs rounded-ui"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <span class="inline-flex items-center gap-1.5 font-medium text-accent">
              <Loader2 class="h-3.5 w-3.5 animate-spin shrink-0" />
              <span>{{ activeLibraryScan.message || 'Scanning library…' }}</span>
            </span>
            <span
              v-if="activeLibraryScan.total > 0"
              class="font-mono text-[11px] tabular-nums text-fg"
            >
              {{ activeLibraryScan.current }} / {{ activeLibraryScan.total }}
            </span>
          </div>
          <div
            v-if="activeLibraryScan.total > 0"
            class="h-1 w-full overflow-hidden bg-bg rounded-[1px]"
          >
            <div
              class="h-full bg-accent transition-all duration-150"
              :style="{
                width: `${Math.min(100, Math.round((activeLibraryScan.current / activeLibraryScan.total) * 100))}%`,
              }"
            />
          </div>
        </div>
        <div
          v-else-if="scanNotice"
          role="status"
          class="border border-ok/40 bg-ok-soft px-3 py-2 text-xs text-ok rounded-ui"
        >
          {{ scanNotice }}
        </div>
        <div
          v-if="startsWith"
          class="flex items-center gap-2 text-xs"
        >
          <span class="inline-flex items-center gap-1.5 border border-accent/40 bg-accent-soft px-2 py-0.5 font-mono text-[11px] text-accent rounded-chip">
            <span>Starts with: {{ startsWith }}</span>
            <button
              type="button"
              class="hover:text-fg cursor-pointer"
              aria-label="Clear letter filter"
              @click="startsWith = null"
            >
              <X class="h-3 w-3" />
            </button>
          </span>
        </div>
        <div
          v-if="selectMode"
          class="flex flex-wrap items-center justify-between gap-2 border border-accent/50 bg-accent-soft px-3 py-2 text-xs rounded-ui"
        >
          <span class="font-mono font-semibold text-accent tabular-nums">
            {{ selectedIds.size }} selected
          </span>
          <div class="flex flex-wrap items-center gap-2">
            <button
              type="button"
              class="h-8 border border-border bg-card px-2.5 text-xs text-fg rounded-ui cursor-pointer"
              @click="selectAllLoaded"
            >
              Select Loaded ({{ items.length }})
            </button>
            <button
              type="button"
              :disabled="selectedIds.size === 0"
              class="h-8 bg-accent px-3 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50"
              @click="massEditOpen = true"
            >
              Mass Edit
            </button>
            <button
              type="button"
              class="h-8 border border-border bg-card px-2.5 text-xs text-muted hover:text-fg rounded-ui cursor-pointer"
              @click="clearSelection"
            >
              Done
            </button>
          </div>
        </div>
      </template>
    </CommandBar>

    <!-- Error -->
    <div v-if="errorMsg" role="alert" class="alert alert-err text-xs text-err">
      {{ errorMsg }}
    </div>

    <!-- Loading Skeletons -->
    <div v-if="loading && items.length === 0" class="grid gap-3" :class="shelfGridClass">
      <div
        v-for="i in 12"
        :key="i"
        class="border border-border bg-card rounded-ui overflow-hidden animate-pulse"
      >
        <div class="aspect-[2/3] bg-obi" />
        <div class="p-2.5 space-y-1.5">
          <div class="h-3 w-3/4 bg-obi rounded-ui" />
          <div class="h-2.5 w-1/2 bg-obi rounded-ui" />
        </div>
      </div>
    </div>

    <!-- Empty States -->
    <div
      v-else-if="!loading && items.length === 0"
      class="border border-border bg-card p-10 text-center space-y-3 rounded-ui"
    >
      <p class="text-sm font-medium text-fg">
        {{
          isDisabledVirtualLibrary
            ? 'This virtual library is currently disabled.'
            : hasAnyFilter
              ? 'No titles match the active filters.'
              : virtualLibraryId
                ? 'No titles match this virtual library’s rules yet.'
                : 'This library is empty.'
        }}
      </p>
      <div class="flex flex-wrap items-center justify-center gap-2">
        <button
          v-if="hasAnyFilter"
          type="button"
          class="inline-flex h-9 items-center gap-1.5 border border-border bg-bg px-3.5 text-xs font-medium text-fg rounded-ui cursor-pointer"
          @click="resetFilters"
        >
          <RotateCcw class="h-3.5 w-3.5" />
          Reset Filters
        </button>
        <template v-else-if="canManage && !isDisabledVirtualLibrary">
          <button
            type="button"
            class="inline-flex h-9 items-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer"
            @click="addModalOpen = true"
          >
            <Plus class="h-3.5 w-3.5" />
            Add Title
          </button>
          <button
            v-if="libraryId"
            type="button"
            class="inline-flex h-9 items-center gap-1.5 border border-border bg-bg px-3.5 text-xs font-medium text-fg rounded-ui cursor-pointer"
            @click="triggerLibraryScan"
          >
            <RefreshCw class="h-3.5 w-3.5" />
            Scan Library
          </button>
        </template>
      </div>
    </div>

    <!-- VIEW MODE 4: SPLIT STUDIO (Desktop) -->
    <div v-else-if="viewMode === 'split'" class="grid gap-4 lg:grid-cols-12 items-start">
      <div class="lg:col-span-7 xl:col-span-7 divide-y divide-border border border-border bg-card rounded-ui">
        <div
          v-for="card in items"
          :key="String(card.version_target_id)"
          role="button"
          tabindex="0"
          :aria-pressed="
            selectMode
              ? selectedIds.has(String(card.version_target_id))
              : String(inspectedCard?.version_target_id) === String(card.version_target_id)
          "
          class="relative flex w-full items-center gap-3 px-3.5 py-2.5 pl-4 text-left transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-accent"
          :class="
            String(inspectedCard?.version_target_id) === String(card.version_target_id)
              ? 'bg-obi'
              : 'hover:bg-obi/60'
          "
          @click="selectMode ? toggleSelectCard(String(card.version_target_id)) : (inspectedCard = card)"
          @keydown.enter.prevent="selectMode ? toggleSelectCard(String(card.version_target_id)) : (inspectedCard = card)"
          @keydown.space.prevent="selectMode ? toggleSelectCard(String(card.version_target_id)) : (inspectedCard = card)"
        >
          <span
            class="absolute inset-y-0 left-0 w-[2px]"
            :class="{
              'bg-ok': cardTone(card) === 'ok',
              'bg-warn': cardTone(card) === 'warn',
              'bg-err': cardTone(card) === 'err',
              'bg-muted': cardTone(card) === 'muted',
            }"
          />
          <input
            v-if="selectMode"
            type="checkbox"
            :checked="selectedIds.has(String(card.version_target_id))"
            :aria-label="`Select ${card.title}`"
            class="h-4 w-4 shrink-0 accent-accent cursor-pointer"
            @click.stop
            @change="toggleSelectCard(String(card.version_target_id))"
          />
          <img
            v-if="card.poster_url"
            :src="card.poster_url"
            :alt="card.title"
            loading="lazy"
            decoding="async"
            class="h-12 w-8 shrink-0 border border-border object-cover rounded-ui"
          />
          <div class="min-w-0 flex-1">
            <div class="flex items-center gap-2 min-w-0">
              <span class="truncate text-xs font-semibold text-fg">{{ card.title }}</span>
              <span v-if="card.year" class="shrink-0 font-mono text-[11px] text-muted tabular-nums">
                {{ card.year }}
              </span>
            </div>
            <div class="mt-0.5 flex flex-wrap items-center gap-1.5 font-mono text-[10px] text-muted">
              <span v-if="card.best_resolution" class="border border-border bg-chip px-1.5 py-0.2 text-fg rounded-ui">
                {{ card.best_hdr ? `${card.best_resolution} ${card.best_hdr}` : card.best_resolution }}
              </span>
              <span v-else>{{ cardStatusLabel(card) }}</span>
              <span v-if="cardProgress(card)" class="tabular-nums">{{ cardProgress(card) }} eps</span>
            </div>
          </div>
          <div class="shrink-0 text-right font-mono text-[11px] text-muted tabular-nums">
            {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : '—' }}
          </div>
        </div>
      </div>

      <div class="hidden lg:block lg:col-span-5 sticky top-16">
        <LibraryQuickInspector
          :open="inspectedCard !== null"
          :card="inspectedCard"
          mode="docked"
          :profile-names="profileNames"
          :profiles="profiles"
          @close="inspectedCard = null"
          @updated="fetchBrowse(false)"
        />
      </div>
    </div>

    <!-- NON-SPLIT VIEW MODES (Shelf, Overview, Compact, Ledger) + Shared A–Z Scrubber -->
    <div v-else class="flex items-start gap-3">
      <div class="min-w-0 flex-1">
        <!-- VIEW MODE 1: OBI SHELF -->
        <div v-if="viewMode === 'shelf'" class="grid" :class="shelfGridClass">
          <ObiPosterPlate
            v-for="card in items"
            :key="String(card.version_target_id)"
            :title="card.title"
            :year="card.year"
            :poster-url="card.poster_url"
            :media-type="card.media_type"
            :status="cardTone(card)"
            :versions="cardVersions(card)"
            :progress="cardProgress(card)"
            :monitored="card.monitored"
            :selectable="selectMode"
            :checked="selectedIds.has(String(card.version_target_id))"
            :selected="String(inspectedCard?.version_target_id) === String(card.version_target_id)"
            @select="openCard(card)"
            @toggle-check="toggleSelectCard(String(card.version_target_id))"
          />
        </div>

        <!-- VIEW MODE 2: OVERVIEW CARDS -->
        <div v-else-if="viewMode === 'overview'" class="grid grid-cols-1 gap-3 xl:grid-cols-2 2xl:grid-cols-3">
          <article
            v-for="card in items"
            :key="String(card.version_target_id)"
            role="button"
            tabindex="0"
            :aria-pressed="selectMode ? selectedIds.has(String(card.version_target_id)) : undefined"
            class="cv-row flex gap-3.5 border border-border bg-card p-3 rounded-ui cursor-pointer transition-colors hover:border-border-strong focus-visible:outline-2 focus-visible:outline-accent"
            :class="
              selectedIds.has(String(card.version_target_id))
                ? 'border-accent bg-accent-soft'
                : ''
            "
            @click="selectMode ? toggleSelectCard(String(card.version_target_id)) : openCard(card)"
            @keydown.enter.prevent="selectMode ? toggleSelectCard(String(card.version_target_id)) : openCard(card)"
            @keydown.space.prevent="selectMode ? toggleSelectCard(String(card.version_target_id)) : openCard(card)"
          >
            <!-- Unobstructed 2:3 Poster -->
            <div class="relative aspect-[2/3] w-20 sm:w-24 shrink-0 overflow-hidden bg-obi border border-border rounded-ui">
              <img
                v-if="card.poster_url"
                :src="card.poster_url"
                :alt="card.title"
                class="h-full w-full object-cover"
                loading="lazy"
                decoding="async"
              />
              <div v-else class="flex h-full items-center justify-center p-2 text-center text-[11px] font-mono text-muted">
                {{ card.title }}
              </div>
            </div>
            <div class="flex min-w-0 flex-1 flex-col justify-between gap-2">
              <div class="space-y-1">
                <div class="flex flex-wrap items-center justify-between gap-1.5">
                  <div class="flex min-w-0 items-center gap-1.5">
                    <input
                      v-if="selectMode"
                      type="checkbox"
                      :checked="selectedIds.has(String(card.version_target_id))"
                      :aria-label="`Select ${card.title}`"
                      class="h-4 w-4 shrink-0 accent-accent cursor-pointer"
                      @click.stop
                      @change="toggleSelectCard(String(card.version_target_id))"
                    />
                    <h3 class="truncate text-sm font-semibold text-fg">{{ card.title }}</h3>
                    <span v-if="card.year" class="shrink-0 font-mono text-xs text-muted">({{ card.year }})</span>
                  </div>
                  <span
                    class="shrink-0 px-1.5 py-0.5 font-mono text-[10px] uppercase border rounded-chip"
                    :class="{
                      'border-ok/40 bg-ok-soft text-ok': cardTone(card) === 'ok',
                      'border-warn/40 bg-warn-soft text-warn': cardTone(card) === 'warn',
                      'border-err/40 bg-err-soft text-err': cardTone(card) === 'err',
                      'border-border bg-chip text-muted': cardTone(card) === 'muted',
                    }"
                  >
                    {{ cardStatusLabel(card) }}
                  </span>
                </div>
                <div class="flex flex-wrap items-center gap-1.5 font-mono text-[10px] text-muted">
                  <span
                    v-if="!libraryId && libraryNames[String(card.library_id)]"
                    class="px-1.5 py-0.5 border border-accent/40 bg-accent-soft text-accent rounded-chip truncate max-w-[140px]"
                  >
                    {{ libraryNames[String(card.library_id)] }}
                  </span>
                  <span class="px-1.5 py-0.5 border border-border bg-bg rounded-chip uppercase">
                    {{ card.media_type }}
                  </span>
                  <span v-if="card.label" class="px-1.5 py-0.5 border border-border bg-bg rounded-chip">
                    {{ card.label }}
                  </span>
                  <span
                    v-if="card.quality_profile_id && profileNames[String(card.quality_profile_id)]"
                    class="px-1.5 py-0.5 border border-border bg-bg rounded-chip truncate max-w-[160px]"
                  >
                    {{ profileNames[String(card.quality_profile_id)] }}
                  </span>
                </div>
              </div>

              <div class="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2 font-mono text-[11px]">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span
                    v-if="card.best_resolution"
                    class="px-1.5 py-0.5 border border-border bg-obi text-fg rounded-chip text-[10px]"
                  >
                    {{ card.best_resolution }}{{ card.best_hdr ? ` ${card.best_hdr}` : '' }}
                  </span>
                  <span v-if="card.monitored_episode_count > 0" class="text-muted tabular-nums">
                    {{ card.available_episode_count }}/{{ card.monitored_episode_count }} eps
                  </span>
                </div>
                <span class="text-muted tabular-nums">
                  {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : 'Missing' }}
                </span>
              </div>
            </div>
          </article>
        </div>

        <!-- VIEW MODE 3: COMPACT LIST -->
        <div v-else-if="viewMode === 'compact'" class="border border-border bg-card rounded-ui divide-y divide-border">
          <div
            v-for="card in items"
            :key="String(card.version_target_id)"
            role="button"
            tabindex="0"
            :aria-pressed="selectMode ? selectedIds.has(String(card.version_target_id)) : undefined"
            class="flex min-h-11 sm:min-h-0 items-center justify-between gap-2.5 px-3 py-2 sm:py-1.5 text-xs cursor-pointer transition-colors hover:bg-obi focus-visible:outline-2 focus-visible:outline-accent"
            :class="selectedIds.has(String(card.version_target_id)) ? 'bg-accent-soft' : ''"
            @click="selectMode ? toggleSelectCard(String(card.version_target_id)) : openCard(card)"
            @keydown.enter.prevent="selectMode ? toggleSelectCard(String(card.version_target_id)) : openCard(card)"
            @keydown.space.prevent="selectMode ? toggleSelectCard(String(card.version_target_id)) : openCard(card)"
          >
            <div class="flex min-w-0 flex-1 items-center gap-2">
              <input
                v-if="selectMode"
                type="checkbox"
                :checked="selectedIds.has(String(card.version_target_id))"
                :aria-label="`Select ${card.title}`"
                class="h-4 w-4 shrink-0 accent-accent cursor-pointer"
                @click.stop
                @change="toggleSelectCard(String(card.version_target_id))"
              />
              <span
                class="inline-block h-2 w-2 shrink-0 rounded-full"
                :class="{
                  'bg-ok': cardTone(card) === 'ok',
                  'bg-warn': cardTone(card) === 'warn',
                  'bg-err': cardTone(card) === 'err',
                  'bg-muted': cardTone(card) === 'muted',
                }"
                :title="cardStatusLabel(card)"
              />
              <span class="truncate font-medium text-fg">{{ card.title }}</span>
              <span v-if="card.year" class="shrink-0 font-mono text-[11px] text-muted tabular-nums">
                {{ card.year }}
              </span>
            </div>
            <div class="flex shrink-0 items-center gap-2 font-mono text-[11px] tabular-nums">
              <span
                v-if="card.best_resolution"
                class="hidden sm:inline px-1.5 py-0.5 border border-border bg-bg text-fg rounded-chip text-[10px]"
              >
                {{ card.best_resolution }}{{ card.best_hdr ? ` ${card.best_hdr}` : '' }}
              </span>
              <span v-if="card.monitored_episode_count > 0" class="text-muted">
                {{ card.available_episode_count }}/{{ card.monitored_episode_count }}
              </span>
              <span class="w-16 text-right text-muted">
                {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : '—' }}
              </span>
            </div>
          </div>
        </div>

        <!-- VIEW MODE 5: LEDGER (TABLE on md+, STACKED CARDS on < md) -->
        <div v-else class="border border-border bg-card rounded-ui overflow-hidden">
          <!-- Desktop Table -->
          <div class="hidden md:block overflow-x-auto">
            <table class="w-full border-collapse text-left text-xs">
              <thead class="border-b border-border bg-obi font-mono text-[10px] uppercase tracking-wider text-muted">
                <tr>
                  <th v-if="selectMode" class="w-9 px-3 py-2.5">
                    <input
                      type="checkbox"
                      :checked="allLoadedSelected"
                      aria-label="Select all loaded titles"
                      class="h-4 w-4 accent-accent cursor-pointer"
                      @change="toggleSelectAllLoaded"
                    />
                  </th>
                  <th class="px-3.5 py-2.5">Title</th>
                  <th class="px-3 py-2.5">Quality</th>
                  <th class="px-3 py-2.5">Progress</th>
                  <th class="px-3 py-2.5 text-right">Size</th>
                  <th class="px-3 py-2.5">Status</th>
                  <th class="px-3.5 py-2.5 text-right">Action</th>
                </tr>
              </thead>
              <tbody class="divide-y divide-border">
                <tr
                  v-for="card in items"
                  :key="String(card.version_target_id)"
                  class="hover:bg-obi/50 cursor-pointer"
                  @click="selectMode ? toggleSelectCard(String(card.version_target_id)) : openCard(card)"
                >
                  <td v-if="selectMode" class="px-3 py-2" @click.stop>
                    <input
                      type="checkbox"
                      :checked="selectedIds.has(String(card.version_target_id))"
                      :aria-label="`Select ${card.title}`"
                      class="h-4 w-4 accent-accent cursor-pointer"
                      @change="toggleSelectCard(String(card.version_target_id))"
                    />
                  </td>
                  <td class="px-3.5 py-2 max-w-xs">
                    <div class="flex items-center gap-2.5 min-w-0">
                      <img
                        v-if="card.poster_url"
                        :src="card.poster_url"
                        :alt="card.title"
                        loading="lazy"
                        decoding="async"
                        class="h-9 w-6 shrink-0 border border-border object-cover rounded-ui"
                      />
                      <div class="min-w-0">
                        <div class="truncate font-semibold text-fg">{{ card.title }}</div>
                        <div class="font-mono text-[10px] text-muted tabular-nums">
                          {{ card.year || '—' }} · {{ card.media_type.toUpperCase() }}
                        </div>
                      </div>
                    </div>
                  </td>
                  <td class="px-3 py-2 font-mono text-[11px] text-fg">
                    {{ card.best_resolution ? [card.best_resolution, card.best_hdr].filter(Boolean).join(' ') : '—' }}
                  </td>
                  <td class="px-3 py-2 font-mono text-[11px] text-muted tabular-nums">
                    {{ cardProgress(card) ?? `${card.file_count} file${card.file_count === 1 ? '' : 's'}` }}
                  </td>
                  <td class="px-3 py-2 text-right font-mono text-[11px] text-muted tabular-nums">
                    {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : '—' }}
                  </td>
                  <td class="px-3 py-2">
                    <span
                      class="inline-block border px-1.5 py-0.5 font-mono text-[10px] rounded-ui"
                      :class="{
                        'border-ok/40 bg-ok-soft text-ok': cardTone(card) === 'ok',
                        'border-warn/40 bg-warn-soft text-warn': cardTone(card) === 'warn',
                        'border-err/40 bg-err-soft text-err': cardTone(card) === 'err',
                        'border-border bg-chip text-muted': cardTone(card) === 'muted',
                      }"
                    >
                      {{ cardStatusLabel(card) }}
                    </span>
                  </td>
                  <td class="px-3.5 py-2 text-right" @click.stop>
                    <RouterLink
                      :to="`/media/${card.media_item_id}?target=${card.version_target_id}`"
                      class="inline-flex h-7 items-center border border-border bg-bg px-2.5 text-[11px] font-medium text-fg hover:border-border-strong rounded-ui"
                    >
                      Details
                    </RouterLink>
                  </td>
                </tr>
              </tbody>
            </table>
          </div>

          <!-- Mobile Stacked Cards (< md, zero horizontal overflow) -->
          <div class="divide-y divide-border md:hidden">
            <div
              v-for="card in items"
              :key="String(card.version_target_id)"
              class="flex items-center justify-between gap-3 p-3 cursor-pointer"
              :class="selectedIds.has(String(card.version_target_id)) ? 'bg-accent-soft' : ''"
              @click="selectMode ? toggleSelectCard(String(card.version_target_id)) : openCard(card)"
            >
              <input
                v-if="selectMode"
                type="checkbox"
                :checked="selectedIds.has(String(card.version_target_id))"
                :aria-label="`Select ${card.title}`"
                class="h-4 w-4 shrink-0 accent-accent cursor-pointer"
                @click.stop
                @change="toggleSelectCard(String(card.version_target_id))"
              />
              <div class="min-w-0 flex-1 space-y-0.5">
                <div class="truncate text-xs font-semibold text-fg">{{ card.title }}</div>
                <div class="font-mono text-[10px] text-muted tabular-nums">
                  <template v-if="!libraryId && libraryNames[String(card.library_id)]">
                    {{ libraryNames[String(card.library_id)] }} ·
                  </template>
                  {{ card.year || '—' }} · {{ card.best_resolution || cardStatusLabel(card) }} ·
                  {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : '0 B' }}
                </div>
              </div>
              <button
                type="button"
                class="h-9 shrink-0 border border-border bg-bg px-3 text-xs font-medium text-fg rounded-ui cursor-pointer"
                @click.stop="openCard(card)"
              >
                Inspect
              </button>
            </div>
          </div>
        </div>
      </div>

      <LibraryScrubber
        v-if="showScrubber && sortBy === 'sort_title'"
        :buckets="scrubber"
        :active-letter="startsWith"
        @pick="startsWith = $event"
      />
    </div>

    <!-- Infinite Scroll Sentinel -->
    <div
      v-if="hasMore && items.length > 0"
      ref="loadMoreSentinelRef"
      data-infinite-scroll-sentinel
      class="flex min-h-10 items-center justify-center pt-2"
    >
      <div
        v-if="loadingMore"
        role="status"
        aria-live="polite"
        class="inline-flex items-center gap-2 font-mono text-xs text-muted tabular-nums"
      >
        <Loader2 class="h-3.5 w-3.5 animate-spin text-accent" />
        <span>Loading more titles… ({{ formatNumber(items.length) }} / {{ formatNumber(total) }})</span>
      </div>
      <div
        v-else-if="loadMoreError"
        role="alert"
        class="inline-flex flex-wrap items-center justify-center gap-2 border border-err/40 bg-err-soft px-3 py-1.5 text-xs text-err rounded-ui"
      >
        <span>{{ loadMoreError }}</span>
        <button
          type="button"
          class="border border-err/50 bg-card px-2.5 py-1 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer"
          @click="fetchBrowse(true)"
        >
          Retry
        </button>
      </div>
      <span v-else class="font-mono text-[11px] text-muted tabular-nums">
        Showing {{ formatNumber(items.length) }} of {{ formatNumber(total) }}
      </span>
    </div>

    <!-- Mobile / Tablet / Ledger Overlay Inspector -->
    <LibraryQuickInspector
      :open="showOverlayInspector"
      :card="inspectedCard"
      mode="overlay"
      :profile-names="profileNames"
      :profiles="profiles"
      @close="inspectedCard = null"
      @updated="fetchBrowse(false)"
    />

    <AddMediaModal
      :open="addModalOpen"
      :media-type="currentLibrary?.media_type ?? null"
      :library-id="libraryId ?? null"
      @close="addModalOpen = false"
      @added="fetchBrowse(false)"
    />

    <MassEditModal
      :open="massEditOpen"
      :target-ids="Array.from(selectedIds)"
      :profiles="profiles"
      :tags="tags"
      :root-folders="selectedLibraryForMassEdit?.root_folders ?? []"
      :can-delete="canDelete"
      :can-grab="canGrab"
      :read-only-mode="readOnlyMode"
      :recycle-bin-path="recycleBinPath"
      @close="massEditOpen = false"
      @saved="
        clearSelection();
        fetchBrowse(false);
      "
      @removed="handleMassRemoved"
    />
  </div>
</template>

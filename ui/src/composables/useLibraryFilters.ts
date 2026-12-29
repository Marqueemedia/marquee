/**
 * Composable for library browse filters, sorting, view mode, and bidirectional URL query sync.
 *
 * Persists view mode, density, and A-Z scrubber visibility in storage, debounces search and year
 * range inputs, and keeps filter state synchronized with Vue Router query parameters without loops.
 */
import { computed, nextTick, reactive, ref, watch, type Ref } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useDebounceFn, useStorage } from '@vueuse/core';
import type { BrowseFacetsResponse } from '@/api/libraries';
import type { GenreResponse, MediaType } from '@/api/media';
import type { LocalPersonSummaryResponse } from '@/api/people';
import type { QualityProfileResponse } from '@/api/quality';
import type { TagResponse } from '@/api/tags';
import type {
  LibraryQuickStatus,
  LibrarySortBy,
  LibraryViewMode,
} from '@/lib/libraryCard';

const VALID_QUICK_STATUS: readonly LibraryQuickStatus[] = [
  'all',
  'available',
  'upgrades',
  'missing',
  'unmonitored',
];
const VALID_SORT_BY: readonly LibrarySortBy[] = ['sort_title', 'year', 'added', 'size', 'rating'];
const VALID_MEDIA_TYPES: readonly MediaType[] = ['movie', 'series', 'anime'];

export type LibraryVersionsFilter = '' | 'multi' | 'single';

/**
 * Reactive controller passed directly to `LibraryFilterBar`, `LibraryMobileBar`, and
 * `LibrarySecondaryFilters` so child toolbars read/write filter state without 40-prop / 25-emit chains.
 */
export interface LibraryFiltersController {
  viewMode: LibraryViewMode;
  density: 1 | 2 | 3;
  showScrubber: boolean;
  searchText: string;
  quickStatus: LibraryQuickStatus;
  filterVersions: LibraryVersionsFilter;
  filterLabel: string;
  filterProfileId: string;
  filterResolution: string;
  filterHdr: string;
  filterContentRating: string;
  filterGenreId: string;
  filterPersonId: string;
  filterTagId: string;
  filterStatus: string;
  filterMediaType: '' | MediaType;
  filterYearMin: string;
  filterYearMax: string;
  startsWith: string | null;
  sortBy: LibrarySortBy;
  sortDir: 'asc' | 'desc';
  readonly yearRangeInvalid: boolean;
  readonly secondaryFilterCount: number;
  readonly hasAnyFilter: boolean;
  resetFilters: () => void;
}

/** Shared lookup collections and facet visibility flags for secondary library filters. */
export interface LibraryFilterOptions {
  facets: BrowseFacetsResponse | null;
  profiles: QualityProfileResponse[];
  genres: GenreResponse[];
  people: LocalPersonSummaryResponse[];
  tags: TagResponse[];
  showStatusFilter: boolean;
  showMediaTypeFilter: boolean;
}

export const LIBRARY_PAGE_SIZE = 120;

export function useLibraryFilters(opts: {
  libraryId: Ref<string | null>;
  virtualLibraryId: Ref<string | null>;
}) {
  const route = useRoute();
  const router = useRouter();

  const viewMode = useStorage<LibraryViewMode>('marquee.v2.library.viewMode', 'shelf');
  const density = useStorage<1 | 2 | 3>('marquee.v2.library.density', 2);
  const showScrubber = useStorage<boolean>('marquee.v2.library.scrubber', true);

  function queryStr(key: string): string {
    const v = route.query[key];
    return typeof v === 'string' ? v : Array.isArray(v) && typeof v[0] === 'string' ? v[0] : '';
  }

  function initialQuickStatus(): LibraryQuickStatus {
    const raw = queryStr('qs') as LibraryQuickStatus;
    return VALID_QUICK_STATUS.includes(raw) ? raw : 'all';
  }

  function initialSortBy(): LibrarySortBy {
    const raw = queryStr('sort') as LibrarySortBy;
    return VALID_SORT_BY.includes(raw) ? raw : 'sort_title';
  }

  function initialMediaType(): '' | MediaType {
    const raw = queryStr('type') as MediaType;
    return VALID_MEDIA_TYPES.includes(raw) ? raw : '';
  }

  function initialVersionsFilter(): LibraryVersionsFilter {
    const raw = queryStr('versions');
    if (raw === 'multi' || raw === 'true') return 'multi';
    if (raw === 'single' || raw === 'false') return 'single';
    return '';
  }

  const searchText = ref(queryStr('q'));
  const debouncedSearch = ref(searchText.value);
  const quickStatus = ref<LibraryQuickStatus>(initialQuickStatus());
  const filterVersions = ref<LibraryVersionsFilter>(initialVersionsFilter());
  const filterLabel = ref(queryStr('label'));
  const filterProfileId = ref(queryStr('profile'));
  const filterResolution = ref(queryStr('res'));
  const filterHdr = ref(queryStr('hdr'));
  const filterContentRating = ref(queryStr('rating'));
  const filterGenreId = ref(queryStr('genre'));
  const filterPersonId = ref(queryStr('person'));
  const filterTagId = ref(queryStr('tag'));
  const filterStatus = ref(queryStr('status'));
  const filterMediaType = ref<'' | MediaType>(initialMediaType());
  const filterYearMin = ref(queryStr('ymin'));
  const filterYearMax = ref(queryStr('ymax'));
  const debouncedYearMin = ref(filterYearMin.value);
  const debouncedYearMax = ref(filterYearMax.value);
  const startsWith = ref<string | null>(queryStr('letter') || null);
  const sortBy = ref<LibrarySortBy>(initialSortBy());
  const sortDir = ref<'asc' | 'desc'>(queryStr('dir') === 'desc' ? 'desc' : 'asc');

  let hydratingFromRoute = false;
  let hydratingSeq = 0;
  let lastSyncedPath: string | null = null;
  let lastSyncedRouteKey: string | null = null;
  let pendingSelfSyncCount = 0;

  function serializeRouteKey(path: string, query: Record<string, unknown>): string {
    const queryStrPart = Object.keys(query)
      .filter((k) => query[k] !== undefined && query[k] !== null)
      .sort()
      .map((k) => {
        const v = query[k];
        const str = Array.isArray(v) ? String(v[0] ?? '') : String(v);
        return `${k}=${str}`;
      })
      .join('&');
    return `${path}?${queryStrPart}`;
  }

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
    if (filterVersions.value) n++;
    if (filterLabel.value) n++;
    if (filterProfileId.value) n++;
    if (filterResolution.value) n++;
    if (filterHdr.value) n++;
    if (filterContentRating.value) n++;
    if (filterGenreId.value) n++;
    if (filterPersonId.value) n++;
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

  function buildBrowseQuery(targetPage: number) {
    let monitored: boolean | undefined;
    let has_file: boolean | undefined;
    let wanted_missing: boolean | undefined;
    let wanted_cutoff: boolean | undefined;
    if (quickStatus.value === 'available') has_file = true;
    else if (quickStatus.value === 'upgrades') wanted_cutoff = true;
    else if (quickStatus.value === 'missing') wanted_missing = true;
    else if (quickStatus.value === 'unmonitored') monitored = false;

    const yMin = debouncedYearMin.value.trim() ? Number(debouncedYearMin.value) : undefined;
    const yMax = debouncedYearMax.value.trim() ? Number(debouncedYearMax.value) : undefined;
    const validRange = !(
      yMin !== undefined &&
      yMax !== undefined &&
      Number.isFinite(yMin) &&
      Number.isFinite(yMax) &&
      yMin > yMax
    );

    const toPosInt = (raw: string | null | undefined): number | undefined => {
      if (!raw || !raw.trim()) return undefined;
      const n = Number(raw.trim());
      return Number.isInteger(n) && n > 0 ? n : undefined;
    };

    return {
      library_id: toPosInt(opts.libraryId.value),
      virtual_library_id: toPosInt(opts.virtualLibraryId.value),
      media_type: filterMediaType.value || undefined,
      search: debouncedSearch.value.trim() || undefined,
      monitored,
      has_file,
      has_versions:
        filterVersions.value === 'multi'
          ? true
          : filterVersions.value === 'single'
            ? false
            : undefined,
      wanted_missing,
      wanted_cutoff,
      status: filterStatus.value || undefined,
      quality_profile_id: toPosInt(filterProfileId.value),
      resolution: filterResolution.value || undefined,
      hdr: filterHdr.value || undefined,
      content_rating: filterContentRating.value || undefined,
      label: filterLabel.value || undefined,
      genre_id: toPosInt(filterGenreId.value),
      person_id: toPosInt(filterPersonId.value),
      tag_id: toPosInt(filterTagId.value),
      year_min: validRange && Number.isFinite(yMin) ? yMin : undefined,
      year_max: validRange && Number.isFinite(yMax) ? yMax : undefined,
      starts_with: startsWith.value ?? undefined,
      sort_by: sortBy.value,
      sort_dir: sortDir.value,
      page: targetPage,
      page_size: LIBRARY_PAGE_SIZE,
      include_facets: targetPage === 1,
      include_scrubber: targetPage === 1 && sortBy.value === 'sort_title',
    };
  }

  function syncQueryParams(): void {
    const nextQuery: Record<string, string> = {};
    if (debouncedSearch.value.trim()) nextQuery.q = debouncedSearch.value.trim();
    if (quickStatus.value !== 'all') nextQuery.qs = quickStatus.value;
    if (filterVersions.value) nextQuery.versions = filterVersions.value;
    if (filterLabel.value) nextQuery.label = filterLabel.value;
    if (filterProfileId.value) nextQuery.profile = filterProfileId.value;
    if (filterResolution.value) nextQuery.res = filterResolution.value;
    if (filterHdr.value) nextQuery.hdr = filterHdr.value;
    if (filterContentRating.value) nextQuery.rating = filterContentRating.value;
    if (filterGenreId.value) nextQuery.genre = filterGenreId.value;
    if (filterPersonId.value) nextQuery.person = filterPersonId.value;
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
      lastSyncedPath = route.path;
      lastSyncedRouteKey = serializeRouteKey(route.path, nextQuery);
      pendingSelfSyncCount += 1;
      void Promise.resolve(router.replace({ query: nextQuery })).finally(() => {
        pendingSelfSyncCount = Math.max(0, pendingSelfSyncCount - 1);
      });
    }
  }

  let debounceGen = 0;

  function hydrateFiltersFromRoute(): void {
    const seq = ++hydratingSeq;
    debounceGen++;
    hydratingFromRoute = true;
    const q = queryStr('q');
    searchText.value = q;
    debouncedSearch.value = q;
    quickStatus.value = initialQuickStatus();
    filterVersions.value = initialVersionsFilter();
    filterLabel.value = queryStr('label');
    filterProfileId.value = queryStr('profile');
    filterResolution.value = queryStr('res');
    filterHdr.value = queryStr('hdr');
    filterContentRating.value = queryStr('rating');
    filterGenreId.value = queryStr('genre');
    filterPersonId.value = queryStr('person');
    filterTagId.value = queryStr('tag');
    filterStatus.value = queryStr('status');
    filterMediaType.value = initialMediaType();
    const yMin = queryStr('ymin');
    const yMax = queryStr('ymax');
    filterYearMin.value = yMin;
    filterYearMax.value = yMax;
    debouncedYearMin.value = yMin;
    debouncedYearMax.value = yMax;
    startsWith.value = queryStr('letter') || null;
    sortBy.value = initialSortBy();
    sortDir.value = queryStr('dir') === 'desc' ? 'desc' : 'asc';
    void nextTick(() => {
      if (seq === hydratingSeq) {
        hydratingFromRoute = false;
      }
    });
  }

  function resetFilters(): void {
    debounceGen++;
    searchText.value = '';
    debouncedSearch.value = '';
    quickStatus.value = 'all';
    filterVersions.value = '';
    filterLabel.value = '';
    filterProfileId.value = '';
    filterResolution.value = '';
    filterHdr.value = '';
    filterContentRating.value = '';
    filterGenreId.value = '';
    filterPersonId.value = '';
    filterTagId.value = '';
    filterStatus.value = '';
    filterMediaType.value = '';
    filterYearMin.value = '';
    filterYearMax.value = '';
    debouncedYearMin.value = '';
    debouncedYearMax.value = '';
    startsWith.value = null;
  }

  const scheduleSearch = useDebounceFn((val: string, gen: number) => {
    if (gen !== debounceGen) return;
    debouncedSearch.value = val;
  }, 140);

  const scheduleYearMin = useDebounceFn((val: string, gen: number) => {
    if (gen !== debounceGen) return;
    debouncedYearMin.value = val;
  }, 250);

  const scheduleYearMax = useDebounceFn((val: string, gen: number) => {
    if (gen !== debounceGen) return;
    debouncedYearMax.value = val;
  }, 250);

  watch(searchText, (val) => {
    if (hydratingFromRoute) return;
    scheduleSearch(val, debounceGen);
  });
  watch(filterYearMin, (val) => {
    if (hydratingFromRoute) return;
    scheduleYearMin(val, debounceGen);
  });
  watch(filterYearMax, (val) => {
    if (hydratingFromRoute) return;
    scheduleYearMax(val, debounceGen);
  });

  watch(sortBy, (next) => {
    if (next !== 'sort_title' && startsWith.value) {
      startsWith.value = null;
    }
  });

  watch(
    () => route.fullPath,
    () => {
      if (route.path === lastSyncedPath) {
        const currentKey = serializeRouteKey(
          route.path,
          route.query as Record<string, unknown>,
        );
        if (lastSyncedRouteKey !== null && currentKey === lastSyncedRouteKey) {
          lastSyncedRouteKey = null;
          return;
        }
        if (pendingSelfSyncCount > 0) {
          return;
        }
      }
      lastSyncedPath = null;
      lastSyncedRouteKey = null;
      hydrateFiltersFromRoute();
    },
  );

  const controller: LibraryFiltersController = reactive({
    viewMode,
    density,
    showScrubber,
    searchText,
    quickStatus,
    filterVersions,
    filterLabel,
    filterProfileId,
    filterResolution,
    filterHdr,
    filterContentRating,
    filterGenreId,
    filterPersonId,
    filterTagId,
    filterStatus,
    filterMediaType,
    filterYearMin,
    filterYearMax,
    startsWith,
    sortBy,
    sortDir,
    yearRangeInvalid,
    secondaryFilterCount,
    hasAnyFilter,
    resetFilters,
  });

  return {
    controller,
    viewMode,
    density,
    showScrubber,
    searchText,
    debouncedSearch,
    quickStatus,
    filterVersions,
    filterLabel,
    filterProfileId,
    filterResolution,
    filterHdr,
    filterContentRating,
    filterGenreId,
    filterPersonId,
    filterTagId,
    filterStatus,
    filterMediaType,
    filterYearMin,
    filterYearMax,
    debouncedYearMin,
    debouncedYearMax,
    startsWith,
    sortBy,
    sortDir,
    yearRangeInvalid,
    secondaryFilterCount,
    hasAnyFilter,
    isHydratingFromRoute: () => hydratingFromRoute,
    buildBrowseQuery,
    syncQueryParams,
    hydrateFiltersFromRoute,
    resetFilters,
  };
}

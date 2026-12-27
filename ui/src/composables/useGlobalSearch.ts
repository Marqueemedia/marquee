/**
 * Composable for the global search bar & command palette (`GlobalSearch.vue`).
 *
 * Owns query state, debounced `globalSearch` requests with `AbortController` cancellation,
 * RBAC-scoped palette commands (libraries, activity routes, settings pages, quick actions),
 * flattened keyboard navigation (`ArrowUp`/`ArrowDown`/`Enter`/`Escape`), and desktop
 * `Cmd/Ctrl+K` & `/` global shortcuts. Aborts in-flight searches on route transitions.
 */
import { computed, onBeforeUnmount, ref, watch, type Ref } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useDebounceFn } from '@vueuse/core';
import { useI18n } from 'vue-i18n';
import { scanAllLibraries } from '@/api/libraries';
import {
  type DiscoverSearchMatch,
  globalSearch,
  type InLibrarySearchMatch,
  type PersonSearchMatch,
} from '@/api/search';
import { errorMessage } from '@/lib/api';
import { ACCOUNT_NAV_ITEMS, ACTIVITY_NAV_ITEMS, SETTINGS_NAV_GROUPS } from '@/lib/navigation';
import { useAppearanceStore } from '@/stores/appearance';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';
import { useToastStore } from '@/stores/toasts';

export interface PaletteCommand {
  id: string;
  label: string;
  subtitle: string;
  kind: 'action' | 'settings' | 'navigate';
  icon: 'scan' | 'add' | 'theme' | 'settings' | 'navigate';
  keywords: string[];
  featured?: boolean;
  run: () => void;
}

export type FlatSearchResult =
  | { kind: 'library'; item: InLibrarySearchMatch }
  | { kind: 'discover'; item: DiscoverSearchMatch }
  | { kind: 'person'; item: PersonSearchMatch }
  | { kind: 'command'; item: PaletteCommand };

const DEMO_IN_LIBRARY: InLibrarySearchMatch[] = [
  {
    id: '101',
    title: 'Dune: Part Two',
    year: 2024,
    media_type: 'movie',
    library_name: 'Movies',
    quality_summary: '2160p DV',
    status: 'ok',
  },
  {
    id: '102',
    title: 'Blade Runner 2049',
    year: 2017,
    media_type: 'movie',
    library_name: 'Movies',
    quality_summary: '2160p HDR',
    status: 'warn',
  },
  {
    id: '103',
    title: 'Frieren: Beyond Journey’s End',
    year: 2023,
    media_type: 'anime',
    library_name: 'Anime',
    quality_summary: '1080p BD Dual',
    status: 'ok',
  },
];

const DEMO_DISCOVER: DiscoverSearchMatch[] = [
  {
    tmdb_id: 1179850,
    title: 'Dune: Messiah',
    year: 2026,
    media_type: 'movie',
    in_library: false,
  },
  {
    tmdb_id: 94997,
    title: 'Andor',
    year: 2022,
    media_type: 'series',
    in_library: false,
  },
];

const DEMO_PEOPLE: PersonSearchMatch[] = [
  {
    tmdb_id: 137427,
    name: 'Denis Villeneuve',
    known_for_department: 'Directing',
    known_for_titles: ['Dune: Part Two', 'Blade Runner 2049', 'Arrival'],
    library_count: 2,
  },
];

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName.toLowerCase();
  return tag === 'input' || tag === 'textarea' || tag === 'select' || target.isContentEditable;
}

export interface UseGlobalSearchOptions {
  variant: () => 'desktop' | 'mobile';
  inputRef: Ref<HTMLInputElement | null>;
  onClose: () => void;
  onAddDiscover: (item: DiscoverSearchMatch) => void;
  onOpenAddTitle: () => void;
}

export function useGlobalSearch(options: UseGlobalSearchOptions) {
  const { t } = useI18n();
  const route = useRoute();
  const router = useRouter();
  const auth = useAuthStore();
  const shell = useShellStore();
  const appearance = useAppearanceStore();
  const jobs = useJobsStore();
  const toasts = useToastStore();

  const query = ref('');
  const open = ref(false);
  const loading = ref(false);
  const activeIndex = ref(-1);
  const inLibrary = ref<InLibrarySearchMatch[]>([]);
  const people = ref<PersonSearchMatch[]>([]);
  const discover = ref<DiscoverSearchMatch[]>([]);

  let abortController: AbortController | null = null;
  let searchSeq = 0;

  const canManageLibrary = computed(() => auth.hasPermission('library.manage') && auth.canWrite);
  const canCreateRequests = computed(() => auth.canCreateRequests);

  const isCommandMode = computed(() => query.value.trimStart().startsWith('>'));
  const commandQuery = computed(() => {
    const trimmed = query.value.trim();
    if (trimmed.startsWith('>')) return trimmed.slice(1).trim().toLowerCase();
    return trimmed.toLowerCase();
  });

  async function runScanAllCommand(): Promise<void> {
    if (!canManageLibrary.value) return;
    try {
      const res = await scanAllLibraries();
      jobs.track(String(res.job_id), 'library_scan_all');
      toasts.info('Library scan queued', 'Scanning all libraries in the background.');
    } catch (err) {
      toasts.error('Scan failed to start', errorMessage(err, 'Failed to start library scan.'));
    }
  }

  const allCommands = computed<PaletteCommand[]>(() => {
    const list: PaletteCommand[] = [];

    if (canManageLibrary.value) {
      list.push({
        id: 'act-add-title',
        label: 'Add Title',
        subtitle: 'Search TMDB and add a movie or series',
        kind: 'action',
        icon: 'add',
        keywords: ['add', 'new', 'movie', 'series', 'show', 'anime', 'title'],
        featured: true,
        run: () => options.onOpenAddTitle(),
      });
      list.push({
        id: 'act-scan-all',
        label: 'Scan All Libraries',
        subtitle: 'Queue a disk rescan across all libraries',
        kind: 'action',
        icon: 'scan',
        keywords: ['scan', 'rescan', 'disk', 'refresh', 'libraries'],
        featured: true,
        run: () => {
          void runScanAllCommand();
        },
      });
    }

    list.push({
      id: 'act-toggle-theme',
      label: appearance.resolvedMode === 'dark' ? 'Switch to Light Mode' : 'Switch to Dark Mode',
      subtitle: 'Toggle light and dark appearance',
      kind: 'action',
      icon: 'theme',
      keywords: ['theme', 'dark', 'light', 'mode', 'appearance', 'color'],
      featured: true,
      run: () => {
        appearance.toggleColorMode(!auth.demoPreview);
        toasts.info(
          appearance.resolvedMode === 'dark' ? 'Switched to Dark Mode' : 'Switched to Light Mode',
        );
      },
    });

    for (const lib of shell.libraries) {
      list.push({
        id: `nav-lib-${lib.id}`,
        label: lib.name,
        subtitle: `Library · ${lib.media_type}`,
        kind: 'navigate',
        icon: 'navigate',
        keywords: [lib.name.toLowerCase(), lib.media_type, 'library'],
        featured: true,
        run: () => {
          void router.push(`/library/${lib.id}`);
        },
      });
    }

    for (const item of ACTIVITY_NAV_ITEMS) {
      if (item.operatorOnly && auth.isRequesterMode) continue;
      const allowed = item.permissions?.length
        ? auth.hasAnyPermission(item.permissions)
        : !item.permission || auth.hasPermission(item.permission);
      if (!allowed) continue;
      const label = t(item.labelKey);
      list.push({
        id: `nav-act-${item.id}`,
        label,
        subtitle: 'Activity',
        kind: 'navigate',
        icon: 'navigate',
        keywords: [label.toLowerCase(), item.id, 'activity'],
        featured: item.id === 'queue' || item.id === 'discover' || item.id === 'requests',
        run: () => {
          void router.push(item.to);
        },
      });
    }

    for (const group of SETTINGS_NAV_GROUPS) {
      const groupLabel = t(group.labelKey);
      for (const item of group.items) {
        if (item.permissions.length > 0 && !auth.hasAnyPermission(item.permissions)) continue;
        const label = t(item.labelKey);
        const desc = t(item.descKey);
        list.push({
          id: `nav-set-${item.id}`,
          label,
          subtitle: `Settings · ${groupLabel}`,
          kind: 'settings',
          icon: 'settings',
          keywords: [
            label.toLowerCase(),
            desc.toLowerCase(),
            groupLabel.toLowerCase(),
            'settings',
            ...item.keywords,
          ],
          run: () => {
            void router.push(item.to);
          },
        });
      }
    }

    for (const item of ACCOUNT_NAV_ITEMS) {
      const label = t(item.labelKey);
      const desc = t(item.descKey);
      list.push({
        id: `nav-acc-${item.id}`,
        label,
        subtitle: 'Account',
        kind: 'navigate',
        icon: 'settings',
        keywords: [
          label.toLowerCase(),
          desc.toLowerCase(),
          'account',
          'personal',
          ...item.keywords,
        ],
        run: () => {
          void router.push(item.to);
        },
      });
    }

    return list;
  });

  const matchedCommands = computed<PaletteCommand[]>(() => {
    const q = commandQuery.value;
    if (!q) {
      return allCommands.value.filter((c) => c.featured).slice(0, 6);
    }
    const scored = allCommands.value.filter(
      (c) =>
        c.label.toLowerCase().includes(q) ||
        c.subtitle.toLowerCase().includes(q) ||
        c.keywords.some((kw) => kw.includes(q)),
    );
    return scored.slice(0, isCommandMode.value ? 10 : 4);
  });

  const flatResults = computed<FlatSearchResult[]>(() => {
    if (isCommandMode.value) {
      return matchedCommands.value.map((item) => ({ kind: 'command' as const, item }));
    }
    const trimmed = query.value.trim();
    if (trimmed.length < 2) {
      return matchedCommands.value.map((item) => ({ kind: 'command' as const, item }));
    }
    return [
      ...inLibrary.value.map((item) => ({ kind: 'library' as const, item })),
      ...discover.value.map((item) => ({ kind: 'discover' as const, item })),
      ...people.value.map((item) => ({ kind: 'person' as const, item })),
      ...matchedCommands.value.map((item) => ({ kind: 'command' as const, item })),
    ];
  });

  const commandOffset = computed(() => {
    if (isCommandMode.value || query.value.trim().length < 2) return 0;
    return inLibrary.value.length + discover.value.length + people.value.length;
  });

  const listboxId = `global-search-listbox-${Math.random().toString(36).slice(2, 8)}`;

  const activeOptionId = computed(() => {
    if (!open.value || activeIndex.value < 0 || activeIndex.value >= flatResults.value.length) {
      return undefined;
    }
    return `${listboxId}-opt-${activeIndex.value}`;
  });

  function abortInFlight(): void {
    searchSeq += 1;
    if (abortController) {
      abortController.abort();
      abortController = null;
    }
  }

  function clearQuery(): void {
    abortInFlight();
    query.value = '';
    inLibrary.value = [];
    people.value = [];
    discover.value = [];
    loading.value = false;
    activeIndex.value = -1;
  }

  async function runSearch(raw: string): Promise<void> {
    const trimmed = raw.trim();
    if (trimmed.startsWith('>') || trimmed.length < 2) {
      abortInFlight();
      inLibrary.value = [];
      people.value = [];
      discover.value = [];
      loading.value = false;
      activeIndex.value = -1;
      return;
    }

    abortInFlight();
    const seq = searchSeq;
    const controller = new AbortController();
    abortController = controller;
    loading.value = true;

    try {
      if (auth.demoPreview) {
        const lower = trimmed.toLowerCase();
        inLibrary.value = DEMO_IN_LIBRARY.filter((m) =>
          m.title.toLowerCase().includes(lower),
        ).slice(0, 5);
        people.value = DEMO_PEOPLE.filter((p) =>
          p.name.toLowerCase().includes(lower),
        ).slice(0, 4);
        discover.value = DEMO_DISCOVER.filter((d) =>
          d.title.toLowerCase().includes(lower),
        ).slice(0, 6);
        activeIndex.value = -1;
        return;
      }

      const res = await globalSearch(trimmed, controller.signal, {
        canViewLibrary: auth.hasPermission('library.view'),
      });
      if (seq !== searchSeq || abortController !== controller) return;
      if (res.endpointAvailable) {
        inLibrary.value = res.in_library;
        people.value = res.people;
        discover.value = res.discover;
      } else {
        inLibrary.value = [];
        people.value = [];
        discover.value = [];
      }
      activeIndex.value = -1;
    } catch (err) {
      if (seq !== searchSeq || abortController !== controller) return;
      if (err instanceof DOMException && err.name === 'AbortError') return;
      inLibrary.value = [];
      people.value = [];
      discover.value = [];
    } finally {
      if (seq === searchSeq && abortController === controller) {
        loading.value = false;
      }
    }
  }

  const debouncedSearch = useDebounceFn((q: string) => {
    void runSearch(q);
  }, 160);

  watch(query, (next) => {
    if (next.trim().length > 0) {
      open.value = true;
    }
    void debouncedSearch(next);
  });

  // Close popover & cancel stale in-flight requests on external route navigation.
  watch(
    () => route.fullPath,
    () => {
      if (open.value || loading.value) {
        abortInFlight();
        open.value = false;
        loading.value = false;
        activeIndex.value = -1;
      }
    },
  );

  function closeDropdown(): void {
    abortInFlight();
    loading.value = false;
    open.value = false;
    activeIndex.value = -1;
    options.onClose();
  }

  function dismissDropdown(): void {
    open.value = false;
    activeIndex.value = -1;
  }

  function navigateToLibraryMatch(item: InLibrarySearchMatch): void {
    closeDropdown();
    void router.push(`/media/${item.id}`);
  }

  function navigateToPersonMatch(item: PersonSearchMatch): void {
    closeDropdown();
    void router.push(`/person/${item.tmdb_id}`);
  }

  function handleDiscoverAction(item: DiscoverSearchMatch): void {
    if (item.in_library && item.media_item_id) {
      closeDropdown();
      void router.push(`/media/${item.media_item_id}`);
      return;
    }
    closeDropdown();
    if (canManageLibrary.value || canCreateRequests.value) {
      options.onAddDiscover(item);
      return;
    }
    const q = query.value.trim();
    void router.push(q ? { path: '/search', query: { q } } : { path: '/search' });
  }

  function runCommand(cmd: PaletteCommand): void {
    clearQuery();
    closeDropdown();
    cmd.run();
  }

  function goToFullSearch(): void {
    const q = query.value.trim();
    closeDropdown();
    void router.push(q ? { path: '/search', query: { q } } : { path: '/search' });
  }

  function handleKeydown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      closeDropdown();
      options.inputRef.value?.blur();
      return;
    }

    if (!open.value && (event.key === 'ArrowDown' || event.key === 'ArrowUp')) {
      open.value = true;
    }

    const total = flatResults.value.length;
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      if (total === 0) return;
      activeIndex.value = (activeIndex.value + 1) % total;
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      if (total === 0) return;
      activeIndex.value = (activeIndex.value - 1 + total) % total;
    } else if (event.key === 'Enter') {
      event.preventDefault();
      const chosen = flatResults.value[activeIndex.value];
      if (chosen) {
        if (chosen.kind === 'library') {
          navigateToLibraryMatch(chosen.item);
        } else if (chosen.kind === 'person') {
          navigateToPersonMatch(chosen.item);
        } else if (chosen.kind === 'command') {
          runCommand(chosen.item);
        } else {
          handleDiscoverAction(chosen.item);
        }
      } else if (isCommandMode.value && matchedCommands.value.length > 0) {
        runCommand(matchedCommands.value[0]!);
      } else if (query.value.trim().length > 0) {
        goToFullSearch();
      }
    }
  }

  function handleGlobalShortcut(event: KeyboardEvent): void {
    if (options.variant() !== 'desktop') return;

    const isCmdK = (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k';
    const isSlash = event.key === '/' && !event.metaKey && !event.ctrlKey && !event.altKey;

    if (isCmdK || (isSlash && !isEditableTarget(event.target))) {
      event.preventDefault();
      options.inputRef.value?.focus();
      open.value = true;
    }
  }

  if (typeof window !== 'undefined') {
    window.addEventListener('keydown', handleGlobalShortcut);
  }

  onBeforeUnmount(() => {
    if (typeof window !== 'undefined') {
      window.removeEventListener('keydown', handleGlobalShortcut);
    }
    abortInFlight();
  });

  return {
    query,
    open,
    loading,
    activeIndex,
    inLibrary,
    people,
    discover,
    canManageLibrary,
    canCreateRequests,
    isCommandMode,
    matchedCommands,
    commandOffset,
    listboxId,
    activeOptionId,
    resolvedThemeMode: computed(() => appearance.resolvedMode),
    clearQuery,
    closeDropdown,
    dismissDropdown,
    navigateToLibraryMatch,
    navigateToPersonMatch,
    handleDiscoverAction,
    runCommand,
    goToFullSearch,
    handleKeydown,
  };
}

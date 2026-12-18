<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { onClickOutside, useDebounceFn } from '@vueuse/core';
import {
  ArrowRight,
  Film,
  Moon,
  Plus,
  RefreshCw,
  Search,
  Settings,
  Sun,
  Terminal,
  Tv,
  User,
  X,
} from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import { scanAllLibraries } from '@/api/libraries';
import {
  type DiscoverSearchMatch,
  globalSearch,
  type InLibrarySearchMatch,
  type PersonSearchMatch,
  type SearchLifecycleTone,
} from '@/api/search';
import { errorMessage } from '@/lib/api';
import { ACTIVITY_NAV_ITEMS, SETTINGS_NAV_GROUPS } from '@/lib/navigation';
import { useAppearanceStore } from '@/stores/appearance';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';
import { useToastStore } from '@/stores/toasts';

const props = withDefaults(
  defineProps<{
    variant?: 'desktop' | 'mobile';
    autofocus?: boolean;
  }>(),
  {
    variant: 'desktop',
    autofocus: false,
  },
);

const emit = defineEmits<{
  close: [];
  addDiscover: [item: DiscoverSearchMatch];
  openAddTitle: [];
}>();

const { t } = useI18n();
const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();
const appearance = useAppearanceStore();
const jobs = useJobsStore();
const toasts = useToastStore();

const containerRef = ref<HTMLElement | null>(null);
const inputRef = ref<HTMLInputElement | null>(null);
const query = ref('');
const open = ref(false);
const loading = ref(false);
const activeIndex = ref(-1);
const inLibrary = ref<InLibrarySearchMatch[]>([]);
const people = ref<PersonSearchMatch[]>([]);
const discover = ref<DiscoverSearchMatch[]>([]);

let abortController: AbortController | null = null;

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

interface PaletteCommand {
  id: string;
  label: string;
  subtitle: string;
  kind: 'action' | 'settings' | 'navigate';
  icon: 'scan' | 'add' | 'theme' | 'settings' | 'navigate';
  keywords: string[];
  featured?: boolean;
  run: () => void;
}

type FlatResult =
  | { kind: 'library'; item: InLibrarySearchMatch }
  | { kind: 'discover'; item: DiscoverSearchMatch }
  | { kind: 'person'; item: PersonSearchMatch }
  | { kind: 'command'; item: PaletteCommand };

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
      run: () => emit('openAddTitle'),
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

  // Libraries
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

  // Activity routes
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

  // All permitted Settings & Account pages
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

const flatResults = computed<FlatResult[]>(() => {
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

function dotColor(status: SearchLifecycleTone): string {
  switch (status) {
    case 'ok':
      return 'var(--ok)';
    case 'warn':
      return 'var(--warn)';
    case 'err':
      return 'var(--err)';
    case 'info':
      return 'var(--info)';
    case 'muted':
    default:
      return 'var(--muted)';
  }
}

function formatMediaTag(type: 'movie' | 'series' | 'anime'): string {
  if (type === 'series') return 'SERIES';
  if (type === 'anime') return 'ANIME';
  return 'MOVIE';
}

function clearQuery(): void {
  if (abortController) {
    abortController.abort();
    abortController = null;
  }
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
    if (abortController) {
      abortController.abort();
      abortController = null;
    }
    inLibrary.value = [];
    people.value = [];
    discover.value = [];
    loading.value = false;
    activeIndex.value = -1;
    return;
  }

  if (abortController) {
    abortController.abort();
  }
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

    const res = await globalSearch(trimmed, controller.signal);
    if (abortController !== controller) return;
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
    if (abortController !== controller) return;
    if (err instanceof DOMException && err.name === 'AbortError') return;
    inLibrary.value = [];
    people.value = [];
    discover.value = [];
  } finally {
    if (abortController === controller) {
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

function closeDropdown(): void {
  open.value = false;
  activeIndex.value = -1;
  emit('close');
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
    emit('addDiscover', item);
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
    inputRef.value?.blur();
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

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName.toLowerCase();
  return tag === 'input' || tag === 'textarea' || tag === 'select' || target.isContentEditable;
}

function handleGlobalShortcut(event: KeyboardEvent): void {
  if (props.variant !== 'desktop') return;

  const isCmdK = (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k';
  const isSlash = event.key === '/' && !event.metaKey && !event.ctrlKey && !event.altKey;

  if (isCmdK || (isSlash && !isEditableTarget(event.target))) {
    event.preventDefault();
    inputRef.value?.focus();
    open.value = true;
  }
}

if (typeof window !== 'undefined') {
  window.addEventListener('keydown', handleGlobalShortcut);
}

onClickOutside(containerRef, () => {
  open.value = false;
  activeIndex.value = -1;
});

let autofocusTimer: ReturnType<typeof setTimeout> | null = null;

onBeforeUnmount(() => {
  if (typeof window !== 'undefined') {
    window.removeEventListener('keydown', handleGlobalShortcut);
  }
  if (abortController) {
    abortController.abort();
  }
  if (autofocusTimer) {
    clearTimeout(autofocusTimer);
    autofocusTimer = null;
  }
});

watch(
  () => props.autofocus,
  (focus) => {
    if (autofocusTimer) {
      clearTimeout(autofocusTimer);
      autofocusTimer = null;
    }
    if (focus) {
      autofocusTimer = setTimeout(() => {
        autofocusTimer = null;
        inputRef.value?.focus();
      }, 0);
    }
  },
  { immediate: true },
);
</script>

<template>
  <div ref="containerRef" class="relative w-full">
    <div class="relative flex items-center">
      <Search
        class="pointer-events-none absolute left-3 h-4 w-4 text-subtle"
        aria-hidden="true"
      />
      <input
        ref="inputRef"
        v-model="query"
        type="search"
        role="combobox"
        :aria-expanded="open"
        :aria-controls="listboxId"
        :aria-activedescendant="activeOptionId"
        aria-autocomplete="list"
        :aria-label="t('search.placeholder')"
        :placeholder="variant === 'mobile' ? t('search.mobilePlaceholder') : t('search.placeholder')"
        class="w-full border border-border bg-obi text-fg placeholder:text-subtle rounded-ui transition-colors focus:border-border-strong focus:outline-none"
        :class="
          variant === 'mobile'
            ? 'h-10 pl-9.5 pr-10 text-base'
            : 'h-9.5 pl-9.5 pr-16 text-base sm:text-sm'
        "
        @focus="open = true"
        @keydown="handleKeydown"
      />
      <button
        v-if="query.length > 0"
        type="button"
        class="absolute right-2 flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center text-muted hover:text-fg cursor-pointer"
        :aria-label="t('common.close')"
        @click="clearQuery"
      >
        <X class="h-4 w-4" />
      </button>
      <kbd
        v-else-if="variant === 'desktop'"
        class="pointer-events-none absolute right-2.5 border border-border bg-bg px-1.5 py-0.5 font-mono text-[11px] text-subtle rounded-chip"
      >
        {{ t('search.shortcutHint') }}
      </kbd>
    </div>

    <!-- Flat Architectural Search & Command Palette Popover -->
    <Transition name="popover">
      <div
        v-if="open"
        :id="listboxId"
        role="listbox"
        class="absolute left-0 right-0 z-40 mt-1.5 border border-border-strong bg-card rounded-ui shadow-xl max-h-[78dvh] overflow-y-auto"
      >
        <template v-if="isCommandMode">
          <div class="flex items-center justify-between border-b border-border bg-obi px-3.5 py-2">
            <span class="micro-label inline-flex items-center gap-1.5">
              <Terminal class="h-3 w-3 text-accent" aria-hidden="true" />
              COMMANDS &amp; SETTINGS
            </span>
            <span class="font-mono text-[11px] tabular-nums text-subtle">{{ matchedCommands.length }}</span>
          </div>
          <div v-if="matchedCommands.length === 0" class="px-3.5 py-3.5 text-sm text-muted">
            No matching commands or settings pages.
          </div>
          <div v-else class="divide-y divide-border">
            <button
              v-for="(cmd, cIdx) in matchedCommands"
              :id="`${listboxId}-opt-${cIdx}`"
              :key="cmd.id"
              type="button"
              role="option"
              data-palette-command
              :aria-selected="activeIndex === cIdx"
              class="flex w-full items-center justify-between gap-3 px-3.5 py-2.5 text-left transition-colors cursor-pointer"
              :class="activeIndex === cIdx ? 'bg-obi text-fg' : 'hover:bg-obi text-fg'"
              @click="runCommand(cmd)"
            >
              <div class="flex items-center gap-3 min-w-0">
                <span class="flex h-8 w-8 shrink-0 items-center justify-center rounded-md border border-border bg-bg text-muted">
                  <RefreshCw v-if="cmd.icon === 'scan'" class="h-4 w-4" aria-hidden="true" />
                  <Plus v-else-if="cmd.icon === 'add'" class="h-4 w-4" aria-hidden="true" />
                  <Sun v-else-if="cmd.icon === 'theme' && appearance.resolvedMode === 'dark'" class="h-4 w-4" aria-hidden="true" />
                  <Moon v-else-if="cmd.icon === 'theme'" class="h-4 w-4" aria-hidden="true" />
                  <Settings v-else-if="cmd.icon === 'settings'" class="h-4 w-4" aria-hidden="true" />
                  <ArrowRight v-else class="h-4 w-4" aria-hidden="true" />
                </span>
                <div class="min-w-0">
                  <div class="text-sm font-medium truncate">{{ cmd.label }}</div>
                  <div class="text-[11px] text-muted truncate">{{ cmd.subtitle }}</div>
                </div>
              </div>
              <span class="font-mono text-[10px] uppercase text-subtle shrink-0">
                {{ cmd.kind === 'action' ? 'Action' : 'Jump' }}
              </span>
            </button>
          </div>
        </template>

        <template v-else-if="query.trim().length < 2">
          <div class="px-3.5 py-2.5 text-xs text-muted border-b border-border">
            {{ t('search.typePrompt') }} · Prefix with <kbd class="rounded-chip border border-border bg-bg px-1 py-0.5 font-mono text-[10px] text-fg">&gt;</kbd> for commands &amp; settings.
          </div>
          <template v-if="matchedCommands.length > 0">
            <div class="flex items-center justify-between border-b border-border bg-obi px-3.5 py-2">
              <span class="micro-label">QUICK ACTIONS &amp; JUMP</span>
              <span class="font-mono text-[11px] tabular-nums text-subtle">{{ matchedCommands.length }}</span>
            </div>
            <div class="divide-y divide-border">
              <button
                v-for="(cmd, cIdx) in matchedCommands"
                :id="`${listboxId}-opt-${cIdx}`"
                :key="cmd.id"
                type="button"
                role="option"
                data-palette-command
                :aria-selected="activeIndex === cIdx"
                class="flex w-full items-center justify-between gap-3 px-3.5 py-2 text-left transition-colors cursor-pointer"
                :class="activeIndex === cIdx ? 'bg-obi text-fg' : 'hover:bg-obi text-fg'"
                @click="runCommand(cmd)"
              >
                <div class="flex items-center gap-2.5 min-w-0">
                  <span class="flex h-7 w-7 shrink-0 items-center justify-center rounded-md border border-border bg-bg text-muted">
                    <RefreshCw v-if="cmd.icon === 'scan'" class="h-3.5 w-3.5" aria-hidden="true" />
                    <Plus v-else-if="cmd.icon === 'add'" class="h-3.5 w-3.5" aria-hidden="true" />
                    <Sun v-else-if="cmd.icon === 'theme' && appearance.resolvedMode === 'dark'" class="h-3.5 w-3.5" aria-hidden="true" />
                    <Moon v-else-if="cmd.icon === 'theme'" class="h-3.5 w-3.5" aria-hidden="true" />
                    <Settings v-else-if="cmd.icon === 'settings'" class="h-3.5 w-3.5" aria-hidden="true" />
                    <ArrowRight v-else class="h-3.5 w-3.5" aria-hidden="true" />
                  </span>
                  <div class="min-w-0">
                    <div class="text-xs font-medium truncate">{{ cmd.label }}</div>
                    <div class="text-[11px] text-muted truncate">{{ cmd.subtitle }}</div>
                  </div>
                </div>
                <span class="font-mono text-[10px] uppercase text-subtle shrink-0">
                  {{ cmd.kind === 'action' ? 'Action' : 'Jump' }}
                </span>
              </button>
            </div>
          </template>
        </template>

        <div v-else-if="loading" class="px-3.5 py-3.5 font-mono text-xs text-muted">
          {{ t('search.searching') }}
        </div>

        <template v-else-if="inLibrary.length === 0 && people.length === 0 && discover.length === 0 && matchedCommands.length === 0">
          <div class="px-3.5 py-3.5 text-sm text-muted">
            {{ t('search.noResults', { query: query.trim() }) }}
          </div>
        </template>

      <template v-else>
        <!-- IN LIBRARY -->
        <template v-if="inLibrary.length > 0">
          <div class="flex items-center justify-between border-b border-border bg-obi px-3.5 py-2">
            <span class="micro-label">{{ t('search.inLibrary') }}</span>
            <span class="font-mono text-[11px] tabular-nums text-subtle">{{ inLibrary.length }}</span>
          </div>
          <div class="divide-y divide-border">
            <button
              v-for="(item, idx) in inLibrary"
              :id="`${listboxId}-opt-${idx}`"
              :key="`lib-${item.id}`"
              type="button"
              role="option"
              :aria-selected="activeIndex === idx"
              class="flex w-full items-center justify-between gap-3 px-3.5 py-2.5 text-left transition-colors cursor-pointer"
              :class="activeIndex === idx ? 'bg-obi text-fg' : 'hover:bg-obi text-fg'"
              @click="navigateToLibraryMatch(item)"
            >
              <div class="flex items-center gap-3 min-w-0">
                <img
                  v-if="item.poster_url"
                  :src="item.poster_url"
                  :alt="item.title"
                  loading="lazy"
                  decoding="async"
                  referrerpolicy="no-referrer"
                  class="h-11 w-7.5 shrink-0 border border-border object-cover rounded-ui"
                />
                <span
                  v-else
                  class="flex h-11 w-7.5 shrink-0 items-center justify-center border border-border bg-obi text-subtle rounded-ui"
                >
                  <Film v-if="item.media_type === 'movie'" class="h-4 w-4" aria-hidden="true" />
                  <Tv v-else class="h-4 w-4" aria-hidden="true" />
                </span>
                <div class="min-w-0 space-y-0.5">
                  <div class="text-sm font-semibold truncate">{{ item.title }}</div>
                  <div class="flex items-center gap-2 font-mono text-[11px] text-muted">
                    <span
                      class="h-2 w-2 shrink-0 rounded-[1px]"
                      :style="{ backgroundColor: dotColor(item.status) }"
                    />
                    <span>{{ item.year ?? '—' }} · {{ formatMediaTag(item.media_type) }}</span>
                    <span v-if="item.library_name" class="truncate text-subtle">· {{ item.library_name }}</span>
                  </div>
                </div>
              </div>
              <span
                v-if="item.quality_summary"
                class="border border-border bg-bg px-2 py-0.5 font-mono text-[11px] text-fg rounded-chip shrink-0"
              >
                {{ item.quality_summary }}
              </span>
            </button>
          </div>
        </template>

        <!-- DISCOVER · TMDB -->
        <template v-if="discover.length > 0">
          <div
            class="flex items-center justify-between border-b border-border bg-obi px-3.5 py-2"
            :class="inLibrary.length > 0 ? 'border-t' : ''"
          >
            <span class="micro-label">{{ t('search.discoverTmdb') }}</span>
            <span class="font-mono text-[11px] tabular-nums text-subtle">{{ discover.length }}</span>
          </div>
          <div class="divide-y divide-border">
            <button
              v-for="(item, dIdx) in discover"
              :id="`${listboxId}-opt-${inLibrary.length + dIdx}`"
              :key="`tmdb-${item.tmdb_id}`"
              type="button"
              role="option"
              :aria-selected="activeIndex === inLibrary.length + dIdx"
              class="flex w-full items-center justify-between gap-3 px-3.5 py-2.5 text-left transition-colors cursor-pointer"
              :class="
                activeIndex === inLibrary.length + dIdx
                  ? 'bg-obi text-fg'
                  : 'hover:bg-obi text-fg'
              "
              @click="handleDiscoverAction(item)"
            >
              <div class="flex items-center gap-3 min-w-0">
                <img
                  v-if="item.poster_url"
                  :src="item.poster_url"
                  :alt="item.title"
                  loading="lazy"
                  decoding="async"
                  referrerpolicy="no-referrer"
                  class="h-11 w-7.5 shrink-0 border border-border object-cover rounded-ui"
                />
                <span
                  v-else
                  class="flex h-11 w-7.5 shrink-0 items-center justify-center border border-border bg-obi text-subtle rounded-ui"
                >
                  <Film v-if="item.media_type === 'movie'" class="h-4 w-4" aria-hidden="true" />
                  <Tv v-else class="h-4 w-4" aria-hidden="true" />
                </span>
                <div class="min-w-0 space-y-0.5">
                  <div class="text-sm font-semibold truncate">{{ item.title }}</div>
                  <div class="font-mono text-[11px] text-muted">
                    {{ item.year ?? '—' }} · {{ formatMediaTag(item.media_type) }}
                  </div>
                </div>
              </div>
              <span
                v-if="item.in_library"
                class="bg-ok-soft px-2 py-1 font-mono text-[11px] font-semibold text-ok rounded-chip shrink-0"
              >
                {{ t('search.inLibraryBadge') }}
              </span>
              <span
                v-else-if="canManageLibrary"
                class="inline-flex items-center gap-1 bg-accent-soft px-2 py-1 font-mono text-[11px] font-semibold text-accent rounded-chip shrink-0"
              >
                <Plus class="h-3.5 w-3.5" />
                {{ t('search.addAction').replace(/^\+\s*/, '') }}
              </span>
              <span
                v-else-if="canCreateRequests"
                class="inline-flex items-center gap-1 bg-accent-soft px-2 py-1 font-mono text-[11px] font-semibold text-accent rounded-chip shrink-0"
              >
                <Plus class="h-3.5 w-3.5" />
                Request
              </span>
            </button>
          </div>
        </template>

        <!-- PEOPLE -->
        <template v-if="people.length > 0">
          <div
            class="flex items-center justify-between border-b border-border bg-obi px-3.5 py-2"
            :class="inLibrary.length > 0 || discover.length > 0 ? 'border-t' : ''"
          >
            <span class="micro-label">{{ t('search.people') }}</span>
            <span class="font-mono text-[11px] tabular-nums text-subtle">{{ people.length }}</span>
          </div>
          <div class="divide-y divide-border">
            <button
              v-for="(person, pIdx) in people"
              :id="`${listboxId}-opt-${inLibrary.length + discover.length + pIdx}`"
              :key="`person-${person.tmdb_id}`"
              type="button"
              role="option"
              :aria-selected="activeIndex === inLibrary.length + discover.length + pIdx"
              class="flex w-full items-center justify-between gap-3 px-3.5 py-2.5 text-left transition-colors cursor-pointer"
              :class="
                activeIndex === inLibrary.length + discover.length + pIdx
                  ? 'bg-obi text-fg'
                  : 'hover:bg-obi text-fg'
              "
              @click="navigateToPersonMatch(person)"
            >
              <div class="flex items-center gap-3 min-w-0">
                <img
                  v-if="person.profile_url"
                  :src="person.profile_url"
                  :alt="person.name"
                  loading="lazy"
                  decoding="async"
                  referrerpolicy="no-referrer"
                  class="h-10 w-10 rounded-full object-cover object-top shrink-0 border border-border"
                />
                <span
                  v-else
                  class="flex h-10 w-10 items-center justify-center rounded-full bg-obi text-subtle shrink-0 border border-border"
                >
                  <User class="h-4 w-4" aria-hidden="true" />
                </span>
                <div class="min-w-0 space-y-0.5">
                  <div class="flex items-center gap-2 min-w-0">
                    <span class="text-sm font-semibold truncate">{{ person.name }}</span>
                    <span
                      v-if="person.known_for_department"
                      class="font-mono text-[11px] uppercase text-subtle shrink-0"
                    >
                      {{ person.known_for_department }}
                    </span>
                  </div>
                  <div
                    v-if="person.known_for_titles.length > 0"
                    class="truncate text-xs text-muted"
                  >
                    {{ person.known_for_titles.join(' · ') }}
                  </div>
                </div>
              </div>
              <span
                v-if="person.library_count > 0"
                class="bg-ok-soft px-2 py-1 font-mono text-[11px] font-semibold text-ok rounded-chip shrink-0"
              >
                {{ t('search.inLibraryCount', { count: person.library_count }) }}
              </span>
            </button>
          </div>
        </template>
        <!-- QUICK JUMP & SETTINGS -->
        <template v-if="matchedCommands.length > 0">
          <div
            class="flex items-center justify-between border-b border-border bg-obi px-3.5 py-2"
            :class="inLibrary.length > 0 || discover.length > 0 || people.length > 0 ? 'border-t' : ''"
          >
            <span class="micro-label">QUICK JUMP &amp; COMMANDS</span>
            <span class="font-mono text-[11px] tabular-nums text-subtle">{{ matchedCommands.length }}</span>
          </div>
          <div class="divide-y divide-border">
            <button
              v-for="(cmd, cIdx) in matchedCommands"
              :id="`${listboxId}-opt-${commandOffset + cIdx}`"
              :key="cmd.id"
              type="button"
              role="option"
              data-palette-command
              :aria-selected="activeIndex === commandOffset + cIdx"
              class="flex w-full items-center justify-between gap-3 px-3.5 py-2.5 text-left transition-colors cursor-pointer"
              :class="activeIndex === commandOffset + cIdx ? 'bg-obi text-fg' : 'hover:bg-obi text-fg'"
              @click="runCommand(cmd)"
            >
              <div class="flex items-center gap-3 min-w-0">
                <span class="flex h-8 w-8 shrink-0 items-center justify-center rounded-md border border-border bg-bg text-muted">
                  <RefreshCw v-if="cmd.icon === 'scan'" class="h-4 w-4" aria-hidden="true" />
                  <Plus v-else-if="cmd.icon === 'add'" class="h-4 w-4" aria-hidden="true" />
                  <Sun v-else-if="cmd.icon === 'theme' && appearance.resolvedMode === 'dark'" class="h-4 w-4" aria-hidden="true" />
                  <Moon v-else-if="cmd.icon === 'theme'" class="h-4 w-4" aria-hidden="true" />
                  <Settings v-else-if="cmd.icon === 'settings'" class="h-4 w-4" aria-hidden="true" />
                  <ArrowRight v-else class="h-4 w-4" aria-hidden="true" />
                </span>
                <div class="min-w-0">
                  <div class="text-sm font-medium truncate">{{ cmd.label }}</div>
                  <div class="text-[11px] text-muted truncate">{{ cmd.subtitle }}</div>
                </div>
              </div>
              <span class="font-mono text-[10px] uppercase text-subtle shrink-0">
                {{ cmd.kind === 'action' ? 'Action' : 'Jump' }}
              </span>
            </button>
          </div>
        </template>
      </template>

      <!-- Footer -->
      <div class="flex items-center justify-between border-t border-border bg-bg px-3.5 py-2.5 font-mono text-xs text-muted">
        <span class="hidden sm:inline">{{ t('search.keyboardHint') }}</span>
        <button
          v-if="!isCommandMode"
          type="button"
          class="ml-auto font-semibold text-accent hover:underline cursor-pointer"
          @click="goToFullSearch"
        >
          {{ t('search.viewAll') }}
        </button>
      </div>
      </div>
    </Transition>
  </div>
</template>

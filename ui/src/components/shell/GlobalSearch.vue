<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { onClickOutside, useDebounceFn } from '@vueuse/core';
import { Film, Plus, Search, Tv, User, X } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import {
  type DiscoverSearchMatch,
  globalSearch,
  type InLibrarySearchMatch,
  type PersonSearchMatch,
  type SearchLifecycleTone,
} from '@/api/search';
import { useAuthStore } from '@/stores/auth';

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
}>();

const { t } = useI18n();
const router = useRouter();
const auth = useAuthStore();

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

type FlatResult =
  | { kind: 'library'; item: InLibrarySearchMatch }
  | { kind: 'discover'; item: DiscoverSearchMatch }
  | { kind: 'person'; item: PersonSearchMatch };

const flatResults = computed<FlatResult[]>(() => [
  ...inLibrary.value.map((item) => ({ kind: 'library' as const, item })),
  ...discover.value.map((item) => ({ kind: 'discover' as const, item })),
  ...people.value.map((item) => ({ kind: 'person' as const, item })),
]);

const canManageLibrary = computed(() => auth.hasPermission('library.manage') && auth.canWrite);
const canCreateRequests = computed(() => auth.canCreateRequests);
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
  if (trimmed.length < 2) {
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
      } else {
        handleDiscoverAction(chosen.item);
      }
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

    <!-- Flat Architectural Search Popover -->
    <div
      v-if="open"
      :id="listboxId"
      role="listbox"
      class="absolute left-0 right-0 z-40 mt-1.5 border border-border-strong bg-card rounded-ui shadow-xl max-h-[78dvh] overflow-y-auto"
    >
      <div
        v-if="query.trim().length < 2"
        class="px-3.5 py-3.5 text-sm text-muted"
      >
        {{ t('search.typePrompt') }}
      </div>

      <div v-else-if="loading" class="px-3.5 py-3.5 font-mono text-xs text-muted">
        {{ t('search.searching') }}
      </div>

      <template v-else-if="inLibrary.length === 0 && people.length === 0 && discover.length === 0">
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
      </template>

      <!-- Footer -->
      <div class="flex items-center justify-between border-t border-border bg-bg px-3.5 py-2.5 font-mono text-xs text-muted">
        <span class="hidden sm:inline">{{ t('search.keyboardHint') }}</span>
        <button
          type="button"
          class="ml-auto font-semibold text-accent hover:underline cursor-pointer"
          @click="goToFullSearch"
        >
          {{ t('search.viewAll') }}
        </button>
      </div>
    </div>
  </div>
</template>

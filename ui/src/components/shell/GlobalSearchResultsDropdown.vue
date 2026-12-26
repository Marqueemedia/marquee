<script setup lang="ts">
/**
 * Dropdown listbox popover for `GlobalSearch.vue`.
 *
 * Pure presentational component rendering command palette items, in-library matches,
 * TMDB discover matches, people matches, and keyboard/full-search footer actions.
 * Does *not* own search fetching or keyboard state (see `useGlobalSearch.ts`).
 */
import {
  ArrowRight,
  Film,
  Moon,
  Plus,
  RefreshCw,
  Settings,
  Sun,
  Terminal,
  Tv,
  User,
} from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import type {
  DiscoverSearchMatch,
  InLibrarySearchMatch,
  PersonSearchMatch,
  SearchLifecycleTone,
} from '@/api/search';
import type { PaletteCommand } from '@/composables/useGlobalSearch';
import { mediaPosterUrl } from '@/lib/artwork';

defineProps<{
  open: boolean;
  listboxId: string;
  query: string;
  loading: boolean;
  isCommandMode: boolean;
  activeIndex: number;
  commandOffset: number;
  resolvedThemeMode: 'dark' | 'light';
  canManageLibrary: boolean;
  canCreateRequests: boolean;
  inLibrary: InLibrarySearchMatch[];
  discover: DiscoverSearchMatch[];
  people: PersonSearchMatch[];
  matchedCommands: PaletteCommand[];
}>();

const emit = defineEmits<{
  selectLibrary: [item: InLibrarySearchMatch];
  selectDiscover: [item: DiscoverSearchMatch];
  selectPerson: [item: PersonSearchMatch];
  runCommand: [cmd: PaletteCommand];
  viewAll: [];
}>();

const { t } = useI18n();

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
</script>

<template>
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
            @click="emit('runCommand', cmd)"
          >
            <div class="flex items-center gap-3 min-w-0">
              <span class="flex h-8 w-8 shrink-0 items-center justify-center rounded-md border border-border bg-bg text-muted">
                <RefreshCw v-if="cmd.icon === 'scan'" class="h-4 w-4" aria-hidden="true" />
                <Plus v-else-if="cmd.icon === 'add'" class="h-4 w-4" aria-hidden="true" />
                <Sun v-else-if="cmd.icon === 'theme' && resolvedThemeMode === 'dark'" class="h-4 w-4" aria-hidden="true" />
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
              @click="emit('runCommand', cmd)"
            >
              <div class="flex items-center gap-2.5 min-w-0">
                <span class="flex h-7 w-7 shrink-0 items-center justify-center rounded-md border border-border bg-bg text-muted">
                  <RefreshCw v-if="cmd.icon === 'scan'" class="h-3.5 w-3.5" aria-hidden="true" />
                  <Plus v-else-if="cmd.icon === 'add'" class="h-3.5 w-3.5" aria-hidden="true" />
                  <Sun v-else-if="cmd.icon === 'theme' && resolvedThemeMode === 'dark'" class="h-3.5 w-3.5" aria-hidden="true" />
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

      <template
        v-else-if="
          inLibrary.length === 0 &&
          people.length === 0 &&
          discover.length === 0 &&
          matchedCommands.length === 0
        "
      >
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
              @click="emit('selectLibrary', item)"
            >
              <div class="flex items-center gap-3 min-w-0">
                <img
                  v-if="mediaPosterUrl(item, 250)"
                  :src="mediaPosterUrl(item, 250)!"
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
              @click="emit('selectDiscover', item)"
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
              @click="emit('selectPerson', person)"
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
              @click="emit('runCommand', cmd)"
            >
              <div class="flex items-center gap-3 min-w-0">
                <span class="flex h-8 w-8 shrink-0 items-center justify-center rounded-md border border-border bg-bg text-muted">
                  <RefreshCw v-if="cmd.icon === 'scan'" class="h-4 w-4" aria-hidden="true" />
                  <Plus v-else-if="cmd.icon === 'add'" class="h-4 w-4" aria-hidden="true" />
                  <Sun v-else-if="cmd.icon === 'theme' && resolvedThemeMode === 'dark'" class="h-4 w-4" aria-hidden="true" />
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
          @click="emit('viewAll')"
        >
          {{ t('search.viewAll') }}
        </button>
      </div>
    </div>
  </Transition>
</template>

<script setup lang="ts">
/**
 * Topbar global search & command palette shell (`desktop` and `mobile` variants).
 *
 * Renders the combobox input, clear/shortcut controls, and `GlobalSearchResultsDropdown`.
 * Delegates query fetching, RBAC command filtering, and keyboard handling to `useGlobalSearch.ts`.
 */
import { onBeforeUnmount, ref, watch } from 'vue';
import { onClickOutside } from '@vueuse/core';
import { Search, X } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import type { DiscoverSearchMatch } from '@/api/search';
import { useGlobalSearch } from '@/composables/useGlobalSearch';
import GlobalSearchResultsDropdown from './GlobalSearchResultsDropdown.vue';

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
const containerRef = ref<HTMLElement | null>(null);
const inputRef = ref<HTMLInputElement | null>(null);

const {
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
  resolvedThemeMode,
  clearQuery,
  dismissDropdown,
  navigateToLibraryMatch,
  navigateToPersonMatch,
  handleDiscoverAction,
  runCommand,
  goToFullSearch,
  handleKeydown,
} = useGlobalSearch({
  variant: () => props.variant,
  inputRef,
  onClose: () => emit('close'),
  onAddDiscover: (item) => emit('addDiscover', item),
  onOpenAddTitle: () => emit('openAddTitle'),
});

onClickOutside(containerRef, dismissDropdown);

let autofocusTimer: ReturnType<typeof setTimeout> | null = null;

onBeforeUnmount(() => {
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
        class="w-full border border-border bg-obi text-fg placeholder:text-subtle rounded-ui transition-colors focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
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

    <GlobalSearchResultsDropdown
      :open="open"
      :listbox-id="listboxId"
      :query="query"
      :loading="loading"
      :is-command-mode="isCommandMode"
      :active-index="activeIndex"
      :command-offset="commandOffset"
      :resolved-theme-mode="resolvedThemeMode"
      :can-manage-library="canManageLibrary"
      :can-create-requests="canCreateRequests"
      :in-library="inLibrary"
      :discover="discover"
      :people="people"
      :matched-commands="matchedCommands"
      @select-library="navigateToLibraryMatch"
      @select-discover="handleDiscoverAction"
      @select-person="navigateToPersonMatch"
      @run-command="runCommand"
      @view-all="goToFullSearch"
    />
  </div>
</template>

<script setup lang="ts">
/**
 * Mobile bottom navigation bar (`md:hidden`) with thumb-reachable Library Picker sheet.
 *
 * Uses `useAuthStore` and `useShellStore` for permission-gated tabs (Dashboard/Home, Libraries,
 * Discover, Queue/Requests, More). When multiple libraries or virtual libraries exist, tapping
 * Libraries opens a bottom sheet above the bar instead of jumping to an arbitrary first library.
 */
import { computed, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import {
  BookOpen,
  Check,
  Compass,
  Download,
  Film,
  Headphones,
  Home,
  Inbox,
  Layers,
  Library,
  Menu,
  Music,
  Sparkles,
  Tv,
  X,
} from 'lucide-vue-next';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';
import { useFocusTrap } from '@/composables/useFocusTrap';
import { useOverlayStack } from '@/composables/useOverlayStack';

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();

const librarySheetOpen = ref(false);
const librarySheetPanelRef = ref<HTMLElement | null>(null);

const enabledVirtualLibraries = computed(() =>
  shell.virtualLibraries.filter((v) => v.enabled),
);
const totalLibraryCount = computed(
  () => shell.libraries.length + enabledVirtualLibraries.value.length,
);
const singleLibrary = computed(() =>
  totalLibraryCount.value === 1 ? (shell.libraries[0] ?? null) : null,
);
const singleVirtualLibrary = computed(() =>
  totalLibraryCount.value === 1 && !singleLibrary.value
    ? (enabledVirtualLibraries.value[0] ?? null)
    : null,
);

const showDiscover = computed(() => auth.hasAnyPermission(['library.view', 'requests.create']));
const showQueue = computed(() => !auth.isRequesterMode && auth.hasPermission('queue.view'));
const showRequests = computed(
  () => !showQueue.value && auth.hasAnyPermission(['requests.create', 'requests.manage']),
);

const requestsBadge = computed(() =>
  auth.hasPermission('requests.manage') ? shell.pendingRequestsCount : shell.myPendingRequestsCount,
);

const isLibraryRoute = computed(
  () => route.path.startsWith('/library/') || route.path.startsWith('/virtual-library/'),
);

function libraryIcon(mediaType: string) {
  switch (mediaType) {
    case 'movie':
      return Film;
    case 'series':
      return Tv;
    case 'anime':
      return Sparkles;
    case 'music':
      return Music;
    case 'audiobooks':
      return Headphones;
    case 'books':
      return BookOpen;
    default:
      return Film;
  }
}

function isActive(to: string): boolean {
  if (to === '/') return route.path === '/';
  return route.path === to || route.path.startsWith(`${to}/`);
}

function go(to: string): void {
  librarySheetOpen.value = false;
  shell.setMobileSearch(false);
  void router.push(to);
}

function handleLibrariesTap(): void {
  if (singleLibrary.value) {
    go(`/library/${singleLibrary.value.id}`);
    return;
  }
  if (singleVirtualLibrary.value) {
    go(`/virtual-library/${singleVirtualLibrary.value.id}`);
    return;
  }
  if (totalLibraryCount.value === 0) {
    librarySheetOpen.value = false;
    shell.setMobileDrawer(true);
    return;
  }
  shell.setMobileSearch(false);
  librarySheetOpen.value = !librarySheetOpen.value;
}

function openMoreDrawer(): void {
  librarySheetOpen.value = false;
  shell.setMobileDrawer(true);
}

watch(
  () => route.fullPath,
  () => {
    librarySheetOpen.value = false;
  },
);

watch(
  () => shell.mobileDrawerOpen || shell.mobileSearchOpen,
  (otherOpen) => {
    if (otherOpen) librarySheetOpen.value = false;
  },
);

useFocusTrap(librarySheetPanelRef, librarySheetOpen);
useOverlayStack(librarySheetOpen, {
  lockScroll: true,
  onEscape: () => {
    librarySheetOpen.value = false;
  },
});
</script>

<template>
  <!-- Thumb-reachable Library Picker Sheet -->
  <div
    v-if="librarySheetOpen"
    data-mobile-library-sheet
    class="fixed inset-0 z-40 md:hidden"
    role="dialog"
    aria-modal="true"
    aria-label="Choose library"
  >
    <div
      class="absolute inset-0 bg-black/55 backdrop-blur-[1px]"
      aria-hidden="true"
      @click="librarySheetOpen = false"
    />
    <div
      ref="librarySheetPanelRef"
      class="absolute inset-x-0 bottom-[calc(3.5rem+env(safe-area-inset-bottom))] max-h-[65dvh] overflow-y-auto border-t border-border bg-bg rounded-t-2xl shadow-xl"
    >
      <div class="sticky top-0 z-10 flex items-center justify-between border-b border-border bg-bg/95 px-4 py-3 backdrop-blur-xs">
        <span class="font-mono text-xs font-semibold uppercase tracking-wider text-muted">
          Libraries
        </span>
        <button
          type="button"
          class="inline-flex h-8 w-8 items-center justify-center rounded-md text-muted hover:bg-obi hover:text-fg cursor-pointer"
          aria-label="Close libraries menu"
          @click="librarySheetOpen = false"
        >
          <X class="h-4 w-4" />
        </button>
      </div>

      <div class="p-2 space-y-1">
        <button
          v-for="lib in shell.libraries"
          :key="`mob-lib-${lib.id}`"
          type="button"
          class="flex w-full items-center gap-3 rounded-ui px-3 py-2.5 text-left text-sm transition-colors cursor-pointer"
          :class="
            isActive(`/library/${lib.id}`)
              ? 'bg-accent-soft text-accent font-medium'
              : 'text-fg hover:bg-obi'
          "
          @click="go(`/library/${lib.id}`)"
        >
          <component :is="libraryIcon(lib.media_type)" class="h-4 w-4 shrink-0" />
          <span class="flex-1 truncate">{{ lib.name }}</span>
          <Check v-if="isActive(`/library/${lib.id}`)" class="h-4 w-4 shrink-0" />
        </button>

        <template v-if="enabledVirtualLibraries.length > 0">
          <div class="px-3 pt-2.5 pb-1 font-mono text-[10px] font-semibold uppercase tracking-wider text-muted">
            Virtual Libraries
          </div>
          <button
            v-for="vlib in enabledVirtualLibraries"
            :key="`mob-vlib-${vlib.id}`"
            type="button"
            class="flex w-full items-center gap-3 rounded-ui px-3 py-2.5 text-left text-sm transition-colors cursor-pointer"
            :class="
              isActive(`/virtual-library/${vlib.id}`)
                ? 'bg-accent-soft text-accent font-medium'
                : 'text-fg hover:bg-obi'
            "
            @click="go(`/virtual-library/${vlib.id}`)"
          >
            <Layers class="h-4 w-4 shrink-0" />
            <span class="flex-1 truncate">{{ vlib.name }}</span>
            <Check v-if="isActive(`/virtual-library/${vlib.id}`)" class="h-4 w-4 shrink-0" />
          </button>
        </template>
      </div>
    </div>
  </div>

  <nav
    data-mobile-bottom-nav
    aria-label="Mobile navigation"
    class="fixed inset-x-0 bottom-0 z-50 border-t border-border bg-bg/95 backdrop-blur-sm md:hidden pb-[env(safe-area-inset-bottom)]"
  >
    <div class="grid h-14 auto-cols-fr grid-flow-col items-stretch">
      <button
        type="button"
        class="relative flex flex-col items-center justify-center gap-0.5 text-[10px] font-medium transition-colors cursor-pointer"
        :class="isActive('/') && !librarySheetOpen ? 'text-accent' : 'text-muted hover:text-fg'"
        :aria-current="isActive('/') ? 'page' : undefined"
        @click="go('/')"
      >
        <Home class="h-4.5 w-4.5" />
        <span class="truncate max-w-16">{{ auth.isRequesterMode ? 'Home' : 'Dashboard' }}</span>
      </button>

      <button
        v-if="auth.hasPermission('library.view')"
        type="button"
        data-mobile-libraries-trigger
        class="relative flex flex-col items-center justify-center gap-0.5 text-[10px] font-medium transition-colors cursor-pointer"
        :class="isLibraryRoute || librarySheetOpen ? 'text-accent' : 'text-muted hover:text-fg'"
        :aria-expanded="totalLibraryCount > 1 ? librarySheetOpen : undefined"
        @click="handleLibrariesTap"
      >
        <component
          :is="singleLibrary ? libraryIcon(singleLibrary.media_type) : singleVirtualLibrary ? Layers : Library"
          class="h-4.5 w-4.5"
        />
        <span class="truncate max-w-16">
          {{ singleLibrary?.name || singleVirtualLibrary?.name || 'Libraries' }}
        </span>
      </button>

      <button
        v-if="showDiscover"
        type="button"
        class="relative flex flex-col items-center justify-center gap-0.5 text-[10px] font-medium transition-colors cursor-pointer"
        :class="isActive('/discover') && !librarySheetOpen ? 'text-accent' : 'text-muted hover:text-fg'"
        :aria-current="isActive('/discover') ? 'page' : undefined"
        @click="go('/discover')"
      >
        <Compass class="h-4.5 w-4.5" />
        <span class="truncate max-w-16">Discover</span>
      </button>

      <button
        v-if="showQueue"
        type="button"
        class="relative flex flex-col items-center justify-center gap-0.5 text-[10px] font-medium transition-colors cursor-pointer"
        :class="isActive('/queue') && !librarySheetOpen ? 'text-accent' : 'text-muted hover:text-fg'"
        :aria-current="isActive('/queue') ? 'page' : undefined"
        @click="go('/queue')"
      >
        <span class="relative">
          <Download class="h-4.5 w-4.5" />
          <span
            v-if="shell.queueSummary.active_count > 0"
            class="absolute -top-1 -right-1.5 h-2 w-2 rounded-full"
            :class="shell.queueSummary.failed_count > 0 ? 'bg-err' : 'bg-ok live-dot'"
          />
        </span>
        <span class="truncate max-w-16">Queue</span>
      </button>

      <button
        v-else-if="showRequests"
        type="button"
        class="relative flex flex-col items-center justify-center gap-0.5 text-[10px] font-medium transition-colors cursor-pointer"
        :class="isActive('/requests') && !librarySheetOpen ? 'text-accent' : 'text-muted hover:text-fg'"
        :aria-current="isActive('/requests') ? 'page' : undefined"
        @click="go('/requests')"
      >
        <span class="relative">
          <Inbox class="h-4.5 w-4.5" />
          <span
            v-if="requestsBadge > 0"
            class="absolute -top-1 -right-1.5 h-2 w-2 rounded-full bg-accent"
          />
        </span>
        <span class="truncate max-w-16">Requests</span>
      </button>

      <button
        type="button"
        class="relative flex flex-col items-center justify-center gap-0.5 text-[10px] font-medium text-muted hover:text-fg transition-colors cursor-pointer"
        aria-label="Open full navigation menu"
        @click="openMoreDrawer"
      >
        <span class="relative">
          <Menu class="h-4.5 w-4.5" />
          <span
            v-if="shell.totalHealthCount > 0 || shell.unmatchedCount > 0"
            class="absolute -top-0.5 -right-1 h-2 w-2 rounded-full"
            :class="shell.highestHealthSeverity === 'err' ? 'bg-err' : 'bg-warn'"
          />
        </span>
        <span class="truncate max-w-16">More</span>
      </button>
    </div>
  </nav>
</template>

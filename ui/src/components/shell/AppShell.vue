<script setup lang="ts">
/**
 * Authenticated application shell chrome (desktop rail, mobile drawer/bottom nav, topbar, release alerts, toasts).
 *
 * Coordinates `useShellStore`, `useAuthStore`, `useReleaseAlerts`, global Quick Add, and SSE/job status menus.
 */
import { computed, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { onClickOutside } from '@vueuse/core';
import { TooltipProvider } from 'reka-ui';
import {
  ArrowUpCircle,
  ChevronDown,
  LogOut,
  Moon,
  Palette,
  Search,
  Sparkles,
  Sun,
  User,
  X,
} from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import WhatsNewModal from '@/components/common/WhatsNewModal.vue';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import UiTooltip from '@/components/primitives/UiTooltip.vue';
import type { DiscoverSearchMatch } from '@/api/search';
import { useFocusTrap } from '@/composables/useFocusTrap';
import { useOverlayStack } from '@/composables/useOverlayStack';
import { useReleaseAlerts } from '@/composables/useReleaseAlerts';
import { resolveTopbarContext } from '@/lib/navigation';
import { useAppearanceStore } from '@/stores/appearance';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';
import GlobalSearch from './GlobalSearch.vue';
import MobileBottomNav from './MobileBottomNav.vue';
import SidebarNav from './SidebarNav.vue';
import ToastViewport from './ToastViewport.vue';
import TopbarJobsMenu from './TopbarJobsMenu.vue';

const { t } = useI18n();
const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();
const appearance = useAppearanceStore();
const release = useReleaseAlerts();

const userMenuOpen = ref(false);
const userMenuRef = ref<HTMLElement | null>(null);
const mobileDrawerPanelRef = ref<HTMLElement | null>(null);
const mobileDrawerActive = computed(() => shell.mobileDrawerOpen);
const globalAddOpen = ref(false);
const globalAddTarget = ref<DiscoverSearchMatch | null>(null);
const globalRequestOpen = ref(false);
const globalRequestTarget = ref<DiscoverSearchMatch | null>(null);

function openGlobalAdd(item: DiscoverSearchMatch): void {
  if (auth.hasPermission('library.manage') && auth.canWrite) {
    globalAddTarget.value = item;
    globalAddOpen.value = true;
    return;
  }
  if (auth.canCreateRequests) {
    globalRequestTarget.value = item;
    globalRequestOpen.value = true;
  }
}

function openGlobalAddBlank(): void {
  if (auth.hasPermission('library.manage') && auth.canWrite) {
    globalAddTarget.value = null;
    globalAddOpen.value = true;
  }
}

function handleGlobalAdded(mediaItemId: string): void {
  globalAddOpen.value = false;
  globalAddTarget.value = null;
  void router.push(`/media/${mediaItemId}`);
}

useFocusTrap(mobileDrawerPanelRef, mobileDrawerActive);
useOverlayStack(mobileDrawerActive, {
  lockScroll: true,
  onEscape: () => shell.setMobileDrawer(false),
});

const isSettingsRoute = computed(() => route.path.startsWith('/settings'));
const isNarrowCanvas = computed(
  () => isSettingsRoute.value || route.path.startsWith('/account'),
);
const hasViewOwnHeading = computed(
  () =>
    route.path.startsWith('/media/') ||
    route.path.startsWith('/discover/') ||
    route.path.startsWith('/person/'),
);

const desktopRailWidthClass = computed(() => {
  if (isSettingsRoute.value) return 'w-60';
  return shell.collapsed ? 'w-16' : 'w-60';
});

const topbarContext = computed(() =>
  shell.pageContext ??
  resolveTopbarContext(
    route.path,
    route.params as Record<string, string | string[] | undefined>,
    shell.libraries,
    shell.virtualLibraries,
    t,
  ),
);

watch(
  () => route.fullPath,
  () => {
    shell.recordRoute(route.path);
    userMenuOpen.value = false;
  },
  { immediate: true },
);

onClickOutside(userMenuRef, () => {
  userMenuOpen.value = false;
});

useOverlayStack(userMenuOpen, {
  lockScroll: false,
  onEscape: () => {
    userMenuOpen.value = false;
  },
});

function handleUserMenuKeydown(ev: KeyboardEvent): void {
  if (!userMenuOpen.value || !userMenuRef.value) return;
  const items = Array.from(
    userMenuRef.value.querySelectorAll<HTMLElement>('[role="menuitem"]:not(:disabled)'),
  );
  if (items.length === 0) return;
  const idx = items.indexOf(document.activeElement as HTMLElement);
  if (ev.key === 'ArrowDown') {
    ev.preventDefault();
    items[(idx + 1) % items.length]?.focus();
  } else if (ev.key === 'ArrowUp') {
    ev.preventDefault();
    items[(idx - 1 + items.length) % items.length]?.focus();
  } else if (ev.key === 'Home') {
    ev.preventDefault();
    items[0]?.focus();
  } else if (ev.key === 'End') {
    ev.preventDefault();
    items[items.length - 1]?.focus();
  }
}

function navigateAccount(path: string): void {
  userMenuOpen.value = false;
  void router.push(path);
}

async function handleSignOut(): Promise<void> {
  userMenuOpen.value = false;
  await auth.logout();
  void router.push({ path: '/login', query: { logged_out: '1' } });
}
</script>

<template>
  <TooltipProvider :delay-duration="220">
    <div class="flex min-h-dvh w-full bg-bg text-fg">
    <a
      href="#main-content"
      class="sr-only focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-[60] focus:border focus:border-accent focus:bg-card focus:px-3 focus:py-2 focus:text-xs focus:font-semibold focus:text-fg focus:rounded-ui"
    >
      Skip to main content
    </a>

    <!-- Desktop Committed Sidebar Rail (md+) -->
    <aside
      class="hidden md:flex shrink-0 border-r border-rail-border sticky top-0 h-dvh transition-[width] duration-150"
      :class="desktopRailWidthClass"
    >
      <SidebarNav mode="desktop" class="w-full" />
    </aside>

    <!-- Main Right Workspace -->
    <div class="flex min-w-0 flex-1 flex-col">
      <!-- 56px Sticky Topbar (v1 style) -->
      <header class="sticky top-0 z-30 flex h-14 shrink-0 items-center justify-between gap-2 sm:gap-4 border-b border-border bg-bg/95 backdrop-blur-xs px-3 sm:px-5">
        <!-- Left: Context Breadcrumb (mobile navigation lives in bottom bar) -->
        <div class="flex items-center gap-2 min-w-0">
          <div class="flex flex-col sm:flex-row sm:items-center sm:gap-2 min-w-0">
            <span class="micro-label leading-none truncate">
              {{ topbarContext.section }}
            </span>
            <span class="hidden sm:inline text-xs text-muted" aria-hidden="true">/</span>
            <component
              :is="hasViewOwnHeading ? 'span' : 'h1'"
              class="text-sm font-semibold tracking-tight text-fg truncate leading-tight"
            >
              {{ topbarContext.title }}
            </component>
          </div>
        </div>

        <!-- Center: Unified Command Search (Desktop md+) -->
        <div class="hidden md:block flex-1 max-w-2xl min-w-0">
          <GlobalSearch
            variant="desktop"
            @add-discover="openGlobalAdd"
            @open-add-title="openGlobalAddBlank"
          />
        </div>

        <!-- Right: Mobile Search Trigger + Background Jobs Pill + Quick Dark/Light Toggle + User Menu -->
        <div class="flex items-center gap-1.5 sm:gap-2 shrink-0">
          <button
            type="button"
            data-mobile-search-trigger
            class="flex h-10 w-10 items-center justify-center border border-border bg-card text-muted hover:bg-obi hover:text-fg rounded-md shadow-xs cursor-pointer transition-colors md:hidden"
            :class="shell.mobileSearchOpen ? 'border-accent text-accent bg-accent-soft' : ''"
            :aria-label="t('search.placeholder')"
            :aria-expanded="shell.mobileSearchOpen"
            @click="shell.setMobileSearch(!shell.mobileSearchOpen)"
          >
            <Search class="h-4 w-4" />
          </button>

          <TopbarJobsMenu />

          <UiTooltip :label="t('nav.toggleTheme')" side="bottom">
            <button
              type="button"
              class="flex h-10 w-10 sm:h-8 sm:w-8 items-center justify-center border border-border bg-card text-muted hover:bg-obi hover:text-fg rounded-md shadow-xs cursor-pointer transition-colors"
              :aria-label="t('nav.toggleTheme')"
              @click="appearance.toggleColorMode(!auth.demoPreview)"
            >
              <Sun v-if="appearance.resolvedMode === 'dark'" class="h-4 w-4" />
              <Moon v-else class="h-4 w-4" />
            </button>
          </UiTooltip>

          <!-- User Menu -->
          <div ref="userMenuRef" class="relative">
            <button
              type="button"
              class="flex h-10 sm:h-8 items-center gap-2 border border-border bg-card px-1.5 sm:pr-2.5 hover:bg-obi rounded-md shadow-xs cursor-pointer transition-colors"
              aria-haspopup="menu"
              :aria-expanded="userMenuOpen"
              @click="userMenuOpen = !userMenuOpen"
            >
              <span
                aria-hidden="true"
                class="flex h-6 w-6 sm:h-5 sm:w-5 items-center justify-center bg-accent font-sans text-[10px] font-semibold text-accent-fg rounded-md"
              >
                {{ auth.initials }}
              </span>
              <span class="sr-only md:not-sr-only md:inline text-xs font-medium text-fg">
                {{ auth.username || 'Account' }}
              </span>
              <ChevronDown class="hidden sm:block h-3 w-3 text-muted" aria-hidden="true" />
            </button>

            <!-- v1 Elevated User Popover -->
            <Transition name="popover">
              <div
                v-if="userMenuOpen"
                class="absolute right-0 z-40 mt-2 w-60 border border-border bg-card rounded-xl shadow-lg overflow-hidden"
                role="menu"
                @keydown="handleUserMenuKeydown"
              >
              <div class="border-b border-border p-3">
                <div class="flex items-center justify-between gap-2">
                  <span class="text-xs font-semibold text-fg truncate">
                    {{ auth.username }}
                  </span>
                  <span
                    v-if="auth.demoPreview"
                    class="bg-accent-soft px-1.5 py-0.5 font-mono text-[10px] font-semibold text-accent rounded-chip shrink-0"
                  >
                    {{ t('common.demoPreview') }}
                  </span>
                </div>
                <div v-if="auth.principal?.email" class="text-[11px] text-muted truncate mt-0.5">
                  {{ auth.principal.email }}
                </div>
                <div
                  v-if="auth.principal?.roles.length"
                  class="mt-2 flex flex-wrap gap-1"
                >
                  <span
                    v-for="role in auth.principal.roles"
                    :key="role"
                    class="border border-border bg-obi px-1.5 py-0.5 font-mono text-[10px] uppercase text-muted rounded-chip"
                  >
                    {{ role }}
                  </span>
                </div>
              </div>

              <div class="py-1">
                <button
                  type="button"
                  role="menuitem"
                  class="flex min-h-[40px] sm:min-h-0 w-full items-center gap-2 px-3 py-2 text-left text-xs text-fg hover:bg-obi cursor-pointer"
                  @click="navigateAccount('/account/profile')"
                >
                  <User class="h-3.5 w-3.5 text-muted" />
                  <span>{{ t('nav.items.profile') }}</span>
                </button>
                <button
                  type="button"
                  role="menuitem"
                  class="flex min-h-[40px] sm:min-h-0 w-full items-center gap-2 px-3 py-2 text-left text-xs text-fg hover:bg-obi cursor-pointer"
                  @click="navigateAccount('/account/rewind')"
                >
                  <Sparkles class="h-3.5 w-3.5 text-muted" />
                  <span>{{ t('nav.items.rewind') }}</span>
                </button>
                <button
                  type="button"
                  role="menuitem"
                  class="flex min-h-[40px] sm:min-h-0 w-full items-center gap-2 px-3 py-2 text-left text-xs text-fg hover:bg-obi cursor-pointer"
                  @click="navigateAccount('/account/appearance')"
                >
                  <Palette class="h-3.5 w-3.5 text-muted" />
                  <span>{{ t('nav.items.appearance') }}</span>
                </button>
              </div>

              <div class="border-t border-border py-1">
                <button
                  type="button"
                  role="menuitem"
                  class="flex min-h-[40px] sm:min-h-0 w-full items-center gap-2 px-3 py-2 text-left text-xs text-err hover:bg-obi cursor-pointer"
                  @click="handleSignOut"
                >
                  <LogOut class="h-3.5 w-3.5" />
                  <span>{{ t('nav.items.signOut') }}</span>
                </button>
              </div>
              </div>
            </Transition>
          </div>
        </div>
      </header>

      <!-- Expandable Mobile Search Bar (reclaims vertical space when closed; 16px floor prevents iOS zoom) -->
      <Transition name="popover">
        <div
          v-if="shell.mobileSearchOpen"
          data-mobile-search-bar
          class="border-b border-border bg-rail px-3 py-2 md:hidden shrink-0"
        >
          <GlobalSearch
            variant="mobile"
            :autofocus="true"
            @close="shell.setMobileSearch(false)"
            @add-discover="openGlobalAdd"
            @open-add-title="openGlobalAddBlank"
          />
        </div>
      </Transition>

      <!-- Global Read-Only Safe Mode Banner -->
      <div
        v-if="auth.readOnlyMode"
        data-readonly-banner
        class="flex flex-wrap items-center justify-between gap-2 border-b border-warn/40 bg-warn-soft px-3 sm:px-4 py-2 text-xs shrink-0"
      >
        <div class="flex items-center gap-2 min-w-0">
          <span class="bg-warn/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-warn rounded-chip shrink-0">
            {{ t('readOnly.badge') }}
          </span>
          <span class="text-fg break-words">{{ t('readOnly.message') }}</span>
        </div>

        <span
          v-if="auth.readOnlyEnvLocked"
          class="font-mono text-[11px] text-warn shrink-0"
        >
          {{ t('readOnly.envLocked') }}
        </span>
        <router-link
          v-else-if="auth.hasPermission('system.settings')"
          to="/settings/media-management"
          class="font-mono text-[11px] font-medium text-warn underline shrink-0"
        >
          {{ t('readOnly.manageLink') }}
        </router-link>
      </div>

      <!-- Admin Update Available Banner -->
      <div
        v-if="release.showUpdateBanner.value && release.updateInfo.value"
        data-update-banner
        class="flex flex-wrap items-center justify-between gap-2 border-b border-accent/40 bg-accent-soft px-3 sm:px-4 py-2 text-xs shrink-0"
        role="status"
      >
        <div class="flex items-center gap-2 min-w-0">
          <ArrowUpCircle class="h-4 w-4 text-accent shrink-0" />
          <span class="text-fg break-words">
            <strong class="font-mono text-accent">Update available</strong>
            on <code class="font-mono text-fg">{{ release.updateInfo.value.branch }}</code>
            <template v-if="release.updateInfo.value.latest_version">
              (v{{ release.updateInfo.value.latest_version }})
            </template>
            <template v-else-if="release.updateInfo.value.latest_sha">
              ({{ release.updateInfo.value.latest_sha.slice(0, 8) }})
            </template>
          </span>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <button
            type="button"
            class="btn btn-sm btn-primary"
            @click="release.openUpdatePreview()"
          >
            <Sparkles class="h-3.5 w-3.5" />
            <span>Preview Changes</span>
          </button>
          <router-link
            to="/settings/system"
            class="font-mono text-[11px] font-medium text-accent underline shrink-0"
          >
            System Health
          </router-link>
          <button
            type="button"
            class="p-1 text-muted hover:text-fg rounded-ui cursor-pointer"
            aria-label="Dismiss update banner"
            @click="release.dismissUpdateBanner()"
          >
            <X class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      <!-- Main Workspace Canvas -->
      <main
        id="main-content"
        tabindex="-1"
        class="flex-1 min-w-0 px-4 pt-4 sm:px-6 sm:pt-6 pb-[calc(6rem+env(safe-area-inset-bottom))] md:pb-6 outline-none"
      >
        <div
          data-shell-canvas
          class="mx-auto w-full min-w-0"
          :class="isNarrowCanvas ? 'max-w-5xl' : 'max-w-[1600px]'"
        >
          <slot />
        </div>
      </main>
    </div>

    <MobileBottomNav />

    <!-- Mobile Slide-Over Navigation Drawer (< md) -->
    <Teleport to="body">
      <Transition name="drawer-left">
        <div
          v-if="shell.mobileDrawerOpen"
          class="fixed inset-0 z-50 flex md:hidden"
          role="dialog"
          aria-modal="true"
          :aria-label="t('nav.openMenu')"
        >
          <div
            ref="mobileDrawerPanelRef"
            data-drawer-panel
            tabindex="-1"
            class="relative z-10 h-dvh w-72 max-w-[85vw] border-r border-rail-border bg-rail shadow-xl pb-[env(safe-area-inset-bottom)] outline-none"
          >
            <SidebarNav mode="mobile" @navigate="shell.setMobileDrawer(false)" />
          </div>
          <div
            class="flex-1 bg-black/50 backdrop-blur-xs"
            aria-hidden="true"
            @click="shell.setMobileDrawer(false)"
          />
        </div>
      </Transition>
    </Teleport>

    <AddMediaModal
      :open="globalAddOpen"
      :media-type="globalAddTarget?.media_type ?? null"
      :initial-query="globalAddTarget?.title ?? null"
      :initial-tmdb-id="globalAddTarget?.tmdb_id ?? null"
      @close="globalAddOpen = false"
      @added="handleGlobalAdded"
    />

    <RequestMediaModal
      v-if="globalRequestTarget"
      :open="globalRequestOpen"
      :media-type="globalRequestTarget.media_type"
      :tmdb-id="globalRequestTarget.tmdb_id"
      :title="globalRequestTarget.title"
      :year="globalRequestTarget.year ?? null"
      :poster-url="globalRequestTarget.poster_url ?? null"
      @close="globalRequestOpen = false"
    />

    <WhatsNewModal
      :open="release.modalOpen.value"
      :title="release.modalTitle.value"
      :subtitle="release.modalSubtitle.value"
      :entries="release.modalEntries.value"
      :commit-url="release.modalCommitUrl.value"
      :is-preview="release.modalIsPreview.value"
      @close="release.closeModal()"
    />

    <ToastViewport />
    </div>
  </TooltipProvider>
</template>

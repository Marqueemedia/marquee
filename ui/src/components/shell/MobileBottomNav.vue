<script setup lang="ts">
import { computed } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import {
  Compass,
  Download,
  Film,
  Home,
  Inbox,
  Menu,
} from 'lucide-vue-next';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();

const primaryLibrary = computed(() => shell.libraries[0] ?? null);
const showDiscover = computed(() => auth.hasAnyPermission(['library.view', 'requests.create']));
const showQueue = computed(() => !auth.isRequesterMode && auth.hasPermission('queue.view'));
const showRequests = computed(
  () => !showQueue.value && auth.hasAnyPermission(['requests.create', 'requests.manage']),
);

const requestsBadge = computed(() =>
  auth.hasPermission('requests.manage') ? shell.pendingRequestsCount : shell.myPendingRequestsCount,
);

function isActive(to: string): boolean {
  if (to === '/') return route.path === '/';
  return route.path === to || route.path.startsWith(`${to}/`);
}

function go(to: string): void {
  shell.setMobileSearch(false);
  void router.push(to);
}

function openLibraryOrDrawer(): void {
  if (primaryLibrary.value) {
    go(`/library/${primaryLibrary.value.id}`);
  } else {
    shell.setMobileDrawer(true);
  }
}
</script>

<template>
  <nav
    data-mobile-bottom-nav
    aria-label="Mobile navigation"
    class="fixed inset-x-0 bottom-0 z-30 border-t border-border bg-bg/95 backdrop-blur-sm md:hidden pb-[env(safe-area-inset-bottom)]"
  >
    <div class="grid h-14 auto-cols-fr grid-flow-col items-stretch">
      <button
        type="button"
        class="relative flex flex-col items-center justify-center gap-0.5 text-[10px] font-medium transition-colors cursor-pointer"
        :class="isActive('/') ? 'text-accent' : 'text-muted hover:text-fg'"
        :aria-current="isActive('/') ? 'page' : undefined"
        @click="go('/')"
      >
        <Home class="h-4.5 w-4.5" />
        <span class="truncate max-w-16">{{ auth.isRequesterMode ? 'Home' : 'Dashboard' }}</span>
      </button>

      <button
        v-if="auth.hasPermission('library.view')"
        type="button"
        class="relative flex flex-col items-center justify-center gap-0.5 text-[10px] font-medium transition-colors cursor-pointer"
        :class="
          route.path.startsWith('/library/') || route.path.startsWith('/virtual-library/')
            ? 'text-accent'
            : 'text-muted hover:text-fg'
        "
        @click="openLibraryOrDrawer"
      >
        <Film class="h-4.5 w-4.5" />
        <span class="truncate max-w-16">{{ primaryLibrary?.name || 'Libraries' }}</span>
      </button>

      <button
        v-if="showDiscover"
        type="button"
        class="relative flex flex-col items-center justify-center gap-0.5 text-[10px] font-medium transition-colors cursor-pointer"
        :class="isActive('/discover') ? 'text-accent' : 'text-muted hover:text-fg'"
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
        :class="isActive('/queue') ? 'text-accent' : 'text-muted hover:text-fg'"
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
        :class="isActive('/requests') ? 'text-accent' : 'text-muted hover:text-fg'"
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
        @click="shell.setMobileDrawer(true)"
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

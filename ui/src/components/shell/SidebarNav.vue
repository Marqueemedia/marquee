<script setup lang="ts">
import { computed } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { ArrowLeft, PanelLeftClose, Search, Settings, X } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import MarqueeLogo from '@/components/MarqueeLogo.vue';
import UiTooltip from '@/components/primitives/UiTooltip.vue';
import SidebarMainNav from '@/components/shell/SidebarMainNav.vue';
import SidebarSettingsNav from '@/components/shell/SidebarSettingsNav.vue';
import { firstAccessibleSettingsPath } from '@/lib/navigation';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const props = withDefaults(
  defineProps<{
    mode?: 'desktop' | 'mobile';
  }>(),
  {
    mode: 'desktop',
  },
);

const emit = defineEmits<{
  navigate: [];
}>();

const { t } = useI18n();
const displayVersion =
  typeof __APP_VERSION__ === 'string' && __APP_VERSION__.length > 0
    ? `v${__APP_VERSION__}`
    : t('app.version');
const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();

const isSettingsRoute = computed(() => route.path.startsWith('/settings'));
const isCollapsed = computed(() => props.mode === 'desktop' && shell.collapsed && !isSettingsRoute.value);

const firstAccessibleSettingsRoute = computed(() =>
  firstAccessibleSettingsPath((perms) => auth.hasAnyPermission(perms), shell.lastSettingsRoute),
);

const canAccessSettings = computed(() => firstAccessibleSettingsRoute.value !== null);

function isActive(to: string): boolean {
  if (to === '/') return route.path === '/';
  return route.path === to || route.path.startsWith(`${to}/`);
}

function goTo(to: string): void {
  void router.push(to);
  emit('navigate');
}

function exitSettings(): void {
  void router.push(shell.lastMainRoute || '/');
  emit('navigate');
}
</script>

<template>
  <div class="flex h-full flex-col bg-rail text-rail-fg select-none">
    <!-- 56px Rail Header (v1 style) -->
    <div class="flex h-14 shrink-0 items-center justify-between border-b border-rail-border px-3.5">
      <template v-if="isSettingsRoute">
        <button
          type="button"
          class="inline-flex min-h-[36px] items-center gap-2 rounded-md px-2 py-1.5 text-sm font-medium text-rail-muted hover:bg-rail-hover hover:text-rail-fg transition-colors cursor-pointer"
          @click="exitSettings"
        >
          <ArrowLeft class="h-4 w-4 shrink-0" />
          <span class="truncate">{{ t('nav.items.backToMarquee') }}</span>
        </button>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            v-if="mode === 'mobile'"
            type="button"
            class="flex h-9 w-9 items-center justify-center rounded-md text-rail-muted hover:bg-rail-hover hover:text-rail-fg cursor-pointer"
            :aria-label="t('nav.closeMenu')"
            @click="emit('navigate')"
          >
            <X class="h-4 w-4" />
          </button>
        </div>
      </template>

      <template v-else-if="isCollapsed">
        <UiTooltip :label="t('nav.expandSidebar')" side="right">
          <button
            type="button"
            class="mx-auto flex h-9 w-9 items-center justify-center rounded-md cursor-pointer"
            :aria-label="t('nav.expandSidebar')"
            @click="shell.toggleCollapsed()"
          >
            <MarqueeLogo :show-wordmark="false" compact />
          </button>
        </UiTooltip>
      </template>

      <template v-else>
        <button
          type="button"
          class="flex items-center text-left cursor-pointer min-w-0"
          aria-label="Go to Marquee Dashboard"
          @click="goTo('/')"
        >
          <MarqueeLogo />
        </button>

        <button
          v-if="mode === 'desktop'"
          type="button"
          class="flex h-8 w-8 items-center justify-center text-rail-muted hover:bg-rail-hover hover:text-rail-fg rounded-md transition-colors cursor-pointer shrink-0"
          :aria-label="t('nav.collapseSidebar')"
          @click="shell.toggleCollapsed()"
        >
          <PanelLeftClose class="h-4 w-4" />
        </button>

        <button
          v-else
          type="button"
          class="flex h-9 w-9 items-center justify-center rounded-md text-rail-muted hover:bg-rail-hover hover:text-rail-fg cursor-pointer shrink-0"
          :aria-label="t('nav.closeMenu')"
          @click="emit('navigate')"
        >
          <X class="h-4 w-4" />
        </button>
      </template>
    </div>

    <!-- Settings Inline Live Filter -->
    <div
      v-if="isSettingsRoute"
      class="px-3 pt-3 pb-1 shrink-0"
    >
      <div class="relative flex items-center">
        <Search class="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-rail-muted" />
        <input
          v-model="shell.settingsFilterQuery"
          type="search"
          :aria-label="t('nav.settingsFilterPlaceholder')"
          :placeholder="t('nav.settingsFilterPlaceholder')"
          class="h-10 sm:h-8 w-full rounded-md border border-rail-border bg-bg pl-8 pr-2 text-base sm:text-xs text-fg placeholder:text-muted focus:border-accent focus:outline-none focus:ring-1 focus:ring-accent"
        />
      </div>
    </div>

    <!-- Scrollable Navigation Body -->
    <nav
      class="flex-1 overflow-y-auto p-3 flex flex-col gap-0.5"
      :class="isCollapsed ? 'px-2' : ''"
    >
      <SidebarSettingsNav
        v-if="isSettingsRoute"
        :mode="mode"
        :is-active="isActive"
        @go-to="goTo"
      />
      <SidebarMainNav
        v-else
        :mode="mode"
        :is-collapsed="isCollapsed"
        :is-active="isActive"
        @go-to="goTo"
      />
    </nav>

    <!-- Pinned Sidebar Footer -->
    <div class="border-t border-rail-border p-2 shrink-0">
      <div
        v-if="isSettingsRoute"
        class="flex items-center justify-between px-2 py-1.5 font-mono text-[11px] text-rail-muted"
      >
        <span>{{ displayVersion }}</span>
        <span
          class="inline-flex items-center gap-1.5"
          :class="shell.sseConnected ? 'text-ok' : 'text-rail-muted'"
        >
          <span
            class="h-1.5 w-1.5 rounded-full"
            :class="shell.sseConnected ? 'bg-ok live-dot' : 'bg-rail-muted'"
          />
          {{
            shell.sseConnected
              ? t('nav.sseLive')
              : shell.sseConnecting
                ? t('nav.sseConnecting')
                : t('nav.sseOffline')
          }}
        </span>
      </div>

      <UiTooltip
        v-else-if="canAccessSettings"
        :label="
          shell.totalHealthCount > 0
            ? t('nav.healthNoticesTooltip', { count: shell.totalHealthCount })
            : t('nav.items.settings')
        "
        :disabled="!isCollapsed"
      >
        <button
          type="button"
          :aria-label="
            isCollapsed
              ? shell.totalHealthCount > 0
                ? t('nav.healthNoticesTooltip', { count: shell.totalHealthCount })
                : t('nav.items.settings')
              : undefined
          "
          class="relative flex items-center rounded-md transition-colors cursor-pointer text-rail-muted hover:bg-rail-hover hover:text-rail-fg"
          :class="[
            isCollapsed ? 'mx-auto h-10 w-10 justify-center p-0' : 'w-full gap-2.5 px-3 text-left text-sm font-medium',
            mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-1.5' : '',
          ]"
          @click="firstAccessibleSettingsRoute && goTo(firstAccessibleSettingsRoute)"
        >
          <Settings class="h-4 w-4 shrink-0" />
          <template v-if="isCollapsed">
            <span
              v-if="shell.highestHealthSeverity"
              class="absolute top-1.5 right-1.5 h-2 w-2 rounded-full"
              :class="shell.highestHealthSeverity === 'err' ? 'bg-err' : 'bg-warn'"
            />
          </template>
          <template v-else>
            <span class="flex-1 truncate">{{ t('nav.items.settings') }}</span>
            <span
              v-if="shell.totalHealthCount > 0"
              class="inline-flex min-w-5 items-center justify-center rounded-full px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none"
              :style="
                shell.highestHealthSeverity === 'err'
                  ? { backgroundColor: 'var(--err-soft)', color: 'var(--err)' }
                  : { backgroundColor: 'var(--warn-soft)', color: 'var(--warn)' }
              "
            >
              {{ shell.totalHealthCount }}<span class="sr-only"> notices</span>
            </span>
          </template>
        </button>
      </UiTooltip>
    </div>
  </div>
</template>

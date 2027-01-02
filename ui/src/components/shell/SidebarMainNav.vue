<script setup lang="ts">
import { computed } from 'vue';
import {
  BarChart3,
  BookOpen,
  Calendar,
  Clock,
  Compass,
  Download,
  FileQuestion,
  Film,
  Headphones,
  Home,
  Inbox,
  Layers,
  LayoutGrid,
  Music,
  Radio,
  Search,
  Sparkles,
  Tv,
} from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import UiTooltip from '@/components/primitives/UiTooltip.vue';
import { ACTIVITY_NAV_ITEMS, type ActivityIconName } from '@/lib/navigation';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

defineProps<{
  mode: 'desktop' | 'mobile';
  isCollapsed: boolean;
  isActive: (to: string) => boolean;
}>();

const emit = defineEmits<{
  goTo: [to: string];
}>();

const { t } = useI18n();
const auth = useAuthStore();
const shell = useShellStore();

const visibleActivityItems = computed(() =>
  ACTIVITY_NAV_ITEMS.filter((item) => {
    if (item.operatorOnly && auth.isRequesterMode) return false;
    if (item.requiresActivityMonitor && !shell.activityMonitorEnabled) return false;
    if (item.permissions && item.permissions.length > 0) {
      return auth.hasAnyPermission(item.permissions);
    }
    return !item.permission || auth.hasPermission(item.permission);
  }),
);

const requestsBadgeCount = computed(() =>
  auth.hasPermission('requests.manage') ? shell.pendingRequestsCount : shell.myPendingRequestsCount,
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

function activityIcon(icon: ActivityIconName) {
  switch (icon) {
    case 'queue':
      return Download;
    case 'streaming':
      return Radio;
    case 'wanted':
      return Clock;
    case 'unmatched':
      return FileQuestion;
    case 'requests':
      return Inbox;
    case 'calendar':
      return Calendar;
    case 'collections':
      return LayoutGrid;
    case 'discover':
      return Compass;
    case 'analytics':
      return BarChart3;
  }
}
</script>

<template>
  <!-- Overview: Dashboard -->
  <UiTooltip
    :label="auth.isRequesterMode ? t('nav.items.home') : t('nav.items.dashboard')"
    :disabled="!isCollapsed"
  >
    <button
      type="button"
      :aria-label="auth.isRequesterMode ? t('nav.items.home') : t('nav.items.dashboard')"
      :aria-current="isActive('/') ? 'page' : undefined"
      class="relative flex items-center rounded-md transition-colors cursor-pointer"
      :class="[
        isCollapsed ? 'mx-auto h-10 w-10 justify-center p-0' : 'w-full gap-2.5 px-3 text-left text-sm',
        mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-2' : '',
        isActive('/')
          ? 'bg-rail-hover text-rail-fg font-medium'
          : 'text-rail-muted font-normal hover:bg-rail-hover/60 hover:text-rail-fg',
      ]"
      @click="emit('goTo', '/')"
    >
      <Home class="h-4 w-4 shrink-0" />
      <span v-if="!isCollapsed" class="flex-1 truncate">{{
        auth.isRequesterMode ? t('nav.items.home') : t('nav.items.dashboard')
      }}</span>
    </button>
  </UiTooltip>

  <!-- Full-Page Search -->
  <UiTooltip v-if="auth.hasPermission('library.view')" label="Search" :disabled="!isCollapsed">
    <button
      type="button"
      aria-label="Search"
      :aria-current="isActive('/search') ? 'page' : undefined"
      class="relative flex items-center rounded-md transition-colors cursor-pointer"
      :class="[
        isCollapsed ? 'mx-auto h-10 w-10 justify-center p-0' : 'w-full gap-2.5 px-3 text-left text-sm',
        mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-2' : '',
        isActive('/search')
          ? 'bg-rail-hover text-rail-fg font-medium'
          : 'text-rail-muted font-normal hover:bg-rail-hover/60 hover:text-rail-fg',
      ]"
      @click="emit('goTo', '/search')"
    >
      <Search class="h-4 w-4 shrink-0" />
      <span v-if="!isCollapsed" class="flex-1 truncate">Search</span>
    </button>
  </UiTooltip>

  <!-- Physical Libraries -->
  <template v-if="shell.libraries.length > 0">
    <div v-if="isCollapsed" class="my-2 mx-2 border-t border-rail-border" />
    <div v-else class="mt-3 mb-1 px-3 rail-micro-label">
      {{ t('nav.sections.libraries') }}
    </div>

    <UiTooltip
      v-for="lib in shell.libraries"
      :key="`lib-${lib.id}`"
      :label="lib.name"
      :disabled="!isCollapsed"
    >
      <button
        type="button"
        :aria-label="lib.name"
        :aria-current="isActive(`/library/${lib.id}`) ? 'page' : undefined"
        class="relative flex items-center rounded-md transition-colors cursor-pointer"
        :class="[
          isCollapsed ? 'mx-auto h-10 w-10 justify-center p-0' : 'w-full gap-2.5 px-3 text-left text-sm',
          mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-1.5' : '',
          isActive(`/library/${lib.id}`)
            ? 'bg-rail-hover text-rail-fg font-medium'
            : 'text-rail-muted font-normal hover:bg-rail-hover/60 hover:text-rail-fg',
        ]"
        @click="emit('goTo', `/library/${lib.id}`)"
      >
        <component :is="libraryIcon(lib.media_type)" class="h-4 w-4 shrink-0" />
        <template v-if="!isCollapsed">
          <span class="flex-1 truncate">{{ lib.name }}</span>
        </template>
      </button>
    </UiTooltip>
  </template>

  <!-- Virtual Libraries (omitted when empty) -->
  <template v-if="shell.virtualLibraries.some((v) => v.enabled)">
    <div v-if="isCollapsed" class="my-2 mx-2 border-t border-rail-border" />
    <div v-else class="mt-3 mb-1 px-3 rail-micro-label">
      {{ t('nav.sections.virtual') }}
    </div>

    <UiTooltip
      v-for="vlib in shell.virtualLibraries.filter((v) => v.enabled)"
      :key="`vlib-${vlib.id}`"
      :label="vlib.name"
      :disabled="!isCollapsed"
    >
      <button
        type="button"
        :aria-label="vlib.name"
        :aria-current="isActive(`/virtual-library/${vlib.id}`) ? 'page' : undefined"
        class="relative flex items-center rounded-md transition-colors cursor-pointer"
        :class="[
          isCollapsed ? 'mx-auto h-10 w-10 justify-center p-0' : 'w-full gap-2.5 px-3 text-left text-sm',
          mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-1.5' : '',
          isActive(`/virtual-library/${vlib.id}`)
            ? 'bg-rail-hover text-rail-fg font-medium'
            : 'text-rail-muted font-normal hover:bg-rail-hover/60 hover:text-rail-fg',
        ]"
        @click="emit('goTo', `/virtual-library/${vlib.id}`)"
      >
        <Layers class="h-4 w-4 shrink-0" />
        <template v-if="!isCollapsed">
          <span class="flex-1 truncate">{{ vlib.name }}</span>
        </template>
      </button>
    </UiTooltip>
  </template>

  <!-- Activity (Operational Priority Order) -->
  <div v-if="isCollapsed" class="my-2 mx-2 border-t border-rail-border" />
  <div v-else class="mt-3 mb-1 px-3 rail-micro-label">
    {{ t('nav.sections.activity') }}
  </div>

  <UiTooltip
    v-for="item in visibleActivityItems"
    :key="item.id"
    :label="t(item.labelKey)"
    :disabled="!isCollapsed"
  >
    <button
      type="button"
      :aria-label="t(item.labelKey)"
      :aria-current="isActive(item.to) ? 'page' : undefined"
      class="relative flex items-center rounded-md transition-colors cursor-pointer"
      :class="[
        isCollapsed ? 'mx-auto h-10 w-10 justify-center p-0' : 'w-full gap-2.5 px-3 text-left text-sm',
        mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-1.5' : '',
        isActive(item.to)
          ? 'bg-rail-hover text-rail-fg font-medium'
          : 'text-rail-muted font-normal hover:bg-rail-hover/60 hover:text-rail-fg',
      ]"
      @click="emit('goTo', item.to)"
    >
      <component :is="activityIcon(item.icon)" class="h-4 w-4 shrink-0" />

      <!-- Collapsed status dots -->
      <template v-if="isCollapsed">
        <span
          v-if="item.id === 'queue' && shell.queueSummary.active_count > 0"
          class="absolute top-1.5 right-1.5 h-2 w-2 rounded-full"
          :class="shell.queueSummary.failed_count > 0 ? 'bg-err' : 'bg-ok live-dot'"
        />
        <span
          v-else-if="item.id === 'unmatched' && shell.unmatchedCount > 0"
          class="absolute top-1.5 right-1.5 h-2 w-2 rounded-full bg-warn"
        />
        <span
          v-else-if="item.id === 'requests' && requestsBadgeCount > 0"
          class="absolute top-1.5 right-1.5 h-2 w-2 rounded-full bg-accent"
        />
      </template>

      <!-- Expanded labels & live telemetry badges -->
      <template v-else>
        <span class="flex-1 truncate">{{ t(item.labelKey) }}</span>

        <span
          v-if="item.id === 'queue' && shell.queueSummary.active_count > 0"
          class="inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none"
          :style="
            shell.queueSummary.failed_count > 0
              ? { backgroundColor: 'var(--err-soft)', color: 'var(--err)' }
              : { backgroundColor: 'var(--ok-soft)', color: 'var(--ok)' }
          "
        >
          <span
            class="h-1.5 w-1.5 rounded-full"
            :class="shell.queueSummary.failed_count > 0 ? 'bg-err' : 'bg-ok live-dot'"
          />
          {{ shell.queueSummary.active_count }}
        </span>

        <span
          v-else-if="item.id === 'unmatched' && shell.unmatchedCount > 0"
          class="inline-flex min-w-5 items-center justify-center rounded-full px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none bg-warn-soft text-warn"
        >
          {{ shell.unmatchedCount }}
        </span>

        <span
          v-else-if="item.id === 'requests' && requestsBadgeCount > 0"
          class="inline-flex min-w-5 items-center justify-center rounded-full px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none bg-accent-soft text-accent"
        >
          {{ requestsBadgeCount }}
        </span>
      </template>
    </button>
  </UiTooltip>
</template>

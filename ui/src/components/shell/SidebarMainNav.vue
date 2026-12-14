<script setup lang="ts">
import { computed } from 'vue';
import {
  BookOpen,
  Calendar,
  Clock,
  Compass,
  Download,
  FileQuestion,
  Film,
  Headphones,
  Home,
  Layers,
  LayoutGrid,
  Music,
  Sparkles,
  Tv,
} from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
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
  ACTIVITY_NAV_ITEMS.filter((item) => !item.permission || auth.hasPermission(item.permission)),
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
    case 'wanted':
      return Clock;
    case 'unmatched':
      return FileQuestion;
    case 'calendar':
      return Calendar;
    case 'collections':
      return LayoutGrid;
    case 'discover':
      return Compass;
  }
}
</script>

<template>
  <!-- Overview: Dashboard -->
  <button
    type="button"
    :aria-label="t('nav.items.dashboard')"
    :aria-current="isActive('/') ? 'page' : undefined"
    class="relative flex w-full items-center transition-colors cursor-pointer"
    :class="[
      isCollapsed ? 'justify-center py-2.5' : 'gap-2.5 px-3.5 text-left text-[13px]',
      mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-1.5' : '',
      isActive('/')
        ? 'bg-rail-hover text-rail-fg font-semibold'
        : 'text-rail-muted font-medium hover:bg-rail-hover hover:text-rail-fg',
    ]"
    @click="emit('goTo', '/')"
  >
    <span
      v-if="isActive('/')"
      class="absolute inset-y-0 left-0 w-[2px] bg-accent"
      aria-hidden="true"
    />
    <Home class="h-4 w-4 shrink-0" />
    <span v-if="!isCollapsed" class="flex-1 truncate">{{ t('nav.items.dashboard') }}</span>
  </button>

  <!-- Physical Libraries -->
  <template v-if="shell.libraries.length > 0">
    <div v-if="isCollapsed" class="my-2 mx-3 border-t border-rail-border" />
    <div v-else class="mt-3.5 mb-1 px-3.5 rail-micro-label">
      {{ t('nav.sections.libraries') }}
    </div>

    <button
      v-for="lib in shell.libraries"
      :key="`lib-${lib.id}`"
      type="button"
      :aria-label="lib.name"
      :aria-current="isActive(`/library/${lib.id}`) ? 'page' : undefined"
      class="relative flex w-full items-center transition-colors cursor-pointer"
      :class="[
        isCollapsed ? 'justify-center py-2.5' : 'gap-2.5 px-3.5 text-left text-[13px]',
        mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-1.5' : '',
        isActive(`/library/${lib.id}`)
          ? 'bg-rail-hover text-rail-fg font-semibold'
          : 'text-rail-muted font-medium hover:bg-rail-hover hover:text-rail-fg',
      ]"
      @click="emit('goTo', `/library/${lib.id}`)"
    >
      <span
        v-if="isActive(`/library/${lib.id}`)"
        class="absolute inset-y-0 left-0 w-[2px] bg-accent"
        aria-hidden="true"
      />
      <component :is="libraryIcon(lib.media_type)" class="h-4 w-4 shrink-0" />
      <template v-if="!isCollapsed">
        <span class="flex-1 truncate">{{ lib.name }}</span>
      </template>
    </button>
  </template>

  <!-- Virtual Libraries (omitted when empty) -->
  <template v-if="shell.virtualLibraries.some((v) => v.enabled)">
    <div v-if="isCollapsed" class="my-2 mx-3 border-t border-rail-border" />
    <div v-else class="mt-3.5 mb-1 px-3.5 rail-micro-label">
      {{ t('nav.sections.virtual') }}
    </div>

    <button
      v-for="vlib in shell.virtualLibraries.filter((v) => v.enabled)"
      :key="`vlib-${vlib.id}`"
      type="button"
      :aria-label="vlib.name"
      :aria-current="isActive(`/virtual-library/${vlib.id}`) ? 'page' : undefined"
      class="relative flex w-full items-center transition-colors cursor-pointer"
      :class="[
        isCollapsed ? 'justify-center py-2.5' : 'gap-2.5 px-3.5 text-left text-[13px]',
        mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-1.5' : '',
        isActive(`/virtual-library/${vlib.id}`)
          ? 'bg-rail-hover text-rail-fg font-semibold'
          : 'text-rail-muted font-medium hover:bg-rail-hover hover:text-rail-fg',
      ]"
      @click="emit('goTo', `/virtual-library/${vlib.id}`)"
    >
      <span
        v-if="isActive(`/virtual-library/${vlib.id}`)"
        class="absolute inset-y-0 left-0 w-[2px] bg-accent"
        aria-hidden="true"
      />
      <Layers class="h-4 w-4 shrink-0" />
      <template v-if="!isCollapsed">
        <span class="flex-1 truncate">{{ vlib.name }}</span>
      </template>
    </button>
  </template>

  <!-- Activity (Operational Priority Order) -->
  <div v-if="isCollapsed" class="my-2 mx-3 border-t border-rail-border" />
  <div v-else class="mt-3.5 mb-1 px-3.5 rail-micro-label">
    {{ t('nav.sections.activity') }}
  </div>

  <button
    v-for="item in visibleActivityItems"
    :key="item.id"
    type="button"
    :aria-label="t(item.labelKey)"
    :aria-current="isActive(item.to) ? 'page' : undefined"
    class="relative flex w-full items-center transition-colors cursor-pointer"
    :class="[
      isCollapsed ? 'justify-center py-2.5' : 'gap-2.5 px-3.5 text-left text-[13px]',
      mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-1.5' : '',
      isActive(item.to)
        ? 'bg-rail-hover text-rail-fg font-semibold'
        : 'text-rail-muted font-medium hover:bg-rail-hover hover:text-rail-fg',
    ]"
    @click="emit('goTo', item.to)"
  >
    <span
      v-if="isActive(item.to)"
      class="absolute inset-y-0 left-0 w-[2px] bg-accent"
      aria-hidden="true"
    />
    <component :is="activityIcon(item.icon)" class="h-4 w-4 shrink-0" />

    <!-- Collapsed status dots -->
    <template v-if="isCollapsed">
      <span
        v-if="item.id === 'queue' && shell.queueSummary.active_count > 0"
        class="absolute top-1.5 right-3.5 h-2 w-2 rounded-full"
        :class="shell.queueSummary.failed_count > 0 ? 'bg-err' : 'bg-ok live-dot'"
      />
      <span
        v-else-if="item.id === 'unmatched' && shell.unmatchedCount > 0"
        class="absolute top-1.5 right-3.5 h-2 w-2 rounded-full bg-warn"
      />
    </template>

    <!-- Expanded labels & live telemetry badges -->
    <template v-else>
      <span class="flex-1 truncate">{{ t(item.labelKey) }}</span>

      <span
        v-if="item.id === 'queue' && shell.queueSummary.active_count > 0"
        class="inline-flex items-center gap-1.5 px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none rounded-chip"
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
        class="px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none rounded-chip bg-warn-soft text-warn"
      >
        {{ shell.unmatchedCount }}
      </span>
    </template>
  </button>
</template>

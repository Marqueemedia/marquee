<script setup lang="ts">
import { computed } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import {
  ArrowLeft,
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
  PanelLeftClose,
  Search,
  Settings,
  Sparkles,
  Tv,
  X,
} from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import MarqueeLogo from '@/components/MarqueeLogo.vue';
import {
  ACTIVITY_NAV_ITEMS,
  type ActivityIconName,
  SETTINGS_NAV_GROUPS,
} from '@/lib/navigation';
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
const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();

const isSettingsRoute = computed(() => route.path.startsWith('/settings'));
const isCollapsed = computed(() => props.mode === 'desktop' && shell.collapsed && !isSettingsRoute.value);

const visibleActivityItems = computed(() =>
  ACTIVITY_NAV_ITEMS.filter((item) => !item.permission || auth.hasPermission(item.permission)),
);

const filteredSettingsGroups = computed(() => {
  const q = shell.settingsFilterQuery.trim().toLowerCase();
  return SETTINGS_NAV_GROUPS.map((group) => {
    const groupLabel = t(group.labelKey).toLowerCase();
    const items = group.items.filter((item) => {
      if (!auth.hasAnyPermission(item.permissions)) return false;
      if (!q) return true;
      const label = t(item.labelKey).toLowerCase();
      const desc = t(item.descKey).toLowerCase();
      return (
        label.includes(q) ||
        desc.includes(q) ||
        groupLabel.includes(q) ||
        item.keywords.some((kw) => kw.includes(q))
      );
    });
    return { ...group, items };
  }).filter((group) => group.items.length > 0);
});

const canAccessSettings = computed(() =>
  SETTINGS_NAV_GROUPS.some((g) => g.items.some((i) => auth.hasAnyPermission(i.permissions))),
);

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
  <div class="flex h-full flex-col bg-rail text-rail-fg select-none">
    <!-- 52px Rail Header -->
    <div class="flex h-[52px] shrink-0 items-center justify-between border-b border-rail-border px-3.5">
      <template v-if="isSettingsRoute">
        <button
          type="button"
          class="inline-flex min-h-[36px] items-center gap-2 text-xs font-medium text-rail-fg hover:underline cursor-pointer"
          @click="exitSettings"
        >
          <ArrowLeft class="h-4 w-4 text-accent shrink-0" />
          <span class="truncate">{{ t('nav.items.backToMarquee') }}</span>
        </button>
        <div class="flex items-center gap-1.5 shrink-0">
          <span class="rail-micro-label">{{ t('nav.sections.settings') }}</span>
          <button
            v-if="mode === 'mobile'"
            type="button"
            class="flex h-10 w-10 items-center justify-center text-rail-muted hover:text-rail-fg cursor-pointer"
            :aria-label="t('nav.closeMenu')"
            @click="emit('navigate')"
          >
            <X class="h-4 w-4" />
          </button>
        </div>
      </template>

      <template v-else-if="isCollapsed">
        <button
          type="button"
          class="mx-auto flex h-8 w-8 items-center justify-center rounded-ui cursor-pointer"
          :aria-label="t('nav.expandSidebar')"
          @click="shell.toggleCollapsed()"
        >
          <MarqueeLogo :show-wordmark="false" compact />
        </button>
      </template>

      <template v-else>
        <button
          type="button"
          class="flex items-center text-left cursor-pointer min-w-0"
          @click="goTo('/')"
        >
          <MarqueeLogo />
        </button>

        <button
          v-if="mode === 'desktop'"
          type="button"
          class="flex h-7 w-7 items-center justify-center text-rail-muted hover:bg-rail-hover hover:text-rail-fg rounded-ui cursor-pointer shrink-0"
          :aria-label="t('nav.collapseSidebar')"
          @click="shell.toggleCollapsed()"
        >
          <PanelLeftClose class="h-4 w-4" />
        </button>

        <button
          v-else
          type="button"
          class="flex h-10 w-10 items-center justify-center text-rail-muted hover:text-rail-fg cursor-pointer shrink-0"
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
      class="border-b border-rail-border px-3 py-2 shrink-0"
    >
      <div class="relative flex items-center">
        <Search class="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-rail-muted" />
        <input
          v-model="shell.settingsFilterQuery"
          type="search"
          :aria-label="t('nav.settingsFilterPlaceholder')"
          :placeholder="t('nav.settingsFilterPlaceholder')"
          class="h-9 sm:h-8 w-full border border-rail-border bg-bg pl-8 pr-2 text-base sm:text-xs text-fg placeholder:text-subtle rounded-ui focus:border-border-strong focus:outline-none"
        />
      </div>
    </div>

    <!-- Scrollable Navigation Body -->
    <nav class="flex-1 overflow-y-auto py-2.5 flex flex-col gap-0.5">
      <!-- SETTINGS MODE -->
      <template v-if="isSettingsRoute">
        <template v-if="filteredSettingsGroups.length > 0">
          <div
            v-for="(group, idx) in filteredSettingsGroups"
            :key="group.id"
            :class="idx > 0 ? 'mt-3 pt-2.5 border-t border-rail-border' : ''"
          >
            <div class="rail-micro-label px-3.5 mb-1">
              {{ t(group.labelKey) }}
            </div>
            <button
              v-for="item in group.items"
              :key="item.id"
              type="button"
              :aria-current="isActive(item.to) ? 'page' : undefined"
              class="relative flex w-full items-center gap-2.5 px-3.5 text-left text-[13px] transition-colors cursor-pointer"
              :class="[
                mode === 'mobile' ? 'min-h-[40px] py-2' : 'py-1.5',
                isActive(item.to)
                  ? 'bg-rail-hover text-rail-fg font-semibold'
                  : 'text-rail-muted font-medium hover:bg-rail-hover hover:text-rail-fg',
              ]"
              @click="goTo(item.to)"
            >
              <span
                v-if="isActive(item.to)"
                class="absolute inset-y-0 left-0 w-[2px] bg-accent"
                aria-hidden="true"
              />
              <span class="flex-1 truncate">{{ t(item.labelKey) }}</span>
              <span
                v-if="shell.healthForPrefix(item.actionPrefixes)"
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none rounded-chip"
                :style="{
                  backgroundColor:
                    shell.healthForPrefix(item.actionPrefixes)?.tone === 'err'
                      ? 'var(--err-soft)'
                      : 'var(--warn-soft)',
                  color:
                    shell.healthForPrefix(item.actionPrefixes)?.tone === 'err'
                      ? 'var(--err)'
                      : 'var(--warn)',
                }"
              >
                {{ shell.healthForPrefix(item.actionPrefixes)?.count }}
              </span>
            </button>
          </div>
        </template>

        <div
          v-else
          class="px-4 py-6 text-center text-xs text-rail-muted"
        >
          {{ t('nav.settingsNoMatches', { query: shell.settingsFilterQuery.trim() }) }}
        </div>
      </template>

      <!-- MAIN APP MODE -->
      <template v-else>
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
          @click="goTo('/')"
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
          <div
            v-if="isCollapsed"
            class="my-2 mx-3 border-t border-rail-border"
          />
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
            @click="goTo(`/library/${lib.id}`)"
          >
            <span
              v-if="isActive(`/library/${lib.id}`)"
              class="absolute inset-y-0 left-0 w-[2px] bg-accent"
              aria-hidden="true"
            />
            <component :is="libraryIcon(lib.media_type)" class="h-4 w-4 shrink-0" />
            <template v-if="!isCollapsed">
              <span class="flex-1 truncate">{{ lib.name }}</span>
              <span
                v-if="typeof lib.item_count === 'number'"
                class="font-mono text-[11px] tabular-nums text-rail-muted"
              >
                {{ lib.item_count }}
              </span>
            </template>
          </button>
        </template>

        <!-- Virtual Libraries (omitted when empty) -->
        <template v-if="shell.virtualLibraries.some((v) => v.enabled)">
          <div
            v-if="isCollapsed"
            class="my-2 mx-3 border-t border-rail-border"
          />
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
            @click="goTo(`/virtual-library/${vlib.id}`)"
          >
            <span
              v-if="isActive(`/virtual-library/${vlib.id}`)"
              class="absolute inset-y-0 left-0 w-[2px] bg-accent"
              aria-hidden="true"
            />
            <Layers class="h-4 w-4 shrink-0" />
            <template v-if="!isCollapsed">
              <span class="flex-1 truncate">{{ vlib.name }}</span>
              <span
                v-if="typeof vlib.item_count === 'number'"
                class="font-mono text-[11px] tabular-nums text-rail-muted"
              >
                {{ vlib.item_count }}
              </span>
            </template>
          </button>
        </template>

        <!-- Activity (Operational Priority Order) -->
        <div
          v-if="isCollapsed"
          class="my-2 mx-3 border-t border-rail-border"
        />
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
          @click="goTo(item.to)"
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
    </nav>

    <!-- Pinned Sidebar Footer -->
    <div class="border-t border-rail-border py-1.5 shrink-0">
      <div
        v-if="isSettingsRoute"
        class="flex items-center justify-between px-3.5 py-1.5 font-mono text-[11px] text-rail-muted"
      >
        <span>{{ t('app.version') }}</span>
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

      <button
        v-else-if="canAccessSettings"
        type="button"
        :aria-label="
          shell.totalHealthCount > 0
            ? t('nav.healthNoticesTooltip', { count: shell.totalHealthCount })
            : t('nav.items.settings')
        "
        class="relative flex w-full items-center transition-colors cursor-pointer text-rail-muted hover:bg-rail-hover hover:text-rail-fg"
        :class="[
          isCollapsed ? 'justify-center py-2.5' : 'gap-2.5 px-3.5 text-left text-[13px] font-medium',
          mode === 'mobile' ? 'min-h-[40px] py-2' : !isCollapsed ? 'py-1.5' : '',
        ]"
        @click="goTo('/settings/general')"
      >
        <Settings class="h-4 w-4 shrink-0" />
        <template v-if="isCollapsed">
          <span
            v-if="shell.highestHealthSeverity"
            class="absolute top-1.5 right-3.5 h-2 w-2 rounded-full"
            :class="shell.highestHealthSeverity === 'err' ? 'bg-err' : 'bg-warn'"
          />
        </template>
        <template v-else>
          <span class="flex-1 truncate">{{ t('nav.items.settings') }}</span>
          <span
            v-if="shell.totalHealthCount > 0"
            class="px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none rounded-chip"
            :style="
              shell.highestHealthSeverity === 'err'
                ? { backgroundColor: 'var(--err-soft)', color: 'var(--err)' }
                : { backgroundColor: 'var(--warn-soft)', color: 'var(--warn)' }
            "
          >
            {{ shell.totalHealthCount }}
          </span>
        </template>
      </button>
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * Upcoming episodes and movie release calendar view (`/calendar`).
 *
 * Uses `useAuthStore` and `useShellStore` to browse month/agenda schedules, inspect release
 * details in a slide-over, copy personal iCalendar feed URLs, and trigger searches.
 * Route requires `calendar.view`; search triggers require `queue.manage` and `auth.canWrite`.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import {
  ArrowUpRight,
  CalendarDays,
  Check,
  ChevronLeft,
  ChevronRight,
  Copy,
  KeyRound,
  Loader2,
  RefreshCw,
  Search,
  SlidersHorizontal,
  Zap,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import SlideOverInspector from '@/components/primitives/SlideOverInspector.vue';
import { type LifecycleTone, toneColorVar } from '@/components/primitives/types';
import { automaticSearch } from '@/api/acquisition';
import {
  calendarFeedUrl,
  getCalendar,
  getCalendarFeedToken,
  rotateCalendarFeedToken,
  type CalendarEntryResponse,
} from '@/api/dashboard';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { episodeCode, formatDate } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const auth = useAuthStore();
const shell = useShellStore();
const canSearchQueue = computed(() => auth.hasPermission('queue.manage') && auth.canWrite);
const canRotateFeedToken = computed(() => auth.hasPermission('calendar.view') && auth.canWrite);

type ViewMode = 'month' | 'week' | 'agenda';
const viewMode = ref<ViewMode>('month');
const anchorDate = ref<Date>(new Date());
const mediaTypeFilter = ref<'all' | 'movie' | 'series' | 'anime'>('all');
const libraryFilter = ref('all');
const includeUnmonitored = ref(false);
const searchQuery = ref('');
const mobileFiltersOpen = ref(false);
const expandedMonthDays = ref<Record<string, boolean>>({});

const loading = ref(true);
const error = ref('');
const entries = ref<CalendarEntryResponse[]>([]);
const inspected = ref<CalendarEntryResponse | null>(null);
const copiedIcal = ref(false);
const copyingIcal = ref(false);
const rotatingToken = ref(false);
const confirmRotateOpen = ref(false);
const rotateError = ref('');
const searchingEvent = ref(false);
const searchFeedback = ref('');

function toIsoDate(d: Date): string {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, '0');
  const day = String(d.getDate()).padStart(2, '0');
  return `${y}-${m}-${day}`;
}

function addDays(d: Date, delta: number): Date {
  const next = new Date(d.getFullYear(), d.getMonth(), d.getDate() + delta);
  return next;
}

const todayIso = ref(toIsoDate(new Date()));
const selectedDayIso = ref(todayIso.value);
let calendarSeq = 0;
let searchSeq = 0;

const activeFilterCount = computed(() => {
  let count = 0;
  if (searchQuery.value.trim()) count += 1;
  if (mediaTypeFilter.value !== 'all') count += 1;
  if (libraryFilter.value !== 'all') count += 1;
  if (includeUnmonitored.value) count += 1;
  return count;
});

function formatShortDay(d: Date | string): string {
  const dateObj =
    typeof d === 'string'
      ? (() => {
          const [y, m, day] = d.slice(0, 10).split('-').map(Number);
          return new Date(y!, (m ?? 1) - 1, day ?? 1);
        })()
      : d;
  return dateObj.toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric' });
}

const range = computed(() => {
  const base = anchorDate.value;
  if (viewMode.value === 'month') {
    const first = new Date(base.getFullYear(), base.getMonth(), 1);
    const last = new Date(base.getFullYear(), base.getMonth() + 1, 0);
    const gridStart = addDays(first, -first.getDay());
    const gridEnd = addDays(last, 6 - last.getDay());
    return {
      start: toIsoDate(gridStart),
      end: toIsoDate(gridEnd),
      label: base.toLocaleDateString(undefined, { month: 'long', year: 'numeric' }),
      shortLabel: base.toLocaleDateString(undefined, { month: 'short', year: 'numeric' }),
      days: (() => {
        const list: Date[] = [];
        for (let cur = new Date(gridStart); cur <= gridEnd; cur = addDays(cur, 1)) {
          list.push(new Date(cur));
        }
        return list;
      })(),
    };
  }
  if (viewMode.value === 'week') {
    const start = addDays(base, -base.getDay());
    const end = addDays(start, 6);
    const days = Array.from({ length: 7 }, (_, i) => addDays(start, i));
    const fmtShort = (d: Date) =>
      d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
    return {
      start: toIsoDate(start),
      end: toIsoDate(end),
      label: `${formatDate(start)} — ${formatDate(end)}`,
      shortLabel: `${fmtShort(start)} – ${fmtShort(end)}`,
      days,
    };
  }
  // Agenda: -7d to +35d
  const start = addDays(base, -7);
  const end = addDays(base, 35);
  const fmtShort = (d: Date) =>
    d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
  return {
    start: toIsoDate(start),
    end: toIsoDate(end),
    label: `${formatDate(start)} — ${formatDate(end)}`,
    shortLabel: `${fmtShort(start)} – ${fmtShort(end)}`,
    days: [] as Date[],
  };
});

const filteredEntries = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  return entries.value.filter((e) => {
    if (mediaTypeFilter.value !== 'all' && e.media_type !== mediaTypeFilter.value) return false;
    if (libraryFilter.value !== 'all' && String(e.library_id) !== libraryFilter.value) return false;
    if (q && !e.title.toLowerCase().includes(q) && !(e.episode_title ?? '').toLowerCase().includes(q)) {
      return false;
    }
    return true;
  });
});

const entriesByDate = computed(() => {
  const map = new Map<string, CalendarEntryResponse[]>();
  for (const e of filteredEntries.value) {
    const key = e.date.slice(0, 10);
    const list = map.get(key) ?? [];
    list.push(e);
    map.set(key, list);
  }
  return map;
});

const agendaDays = computed(() =>
  Array.from(entriesByDate.value.entries()).sort(([a], [b]) => a.localeCompare(b)),
);

const selectedDayEvents = computed(() => entriesByDate.value.get(selectedDayIso.value) ?? []);

function goToday(): void {
  const now = new Date();
  todayIso.value = toIsoDate(now);
  anchorDate.value = now;
  selectedDayIso.value = todayIso.value;
}

function toggleMonthDayExpanded(iso: string): void {
  expandedMonthDays.value = {
    ...expandedMonthDays.value,
    [iso]: !expandedMonthDays.value[iso],
  };
}

function eventTone(e: CalendarEntryResponse): LifecycleTone {
  if (!e.monitored) return 'muted';
  if (e.has_file) return 'ok';
  if (e.date.slice(0, 10) < todayIso.value) return 'err';
  return 'warn';
}

function eventStatusLabel(e: CalendarEntryResponse): string {
  if (!e.monitored) return 'Unmonitored';
  if (e.has_file) return 'Downloaded';
  if (e.date.slice(0, 10) < todayIso.value) return 'Missing';
  return 'Upcoming';
}

function stepPeriod(dir: -1 | 1): void {
  const base = anchorDate.value;
  if (viewMode.value === 'month') {
    const next = new Date(base.getFullYear(), base.getMonth() + dir, 1);
    anchorDate.value = next;
    selectedDayIso.value = toIsoDate(next);
  } else if (viewMode.value === 'week') {
    const next = addDays(base, dir * 7);
    anchorDate.value = next;
    selectedDayIso.value = toIsoDate(next);
  } else {
    anchorDate.value = addDays(base, dir * 14);
  }
}

async function loadCalendar(): Promise<void> {
  const seq = ++calendarSeq;
  todayIso.value = toIsoDate(new Date());
  loading.value = true;
  error.value = '';
  try {
    const res = await getCalendar({
      start: range.value.start,
      end: range.value.end,
      include_unmonitored: includeUnmonitored.value,
    });
    if (seq !== calendarSeq) return;
    entries.value = res;
  } catch (err) {
    if (seq !== calendarSeq) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load calendar.';
  } finally {
    if (seq === calendarSeq) {
      loading.value = false;
    }
  }
}

let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

onBeforeUnmount(() => {
  if (copyResetTimer) {
    clearTimeout(copyResetTimer);
    copyResetTimer = null;
  }
});

async function copyIcalUrl(): Promise<void> {
  if (copyingIcal.value) return;
  copyingIcal.value = true;
  error.value = '';
  try {
    const status = await getCalendarFeedToken();
    let token = status.token;
    if (!token) {
      if (!canRotateFeedToken.value) {
        error.value =
          'No personal iCal feed token exists yet, and minting one is disabled in Read-Only Safe Mode.';
        return;
      }
      token = (await rotateCalendarFeedToken()).token;
    }
    const rel = calendarFeedUrl({
      include_unmonitored: includeUnmonitored.value,
      token,
    });
    const full = typeof window !== 'undefined' ? new URL(rel, window.location.origin).toString() : rel;
    const ok = await copyToClipboard(full);
    if (ok) {
      copiedIcal.value = true;
      if (copyResetTimer) clearTimeout(copyResetTimer);
      copyResetTimer = setTimeout(() => {
        copyResetTimer = null;
        copiedIcal.value = false;
      }, 2000);
    } else {
      error.value = 'Unable to copy automatically — check browser clipboard permissions.';
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load iCal feed token.';
  } finally {
    copyingIcal.value = false;
  }
}

async function handleRotateIcalToken(): Promise<void> {
  if (rotatingToken.value) return;
  rotatingToken.value = true;
  rotateError.value = '';
  try {
    await rotateCalendarFeedToken();
    confirmRotateOpen.value = false;
    copiedIcal.value = false;
  } catch (err) {
    rotateError.value =
      err instanceof ApiClientError ? err.message : 'Failed to rotate iCal feed token.';
  } finally {
    rotatingToken.value = false;
  }
}

async function handleSearchInspected(): Promise<void> {
  if (!inspected.value || !canSearchQueue.value || searchingEvent.value) return;
  const seq = ++searchSeq;
  const ev = inspected.value;
  searchingEvent.value = true;
  searchFeedback.value = '';
  try {
    const res = await automaticSearch({
      version_target_id: String(ev.version_target_id),
      season: ev.season_number ?? undefined,
      episode: ev.episode_number ?? undefined,
    });
    if (seq !== searchSeq || inspected.value !== ev) return;
    const accepted = res.releases.filter((r) => r.accepted).length;
    const grabbed = res.grabbed ?? 0;
    const delayed = res.delayed ?? 0;
    const grabErrors = res.grab_errors?.length ?? 0;
    const parts = [
      `Searched ${res.indexers_queried} indexer(s): ${accepted} acceptable`,
      `${grabbed} grabbed`,
      `${delayed} delayed`,
    ];
    if (grabErrors > 0) parts.push(`${grabErrors} grab error(s)`);
    searchFeedback.value = `${parts.join(', ')}.`;
  } catch (err) {
    if (seq !== searchSeq || inspected.value !== ev) return;
    searchFeedback.value = err instanceof ApiClientError ? err.message : 'Search failed.';
  } finally {
    if (seq === searchSeq) {
      searchingEvent.value = false;
    }
  }
}

watch(inspected, () => {
  searchSeq += 1;
  searchingEvent.value = false;
  searchFeedback.value = '';
});

watch([range, includeUnmonitored], () => void loadCalendar());
onMounted(() => void loadCalendar());
</script>

<template>
  <div class="space-y-3 sm:space-y-4 min-w-0">
    <!-- Top Utility & Filter Bar (compact on mobile, inline on desktop) -->
    <div class="space-y-2.5 min-w-0">
      <div class="flex items-center justify-between gap-2 min-w-0">
        <!-- Mobile filter drawer toggle -->
        <button
          type="button"
          class="btn sm:hidden"
          :aria-expanded="mobileFiltersOpen"
          @click="mobileFiltersOpen = !mobileFiltersOpen"
        >
          <SlidersHorizontal class="h-3.5 w-3.5" />
          <span>Filters</span>
          <span
            v-if="activeFilterCount > 0"
            class="ml-0.5 inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-accent px-1 font-mono text-[10px] font-semibold text-accent-fg tabular-nums"
          >
            {{ activeFilterCount }}
          </span>
        </button>

        <!-- Desktop inline filters -->
        <div class="hidden sm:flex flex-wrap items-center gap-2 min-w-0">
          <div class="relative w-52">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-subtle" />
            <input
              v-model="searchQuery"
              type="search"
              aria-label="Filter calendar events"
              class="field pl-8 text-base sm:text-sm"
              placeholder="Filter events…"
            />
          </div>

          <select
            v-model="mediaTypeFilter"
            class="field w-auto max-w-full min-w-0 text-base sm:text-sm"
            aria-label="Media type"
          >
            <option value="all">All Types</option>
            <option value="movie">Movies</option>
            <option value="series">TV Series</option>
            <option value="anime">Anime</option>
          </select>

          <select
            v-model="libraryFilter"
            class="field w-auto max-w-full min-w-0 text-base sm:text-sm"
            aria-label="Library"
          >
            <option value="all">All Libraries</option>
            <option v-for="lib in shell.libraries" :key="String(lib.id)" :value="String(lib.id)">
              {{ lib.name }}
            </option>
          </select>

          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer pl-1">
            <input v-model="includeUnmonitored" type="checkbox" class="accent-[var(--accent)]" />
            <span>Include Unmonitored</span>
          </label>
        </div>

        <!-- Utility Actions -->
        <div class="flex items-center gap-1.5 shrink-0">
          <button type="button" class="btn" :disabled="copyingIcal" @click="copyIcalUrl">
            <Loader2 v-if="copyingIcal" class="h-3.5 w-3.5 animate-spin" />
            <Check v-else-if="copiedIcal" class="h-3.5 w-3.5 text-ok" />
            <Copy v-else class="h-3.5 w-3.5" />
            <span class="hidden sm:inline">{{ copiedIcal ? 'iCal Copied' : 'Copy iCal URL' }}</span>
            <span class="sm:hidden">{{ copiedIcal ? 'Copied' : 'iCal' }}</span>
          </button>

          <button
            v-if="canRotateFeedToken"
            type="button"
            class="btn"
            aria-label="Rotate iCal feed token"
            title="Rotate iCal feed token"
            :disabled="rotatingToken"
            @click="
              rotateError = '';
              confirmRotateOpen = true;
            "
          >
            <KeyRound class="h-3.5 w-3.5" />
          </button>

          <button type="button" class="btn" aria-label="Refresh calendar" :disabled="loading" @click="loadCalendar">
            <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span class="hidden sm:inline">Refresh</span>
          </button>
        </div>
      </div>

      <!-- Collapsible Mobile Filters Panel -->
      <div
        v-if="mobileFiltersOpen"
        class="sm:hidden border border-border bg-card rounded-ui p-3 space-y-2.5"
      >
        <div class="relative w-full">
          <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-subtle" />
          <input
            v-model="searchQuery"
            type="search"
            aria-label="Filter calendar events"
            class="field pl-8 text-base sm:text-sm"
            placeholder="Filter events…"
          />
        </div>

        <div class="grid grid-cols-2 gap-2">
          <select
            v-model="mediaTypeFilter"
            class="field w-full min-w-0 text-base sm:text-sm"
            aria-label="Media type"
          >
            <option value="all">All Types</option>
            <option value="movie">Movies</option>
            <option value="series">TV Series</option>
            <option value="anime">Anime</option>
          </select>

          <select
            v-model="libraryFilter"
            class="field w-full min-w-0 text-base sm:text-sm"
            aria-label="Library"
          >
            <option value="all">All Libraries</option>
            <option v-for="lib in shell.libraries" :key="String(lib.id)" :value="String(lib.id)">
              {{ lib.name }}
            </option>
          </select>
        </div>

        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="includeUnmonitored" type="checkbox" class="accent-[var(--accent)]" />
          <span>Include Unmonitored</span>
        </label>
      </div>
    </div>

    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <!-- Unified Calendar Surface with Integrated Header -->
    <section class="border border-border bg-card rounded-ui overflow-hidden min-w-0">
      <!-- Integrated Calendar Header -->
      <header class="px-3 py-2.5 sm:px-4 sm:py-3 border-b border-border bg-obi/60 space-y-2.5 sm:space-y-0">
        <!-- Desktop Header Row -->
        <div class="hidden sm:flex flex-wrap items-center justify-between gap-3">
          <div class="flex items-center gap-3 min-w-0">
            <div class="inline-flex items-center border border-border rounded-ui bg-card p-0.5">
              <button
                type="button"
                class="h-7 w-7 inline-flex items-center justify-center rounded-[3px] text-fg hover:bg-obi cursor-pointer transition-colors"
                aria-label="Previous period"
                @click="stepPeriod(-1)"
              >
                <ChevronLeft class="h-4 w-4" />
              </button>
              <button
                type="button"
                class="h-7 px-2.5 text-xs font-medium rounded-[3px] text-fg hover:bg-obi cursor-pointer transition-colors"
                @click="goToday"
              >
                Today
              </button>
              <button
                type="button"
                class="h-7 w-7 inline-flex items-center justify-center rounded-[3px] text-fg hover:bg-obi cursor-pointer transition-colors"
                aria-label="Next period"
                @click="stepPeriod(1)"
              >
                <ChevronRight class="h-4 w-4" />
              </button>
            </div>

            <div class="flex items-baseline gap-2.5 min-w-0">
              <h2 class="text-base font-semibold tracking-tight text-fg truncate">
                {{ range.label }}
              </h2>
              <span class="font-mono text-xs text-muted tabular-nums shrink-0">
                {{ filteredEntries.length }} event{{ filteredEntries.length === 1 ? '' : 's' }}
              </span>
            </div>
          </div>

          <div class="inline-flex border border-border rounded-ui overflow-hidden bg-card p-0.5">
            <button
              v-for="mode in (['month', 'week', 'agenda'] as const)"
              :key="mode"
              type="button"
              class="px-2.5 py-1 text-xs font-mono uppercase rounded-[3px] cursor-pointer transition-colors"
              :class="viewMode === mode ? 'bg-accent text-accent-fg font-semibold' : 'text-muted hover:text-fg'"
              @click="viewMode = mode"
            >
              {{ mode }}
            </button>
          </div>
        </div>

        <!-- Mobile Header Rows -->
        <div class="sm:hidden space-y-2.5">
          <div class="flex items-center justify-between gap-2 min-w-0">
            <div class="min-w-0">
              <h2 class="text-sm font-semibold tracking-tight text-fg truncate">
                {{ range.shortLabel }}
              </h2>
              <p class="font-mono text-[11px] text-muted tabular-nums">
                {{ filteredEntries.length }} event{{ filteredEntries.length === 1 ? '' : 's' }}
              </p>
            </div>

            <div class="inline-flex items-center border border-border rounded-ui bg-card p-0.5 shrink-0">
              <button
                type="button"
                class="h-8 w-8 inline-flex items-center justify-center rounded-[3px] text-fg hover:bg-obi cursor-pointer"
                aria-label="Previous period"
                @click="stepPeriod(-1)"
              >
                <ChevronLeft class="h-4 w-4" />
              </button>
              <button
                type="button"
                class="h-8 px-2.5 text-xs font-medium rounded-[3px] text-fg hover:bg-obi cursor-pointer"
                @click="goToday"
              >
                Today
              </button>
              <button
                type="button"
                class="h-8 w-8 inline-flex items-center justify-center rounded-[3px] text-fg hover:bg-obi cursor-pointer"
                aria-label="Next period"
                @click="stepPeriod(1)"
              >
                <ChevronRight class="h-4 w-4" />
              </button>
            </div>
          </div>

          <div class="grid grid-cols-3 border border-border rounded-ui bg-card p-0.5 gap-0.5">
            <button
              v-for="mode in (['month', 'week', 'agenda'] as const)"
              :key="`m-${mode}`"
              type="button"
              class="py-1.5 text-xs font-mono uppercase rounded-[3px] cursor-pointer transition-colors"
              :class="viewMode === mode ? 'bg-accent text-accent-fg font-semibold' : 'text-muted hover:text-fg'"
              @click="viewMode = mode"
            >
              {{ mode }}
            </button>
          </div>
        </div>
      </header>

      <!-- ── AGENDA VIEW ───────────────────────────────────────────────── -->
      <div v-if="viewMode === 'agenda'" class="p-3 sm:p-4 space-y-3 bg-bg">
        <div
          v-if="!loading && agendaDays.length === 0"
          class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
        >
          No scheduled releases in this date window.
        </div>

        <div
          v-for="[dateStr, dayEvents] in agendaDays"
          :key="dateStr"
          class="border border-border bg-card rounded-ui overflow-hidden"
        >
          <header
            class="flex items-center justify-between px-3.5 py-2 border-b border-border bg-obi font-mono text-xs"
            :class="dateStr === todayIso ? 'border-t-2 border-t-accent' : ''"
          >
            <span class="font-semibold text-fg">
              {{ formatDate(dateStr) }}
              <span v-if="dateStr === todayIso" class="ml-1.5 text-accent">TODAY</span>
            </span>
            <span class="text-muted tabular-nums">{{ dayEvents.length }}</span>
          </header>

          <ul class="divide-y divide-border">
            <li v-for="(ev, idx) in dayEvents" :key="`${ev.version_target_id}-${ev.episode_id ?? idx}`">
              <button
                type="button"
                class="w-full relative px-4 py-2.5 pl-5 text-left flex flex-col sm:flex-row sm:items-center justify-between gap-2 hover:bg-obi/50 cursor-pointer min-w-0"
                @click="inspected = ev"
              >
                <span
                  class="absolute inset-y-0 left-0 w-[3px]"
                  :style="{ backgroundColor: toneColorVar(eventTone(ev)) }"
                />
                <div class="min-w-0 flex-1 space-y-0.5">
                  <div class="flex flex-wrap items-center gap-2 min-w-0">
                    <span class="font-mono text-xs font-semibold text-fg shrink-0">
                      {{
                        ev.season_number != null && ev.episode_number != null
                          ? episodeCode(ev.season_number, ev.episode_number)
                          : ev.event_kind.toUpperCase()
                      }}
                    </span>
                    <span class="text-sm font-medium text-fg truncate">{{ ev.title }}</span>
                  </div>
                  <div v-if="ev.episode_title" class="text-xs text-muted truncate">
                    {{ ev.episode_title }}
                  </div>
                </div>
                <span class="font-mono text-[11px] shrink-0" :style="{ color: toneColorVar(eventTone(ev)) }">
                  {{ eventStatusLabel(ev) }}
                </span>
              </button>
            </li>
          </ul>
        </div>
      </div>

      <!-- ── MONTH VIEW ────────────────────────────────────────────────── -->
      <template v-else-if="viewMode === 'month'">
        <!-- Desktop Month Grid (md+) -->
        <div class="hidden md:block">
          <div class="grid grid-cols-7 border-b border-border bg-obi font-mono text-[11px] uppercase text-muted">
            <div v-for="day in ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat']" :key="day" class="px-2.5 py-2 text-center">
              {{ day }}
            </div>
          </div>

          <div class="grid grid-cols-7 gap-px bg-border">
            <div
              v-for="day in range.days"
              :key="toIsoDate(day)"
              class="min-h-[108px] p-2 space-y-1.5 bg-bg min-w-0"
              :class="[
                toIsoDate(day) === todayIso ? 'bg-obi/30' : '',
                day.getMonth() !== anchorDate.getMonth() ? 'opacity-45' : '',
              ]"
            >
              <div class="flex items-center justify-between">
                <span
                  class="inline-flex h-6 w-6 items-center justify-center rounded-full font-mono text-xs tabular-nums"
                  :class="
                    toIsoDate(day) === todayIso
                      ? 'bg-accent text-accent-fg font-semibold'
                      : 'text-muted'
                  "
                >
                  {{ day.getDate() }}
                </span>
                <span
                  v-if="(entriesByDate.get(toIsoDate(day)) ?? []).length > 0"
                  class="font-mono text-[10px] text-muted tabular-nums"
                >
                  {{ (entriesByDate.get(toIsoDate(day)) ?? []).length }}
                </span>
              </div>

              <div class="space-y-1">
                <button
                  v-for="(ev, idx) in (
                    expandedMonthDays[toIsoDate(day)]
                      ? (entriesByDate.get(toIsoDate(day)) ?? [])
                      : (entriesByDate.get(toIsoDate(day)) ?? []).slice(0, 3)
                  )"
                  :key="`${ev.version_target_id}-${ev.episode_id ?? idx}`"
                  type="button"
                  class="w-full relative pl-2 pr-1.5 py-1 text-left border border-border bg-card hover:border-border-strong rounded-[2px] cursor-pointer block min-w-0"
                  @click="inspected = ev"
                >
                  <span
                    class="absolute inset-y-0 left-0 w-[2px]"
                    :style="{ backgroundColor: toneColorVar(eventTone(ev)) }"
                  />
                  <div class="font-mono text-[10px] font-semibold text-fg truncate">
                    {{
                      ev.season_number != null && ev.episode_number != null
                        ? episodeCode(ev.season_number, ev.episode_number)
                        : ev.event_kind.toUpperCase()
                    }}
                  </div>
                  <div class="text-[11px] text-muted truncate">{{ ev.title }}</div>
                </button>

                <button
                  v-if="(entriesByDate.get(toIsoDate(day)) ?? []).length > 3"
                  type="button"
                  class="w-full text-left px-1 font-mono text-[11px] text-accent hover:underline cursor-pointer"
                  @click="toggleMonthDayExpanded(toIsoDate(day))"
                >
                  {{
                    expandedMonthDays[toIsoDate(day)]
                      ? 'Show less'
                      : `+${(entriesByDate.get(toIsoDate(day)) ?? []).length - 3} more`
                  }}
                </button>
              </div>
            </div>
          </div>
        </div>

        <!-- Mobile Month View (< md): Compact 7-col Dot Calendar + Selected Day List (zero horizontal scroll) -->
        <div class="md:hidden">
          <div class="p-2 bg-bg">
            <div class="grid grid-cols-7">
              <div
                v-for="(day, i) in ['S', 'M', 'T', 'W', 'T', 'F', 'S']"
                :key="`${day}-${i}`"
                class="py-1.5 text-center font-mono text-[11px] uppercase text-muted"
              >
                {{ day }}
              </div>
            </div>

            <div class="grid grid-cols-7 gap-0.5">
              <button
                v-for="day in range.days"
                :key="`m-${toIsoDate(day)}`"
                type="button"
                class="h-12 flex flex-col items-center justify-center gap-1 rounded-ui transition-colors cursor-pointer"
                :class="[
                  toIsoDate(day) === selectedDayIso
                    ? 'bg-accent text-accent-fg font-semibold'
                    : toIsoDate(day) === todayIso
                      ? 'border border-accent text-fg font-semibold'
                      : 'text-fg hover:bg-obi/50',
                  day.getMonth() !== anchorDate.getMonth() && toIsoDate(day) !== selectedDayIso
                    ? 'opacity-35'
                    : '',
                ]"
                @click="selectedDayIso = toIsoDate(day)"
              >
                <span class="font-mono text-xs tabular-nums leading-none">{{ day.getDate() }}</span>
                <span class="flex items-center justify-center gap-0.5 h-2">
                  <span
                    v-for="(ev, idx) in (entriesByDate.get(toIsoDate(day)) ?? []).slice(0, 3)"
                    :key="`dot-${ev.version_target_id}-${ev.episode_id ?? idx}`"
                    class="h-1.5 w-1.5 rounded-full"
                    :style="{
                      backgroundColor:
                        toIsoDate(day) === selectedDayIso ? 'currentColor' : toneColorVar(eventTone(ev)),
                    }"
                  />
                </span>
              </button>
            </div>
          </div>

          <!-- Selected Day Release List -->
          <div class="border-t border-border bg-card p-3 space-y-2">
            <div class="flex items-center justify-between font-mono text-xs">
              <span class="font-semibold text-fg">
                {{ formatShortDay(selectedDayIso) }}
                <span v-if="selectedDayIso === todayIso" class="ml-1 text-accent">TODAY</span>
              </span>
              <span class="text-muted tabular-nums">
                {{ selectedDayEvents.length }} release{{ selectedDayEvents.length === 1 ? '' : 's' }}
              </span>
            </div>

            <div v-if="selectedDayEvents.length > 0" class="space-y-1.5">
              <button
                v-for="(ev, idx) in selectedDayEvents"
                :key="`sel-${ev.version_target_id}-${ev.episode_id ?? idx}`"
                type="button"
                class="w-full relative pl-3.5 pr-3 py-2 text-left border border-border bg-bg hover:border-border-strong rounded-ui flex items-center justify-between gap-2 min-w-0 cursor-pointer"
                @click="inspected = ev"
              >
                <span
                  class="absolute inset-y-0 left-0 w-[3px] rounded-l-ui"
                  :style="{ backgroundColor: toneColorVar(eventTone(ev)) }"
                />
                <div class="min-w-0 flex-1 space-y-0.5">
                  <div class="flex items-center gap-1.5 min-w-0">
                    <span class="font-mono text-xs font-semibold text-fg shrink-0">
                      {{
                        ev.season_number != null && ev.episode_number != null
                          ? episodeCode(ev.season_number, ev.episode_number)
                          : ev.event_kind.toUpperCase()
                      }}
                    </span>
                    <span class="text-xs font-medium text-fg truncate">{{ ev.title }}</span>
                  </div>
                  <div v-if="ev.episode_title" class="text-xs text-muted truncate">
                    {{ ev.episode_title }}
                  </div>
                </div>
                <span class="font-mono text-[11px] shrink-0" :style="{ color: toneColorVar(eventTone(ev)) }">
                  {{ eventStatusLabel(ev) }}
                </span>
              </button>
            </div>

            <div
              v-else
              class="border border-dashed border-border rounded-ui py-4 text-center text-xs text-muted"
            >
              No releases scheduled on this day.
            </div>
          </div>
        </div>
      </template>

      <!-- ── WEEK VIEW ─────────────────────────────────────────────────── -->
      <template v-else>
        <!-- Desktop Week Grid (md+) -->
        <div class="hidden md:block">
          <div class="grid grid-cols-7 border-b border-border bg-obi font-mono text-[11px] uppercase text-muted">
            <div
              v-for="day in range.days"
              :key="`wh-${toIsoDate(day)}`"
              class="px-2.5 py-2 text-center"
              :class="toIsoDate(day) === todayIso ? 'text-accent font-semibold' : ''"
            >
              {{ day.toLocaleDateString(undefined, { weekday: 'short' }) }} {{ day.getDate() }}
            </div>
          </div>

          <div class="grid grid-cols-7 gap-px bg-border">
            <div
              v-for="day in range.days"
              :key="`wc-${toIsoDate(day)}`"
              class="min-h-[220px] p-2 space-y-1.5 bg-bg min-w-0"
              :class="toIsoDate(day) === todayIso ? 'bg-obi/30' : ''"
            >
              <button
                v-for="(ev, idx) in entriesByDate.get(toIsoDate(day)) ?? []"
                :key="`wev-${ev.version_target_id}-${ev.episode_id ?? idx}`"
                type="button"
                class="w-full relative pl-2 pr-1.5 py-1.5 text-left border border-border bg-card hover:border-border-strong rounded-[2px] cursor-pointer block min-w-0"
                @click="inspected = ev"
              >
                <span
                  class="absolute inset-y-0 left-0 w-[2px]"
                  :style="{ backgroundColor: toneColorVar(eventTone(ev)) }"
                />
                <div class="font-mono text-[10px] font-semibold text-fg truncate">
                  {{
                    ev.season_number != null && ev.episode_number != null
                      ? episodeCode(ev.season_number, ev.episode_number)
                      : ev.event_kind.toUpperCase()
                  }}
                </div>
                <div class="text-[11px] text-muted truncate">{{ ev.title }}</div>
              </button>
            </div>
          </div>
        </div>

        <!-- Mobile Week View (< md): 7-Day Vertical Stack (zero horizontal scroll) -->
        <div class="md:hidden divide-y divide-border bg-bg">
          <div
            v-for="day in range.days"
            :key="`mw-${toIsoDate(day)}`"
            class="p-3 space-y-2"
            :class="toIsoDate(day) === todayIso ? 'bg-obi/30 border-l-2 border-l-accent' : ''"
          >
            <div class="flex items-center justify-between font-mono text-xs">
              <span
                :class="
                  toIsoDate(day) === todayIso ? 'font-semibold text-accent' : 'font-medium text-muted'
                "
              >
                {{ formatShortDay(day) }}
                <span v-if="toIsoDate(day) === todayIso" class="ml-1">· TODAY</span>
              </span>
              <span class="text-muted tabular-nums">
                {{ (entriesByDate.get(toIsoDate(day)) ?? []).length || '—' }}
              </span>
            </div>

            <div
              v-if="(entriesByDate.get(toIsoDate(day)) ?? []).length > 0"
              class="space-y-1.5"
            >
              <button
                v-for="(ev, idx) in entriesByDate.get(toIsoDate(day)) ?? []"
                :key="`mwev-${ev.version_target_id}-${ev.episode_id ?? idx}`"
                type="button"
                class="w-full relative pl-3.5 pr-3 py-2 text-left border border-border bg-card hover:border-border-strong rounded-ui flex items-center justify-between gap-2 min-w-0 cursor-pointer"
                @click="inspected = ev"
              >
                <span
                  class="absolute inset-y-0 left-0 w-[3px] rounded-l-ui"
                  :style="{ backgroundColor: toneColorVar(eventTone(ev)) }"
                />
                <div class="min-w-0 flex-1 space-y-0.5">
                  <div class="flex items-center gap-1.5 min-w-0">
                    <span class="font-mono text-xs font-semibold text-fg shrink-0">
                      {{
                        ev.season_number != null && ev.episode_number != null
                          ? episodeCode(ev.season_number, ev.episode_number)
                          : ev.event_kind.toUpperCase()
                      }}
                    </span>
                    <span class="text-xs font-medium text-fg truncate">{{ ev.title }}</span>
                  </div>
                  <div v-if="ev.episode_title" class="text-xs text-muted truncate">
                    {{ ev.episode_title }}
                  </div>
                </div>
                <span class="font-mono text-[11px] shrink-0" :style="{ color: toneColorVar(eventTone(ev)) }">
                  {{ eventStatusLabel(ev) }}
                </span>
              </button>
            </div>
          </div>
        </div>
      </template>
    </section>

    <!-- Event Inspector Drawer -->
    <SlideOverInspector
      :open="Boolean(inspected)"
      :title="inspected?.title || 'Release Event'"
      :subtitle="inspected ? formatDate(inspected.date) : null"
      mode="overlay"
      @close="inspected = null"
    >
      <div v-if="inspected" class="space-y-4">
        <div class="flex items-start gap-3">
          <div class="w-20 aspect-[2/3] shrink-0 border border-border bg-obi rounded-ui overflow-hidden flex items-center justify-center">
            <img
              v-if="inspected.poster_url"
              :src="inspected.poster_url"
              :alt="inspected.title"
              loading="lazy"
              decoding="async"
              referrerpolicy="no-referrer"
              class="h-full w-full object-cover"
            />
            <CalendarDays v-else class="h-6 w-6 text-subtle" />
          </div>
          <div class="min-w-0 space-y-1.5">
            <div class="font-mono text-xs uppercase text-muted">{{ inspected.event_kind }}</div>
            <div v-if="inspected.season_number != null && inspected.episode_number != null" class="font-mono text-sm font-semibold text-fg">
              {{ episodeCode(inspected.season_number, inspected.episode_number) }}
              <span v-if="inspected.episode_title" class="font-sans font-normal text-muted">
                — {{ inspected.episode_title }}
              </span>
            </div>
            <div class="font-mono text-xs" :style="{ color: toneColorVar(eventTone(inspected)) }">
              {{ eventStatusLabel(inspected) }}
            </div>
          </div>
        </div>

        <p v-if="searchFeedback" class="font-mono text-xs text-muted border border-border bg-bg rounded-ui px-3 py-2">
          {{ searchFeedback }}
        </p>

        <div class="space-y-2">
          <button
            v-if="canSearchQueue && !inspected.has_file"
            type="button"
            class="btn w-full justify-center"
            :disabled="searchingEvent"
            @click="handleSearchInspected"
          >
            <Loader2 v-if="searchingEvent" class="h-3.5 w-3.5 animate-spin" />
            <Zap v-else class="h-3.5 w-3.5" />
            <span>Search Now</span>
          </button>

          <RouterLink
            :to="`/media/${inspected.media_item_id}?target=${inspected.version_target_id}`"
            class="btn btn-primary w-full justify-center"
          >
            <span>Open in Library</span>
            <ArrowUpRight class="h-3.5 w-3.5" />
          </RouterLink>
        </div>
      </div>
    </SlideOverInspector>

    <ConfirmModal
      :open="confirmRotateOpen"
      title="Rotate Personal iCal Feed Token"
      message="Rotating your personal iCal feed token will immediately invalidate your previously copied calendar subscription URLs. Other users' calendar feeds are unaffected."
      confirm-label="Rotate Token"
      danger
      :busy="rotatingToken"
      :error="rotateError"
      @close="
        confirmRotateOpen = false;
        rotateError = '';
      "
      @confirm="handleRotateIcalToken"
    />
  </div>
</template>

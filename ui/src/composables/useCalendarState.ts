/**
 * State, date-range calculations, iCal feed token management, and search actions for `/calendar`.
 *
 * Pre-computes per-day `calendarCells` (avoiding repeated ISO formatting and map lookups in
 * template loops) and cleans up clipboard reset timers on unmount.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import type { LifecycleTone } from '@/components/primitives/types';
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
import { formatDate } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

export type CalendarViewMode = 'month' | 'week' | 'agenda';

export function toIsoDate(d: Date): string {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, '0');
  const day = String(d.getDate()).padStart(2, '0');
  return `${y}-${m}-${day}`;
}

export function addDays(d: Date, delta: number): Date {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + delta);
}

export function formatShortDay(d: Date | string): string {
  const dateObj =
    typeof d === 'string'
      ? (() => {
          const [y, m, day] = d.slice(0, 10).split('-').map(Number);
          return new Date(y!, (m ?? 1) - 1, day ?? 1);
        })()
      : d;
  return dateObj.toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric' });
}

export function useCalendarState() {
  const auth = useAuthStore();
  const canSearchQueue = computed(() => auth.hasPermission('queue.manage') && auth.canWrite);
  const canRotateFeedToken = computed(() => auth.hasPermission('calendar.view') && auth.canWrite);

  const viewMode = ref<CalendarViewMode>('month');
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

  const range = computed(() => {
    const base = anchorDate.value;
    if (viewMode.value === 'month') {
      const first = new Date(base.getFullYear(), base.getMonth(), 1);
      const last = new Date(base.getFullYear(), base.getMonth() + 1, 0);
      const gridStart = addDays(first, -first.getDay());
      const gridEnd = addDays(last, 6 - last.getDay());
      const days: Date[] = [];
      for (let cur = new Date(gridStart); cur <= gridEnd; cur = addDays(cur, 1)) {
        days.push(new Date(cur));
      }
      return {
        start: toIsoDate(gridStart),
        end: toIsoDate(gridEnd),
        label: base.toLocaleDateString(undefined, { month: 'long', year: 'numeric' }),
        shortLabel: base.toLocaleDateString(undefined, { month: 'short', year: 'numeric' }),
        days,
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
      if (
        q &&
        !e.title.toLowerCase().includes(q) &&
        !(e.episode_title ?? '').toLowerCase().includes(q)
      ) {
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

  const calendarCells = computed(() => {
    const anchorMonth = anchorDate.value.getMonth();
    const today = todayIso.value;
    const expandedMap = expandedMonthDays.value;
    return range.value.days.map((day) => {
      const iso = toIsoDate(day);
      const dayEvents = entriesByDate.value.get(iso) ?? [];
      const expanded = Boolean(expandedMap[iso]);
      return {
        day,
        iso,
        events: dayEvents,
        visibleMonthEvents: expanded ? dayEvents : dayEvents.slice(0, 3),
        expanded,
        isToday: iso === today,
        inCurrentMonth: day.getMonth() === anchorMonth,
      };
    });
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
      const full =
        typeof window !== 'undefined' ? new URL(rel, window.location.origin).toString() : rel;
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

  return {
    canSearchQueue,
    canRotateFeedToken,
    viewMode,
    anchorDate,
    mediaTypeFilter,
    libraryFilter,
    includeUnmonitored,
    searchQuery,
    mobileFiltersOpen,
    loading,
    error,
    inspected,
    copiedIcal,
    copyingIcal,
    rotatingToken,
    confirmRotateOpen,
    rotateError,
    searchingEvent,
    searchFeedback,
    todayIso,
    selectedDayIso,
    activeFilterCount,
    range,
    filteredEntries,
    calendarCells,
    agendaDays,
    selectedDayEvents,
    goToday,
    toggleMonthDayExpanded,
    eventTone,
    eventStatusLabel,
    stepPeriod,
    loadCalendar,
    copyIcalUrl,
    handleRotateIcalToken,
    handleSearchInspected,
  };
}

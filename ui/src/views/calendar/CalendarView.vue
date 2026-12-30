<script setup lang="ts">
/**
 * Upcoming episodes and movie release calendar view (`/calendar`).
 *
 * Delegates date math, filtering, iCal feed token management, and search actions to
 * `useCalendarState`, and renders month/week/agenda layouts with `CalendarEventRow` and
 * `CalendarEventChip`. Route requires `calendar.view`; search requires `queue.manage` + `auth.canWrite`.
 */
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
import CalendarEventChip from '@/components/calendar/CalendarEventChip.vue';
import CalendarEventRow from '@/components/calendar/CalendarEventRow.vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import SlideOverInspector from '@/components/primitives/SlideOverInspector.vue';
import { toneColorVar } from '@/components/primitives/types';
import { formatShortDay, useCalendarState } from '@/composables/useCalendarState';
import { episodeCode, formatDate } from '@/lib/format';
import { mediaPosterUrl } from '@/lib/artwork';
import { useShellStore } from '@/stores/shell';

const shell = useShellStore();
const {
  canSearchQueue,
  canRotateFeedToken,
  viewMode,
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
} = useCalendarState();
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
              <CalendarEventRow
                :event="ev"
                :tone="eventTone(ev)"
                :status-label="eventStatusLabel(ev)"
                variant="agenda"
                @select="inspected = $event"
              />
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
              v-for="cell in calendarCells"
              :key="cell.iso"
              class="min-h-[108px] p-2 space-y-1.5 min-w-0"
              :class="[
                cell.isToday
                  ? 'bg-obi/30'
                  : cell.inCurrentMonth
                    ? 'bg-bg'
                    : 'bg-obi/40',
              ]"
            >
              <div class="flex items-center justify-between">
                <span
                  class="inline-flex h-6 w-6 items-center justify-center rounded-full font-mono text-xs tabular-nums"
                  :class="
                    cell.isToday
                      ? 'bg-accent text-accent-fg font-semibold'
                      : cell.inCurrentMonth
                        ? 'text-muted'
                        : 'text-subtle'
                  "
                >
                  {{ cell.day.getDate() }}
                </span>
                <span
                  v-if="cell.events.length > 0"
                  class="font-mono text-[10px] text-muted tabular-nums"
                >
                  {{ cell.events.length }}
                </span>
              </div>

              <div class="space-y-1">
                <CalendarEventChip
                  v-for="(ev, idx) in cell.visibleMonthEvents"
                  :key="`${ev.version_target_id}-${ev.episode_id ?? idx}`"
                  :event="ev"
                  :tone="eventTone(ev)"
                  @select="inspected = $event"
                />

                <button
                  v-if="cell.events.length > 3"
                  type="button"
                  class="w-full text-left px-1 font-mono text-[11px] text-accent hover:underline cursor-pointer"
                  @click="toggleMonthDayExpanded(cell.iso)"
                >
                  {{ cell.expanded ? 'Show less' : `+${cell.events.length - 3} more` }}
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
                v-for="cell in calendarCells"
                :key="`m-${cell.iso}`"
                type="button"
                :aria-label="`${formatShortDay(cell.iso)}${cell.events.length ? `, ${cell.events.length} release${cell.events.length === 1 ? '' : 's'}` : ''}`"
                :aria-pressed="cell.iso === selectedDayIso"
                :aria-current="cell.isToday ? 'date' : undefined"
                class="h-12 flex flex-col items-center justify-center gap-1 rounded-ui transition-colors cursor-pointer"
                :class="[
                  cell.iso === selectedDayIso
                    ? 'bg-accent text-accent-fg font-semibold'
                    : cell.isToday
                      ? 'border border-accent text-fg font-semibold'
                      : 'text-fg hover:bg-obi/50',
                  !cell.inCurrentMonth && cell.iso !== selectedDayIso
                    ? 'opacity-35'
                    : '',
                ]"
                @click="selectedDayIso = cell.iso"
              >
                <span class="font-mono text-xs tabular-nums leading-none">{{ cell.day.getDate() }}</span>
                <span class="flex items-center justify-center gap-0.5 h-2">
                  <span
                    v-for="(ev, idx) in cell.events.slice(0, 3)"
                    :key="`dot-${ev.version_target_id}-${ev.episode_id ?? idx}`"
                    class="h-1.5 w-1.5 rounded-full"
                    :style="{
                      backgroundColor:
                        cell.iso === selectedDayIso ? 'currentColor' : toneColorVar(eventTone(ev)),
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
              <CalendarEventRow
                v-for="(ev, idx) in selectedDayEvents"
                :key="`sel-${ev.version_target_id}-${ev.episode_id ?? idx}`"
                :event="ev"
                :tone="eventTone(ev)"
                :status-label="eventStatusLabel(ev)"
                variant="bg"
                @select="inspected = $event"
              />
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
              v-for="cell in calendarCells"
              :key="`wh-${cell.iso}`"
              class="px-2.5 py-2 text-center"
              :class="cell.isToday ? 'text-accent font-semibold' : ''"
            >
              {{ cell.day.toLocaleDateString(undefined, { weekday: 'short' }) }} {{ cell.day.getDate() }}
            </div>
          </div>

          <div class="grid grid-cols-7 gap-px bg-border">
            <div
              v-for="cell in calendarCells"
              :key="`wc-${cell.iso}`"
              class="min-h-[220px] p-2 space-y-1.5 bg-bg min-w-0"
              :class="cell.isToday ? 'bg-obi/30' : ''"
            >
              <CalendarEventChip
                v-for="(ev, idx) in cell.events"
                :key="`wev-${ev.version_target_id}-${ev.episode_id ?? idx}`"
                :event="ev"
                :tone="eventTone(ev)"
                comfortable
                @select="inspected = $event"
              />
            </div>
          </div>
        </div>

        <!-- Mobile Week View (< md): 7-Day Vertical Stack (zero horizontal scroll) -->
        <div class="md:hidden divide-y divide-border bg-bg">
          <div
            v-for="cell in calendarCells"
            :key="`mw-${cell.iso}`"
            class="p-3 space-y-2"
            :class="cell.isToday ? 'bg-obi/30 border-l-2 border-l-accent' : ''"
          >
            <div class="flex items-center justify-between font-mono text-xs">
              <span :class="cell.isToday ? 'font-semibold text-accent' : 'font-medium text-muted'">
                {{ formatShortDay(cell.day) }}
                <span v-if="cell.isToday" class="ml-1">· TODAY</span>
              </span>
              <span class="text-muted tabular-nums">
                {{ cell.events.length || '—' }}
              </span>
            </div>

            <div v-if="cell.events.length > 0" class="space-y-1.5">
              <CalendarEventRow
                v-for="(ev, idx) in cell.events"
                :key="`mwev-${ev.version_target_id}-${ev.episode_id ?? idx}`"
                :event="ev"
                :tone="eventTone(ev)"
                :status-label="eventStatusLabel(ev)"
                variant="card"
                @select="inspected = $event"
              />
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
              v-if="mediaPosterUrl(inspected, 250)"
              :src="mediaPosterUrl(inspected, 250)!"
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

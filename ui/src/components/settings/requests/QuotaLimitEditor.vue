<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { Film, Tv } from 'lucide-vue-next';
import type { TvQuotaMode } from '@/api/requests';

type BucketMode = 'inherit' | 'unlimited' | 'custom';

const props = withDefaults(
  defineProps<{
    movieLimit: string | number;
    movieWindowDays: string | number;
    tvLimit: string | number;
    tvWindowDays: string | number;
    tvQuotaMode?: TvQuotaMode;
    allowInherit?: boolean;
    inheritLabel?: string;
    disabled?: boolean;
  }>(),
  {
    tvQuotaMode: 'series',
    allowInherit: true,
    inheritLabel: 'Uses role / global default',
    disabled: false,
  },
);

const emit = defineEmits<{
  'update:movieLimit': [val: string | number];
  'update:movieWindowDays': [val: string | number];
  'update:tvLimit': [val: string | number];
  'update:tvWindowDays': [val: string | number];
}>();

function resolveMode(rawLimit: string | number): BucketMode {
  const str = String(rawLimit ?? '').trim();
  if (str === '' && props.allowInherit) return 'inherit';
  const n = Number(str);
  if (!Number.isFinite(n) || n <= 0) return 'unlimited';
  return 'custom';
}

// Keep active mode in local state so clearing a custom numeric input (Backspace) never unmounts
// the input or flips Global Defaults to Unlimited (0). Sync only on external prop changes.
const movieMode = ref<BucketMode>(resolveMode(props.movieLimit));
const tvMode = ref<BucketMode>(resolveMode(props.tvLimit));
let lastEmittedMovieLimit: string | number | null = null;
let lastEmittedTvLimit: string | number | null = null;

watch(
  () => props.movieLimit,
  (val) => {
    const expected = lastEmittedMovieLimit;
    lastEmittedMovieLimit = null;
    if (expected !== null && String(val) === String(expected)) {
      return;
    }
    movieMode.value = resolveMode(val);
  },
);

watch(
  () => props.tvLimit,
  (val) => {
    const expected = lastEmittedTvLimit;
    lastEmittedTvLimit = null;
    if (expected !== null && String(val) === String(expected)) {
      return;
    }
    tvMode.value = resolveMode(val);
  },
);

const tvUnitPlural = computed(() => (props.tvQuotaMode === 'season' ? 'seasons' : 'shows'));
const tvUnitSingular = computed(() => (props.tvQuotaMode === 'season' ? 'season' : 'show'));

function setMovieMode(mode: BucketMode): void {
  if (props.disabled) return;
  movieMode.value = mode;
  if (mode === 'inherit') {
    lastEmittedMovieLimit = !Object.is(props.movieLimit, '') ? '' : null;
    emit('update:movieLimit', '');
    emit('update:movieWindowDays', '');
  } else if (mode === 'unlimited') {
    const val = props.allowInherit ? '0' : 0;
    lastEmittedMovieLimit = !Object.is(props.movieLimit, val) ? val : null;
    emit('update:movieLimit', val);
    if (props.allowInherit) {
      emit('update:movieWindowDays', '');
    }
  } else {
    const curLimit = Number(props.movieLimit);
    const curDays = Number(props.movieWindowDays);
    const nextLimit = Number.isFinite(curLimit) && curLimit > 0 ? curLimit : 5;
    lastEmittedMovieLimit = !Object.is(props.movieLimit, nextLimit) ? nextLimit : null;
    emit('update:movieLimit', nextLimit);
    emit('update:movieWindowDays', Number.isFinite(curDays) && curDays >= 1 ? curDays : 7);
  }
}

function setTvMode(mode: BucketMode): void {
  if (props.disabled) return;
  tvMode.value = mode;
  if (mode === 'inherit') {
    lastEmittedTvLimit = !Object.is(props.tvLimit, '') ? '' : null;
    emit('update:tvLimit', '');
    emit('update:tvWindowDays', '');
  } else if (mode === 'unlimited') {
    const val = props.allowInherit ? '0' : 0;
    lastEmittedTvLimit = !Object.is(props.tvLimit, val) ? val : null;
    emit('update:tvLimit', val);
    if (props.allowInherit) {
      emit('update:tvWindowDays', '');
    }
  } else {
    const curLimit = Number(props.tvLimit);
    const curDays = Number(props.tvWindowDays);
    const nextLimit = Number.isFinite(curLimit) && curLimit > 0 ? curLimit : 3;
    lastEmittedTvLimit = !Object.is(props.tvLimit, nextLimit) ? nextLimit : null;
    emit('update:tvLimit', nextLimit);
    emit('update:tvWindowDays', Number.isFinite(curDays) && curDays >= 1 ? curDays : 7);
  }
}

function formatSummary(
  mode: BucketMode,
  rawLimit: string | number,
  rawDays: string | number,
  singular: string,
  plural: string,
): string {
  if (mode === 'inherit') return props.inheritLabel;
  if (mode === 'unlimited') return `No limit on ${plural} requests.`;
  const limit = Math.max(1, Math.trunc(Number(rawLimit) || 1));
  const days = Math.max(1, Math.trunc(Number(rawDays) || 7));
  const itemWord = limit === 1 ? singular : plural;
  const dayWord = days === 1 ? 'day' : `${days} days`;
  return `Up to ${limit} ${itemWord} per rolling ${days === 1 ? '24-hour period' : `${dayWord}`}.`;
}

const movieSummary = computed(() =>
  formatSummary(movieMode.value, props.movieLimit, props.movieWindowDays, 'movie', 'movies'),
);
const tvSummary = computed(() =>
  formatSummary(tvMode.value, props.tvLimit, props.tvWindowDays, tvUnitSingular.value, tvUnitPlural.value),
);

function onNumberInput(
  ev: Event,
  target: 'movieLimit' | 'movieWindowDays' | 'tvLimit' | 'tvWindowDays',
): void {
  const raw = (ev.target as HTMLInputElement).value;
  if (target === 'movieLimit') {
    lastEmittedMovieLimit = !Object.is(props.movieLimit, raw) ? raw : null;
    emit('update:movieLimit', raw);
  } else if (target === 'movieWindowDays') emit('update:movieWindowDays', raw);
  else if (target === 'tvLimit') {
    lastEmittedTvLimit = !Object.is(props.tvLimit, raw) ? raw : null;
    emit('update:tvLimit', raw);
  } else emit('update:tvWindowDays', raw);
}
</script>

<template>
  <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
    <!-- Movies Quota Card -->
    <div class="rounded-ui border border-border bg-bg p-3 space-y-2.5">
      <div class="flex items-center justify-between gap-2">
        <div class="flex items-center gap-1.5 text-xs font-semibold text-fg">
          <Film class="h-3.5 w-3.5 text-accent shrink-0" />
          <span>Movie Requests</span>
        </div>
        <div class="inline-flex rounded-chip border border-border bg-card p-0.5 text-[11px] font-medium">
          <button
            v-if="allowInherit"
            type="button"
            class="px-2 py-0.5 rounded-chip transition-colors cursor-pointer disabled:opacity-50"
            :class="movieMode === 'inherit' ? 'bg-accent text-accent-fg' : 'text-muted hover:text-fg'"
            :disabled="disabled"
            @click="setMovieMode('inherit')"
          >
            Default
          </button>
          <button
            type="button"
            class="px-2 py-0.5 rounded-chip transition-colors cursor-pointer disabled:opacity-50"
            :class="movieMode === 'unlimited' ? 'bg-accent text-accent-fg' : 'text-muted hover:text-fg'"
            :disabled="disabled"
            @click="setMovieMode('unlimited')"
          >
            Unlimited
          </button>
          <button
            type="button"
            class="px-2 py-0.5 rounded-chip transition-colors cursor-pointer disabled:opacity-50"
            :class="movieMode === 'custom' ? 'bg-accent text-accent-fg' : 'text-muted hover:text-fg'"
            :disabled="disabled"
            @click="setMovieMode('custom')"
          >
            Limit
          </button>
        </div>
      </div>

      <div v-if="movieMode === 'custom'" class="flex flex-wrap items-center gap-2 text-xs text-fg">
        <span class="text-muted">Max</span>
        <input
          :value="movieLimit"
          type="number"
          min="1"
          max="9999"
          aria-label="Max movie requests"
          :disabled="disabled"
          class="field w-20 text-center text-base sm:text-sm tabular-nums"
          @input="onNumberInput($event, 'movieLimit')"
        />
        <span class="text-muted">every</span>
        <input
          :value="movieWindowDays"
          type="number"
          min="1"
          max="365"
          aria-label="Movie rolling window in days"
          :disabled="disabled"
          class="field w-20 text-center text-base sm:text-sm tabular-nums"
          @input="onNumberInput($event, 'movieWindowDays')"
        />
        <span class="text-muted">days</span>
      </div>

      <p class="text-[11px] text-muted leading-snug">
        {{ movieSummary }}
      </p>
    </div>

    <!-- TV Quota Card -->
    <div class="rounded-ui border border-border bg-bg p-3 space-y-2.5">
      <div class="flex items-center justify-between gap-2">
        <div class="flex items-center gap-1.5 text-xs font-semibold text-fg">
          <Tv class="h-3.5 w-3.5 text-accent shrink-0" />
          <span>TV Requests</span>
        </div>
        <div class="inline-flex rounded-chip border border-border bg-card p-0.5 text-[11px] font-medium">
          <button
            v-if="allowInherit"
            type="button"
            class="px-2 py-0.5 rounded-chip transition-colors cursor-pointer disabled:opacity-50"
            :class="tvMode === 'inherit' ? 'bg-accent text-accent-fg' : 'text-muted hover:text-fg'"
            :disabled="disabled"
            @click="setTvMode('inherit')"
          >
            Default
          </button>
          <button
            type="button"
            class="px-2 py-0.5 rounded-chip transition-colors cursor-pointer disabled:opacity-50"
            :class="tvMode === 'unlimited' ? 'bg-accent text-accent-fg' : 'text-muted hover:text-fg'"
            :disabled="disabled"
            @click="setTvMode('unlimited')"
          >
            Unlimited
          </button>
          <button
            type="button"
            class="px-2 py-0.5 rounded-chip transition-colors cursor-pointer disabled:opacity-50"
            :class="tvMode === 'custom' ? 'bg-accent text-accent-fg' : 'text-muted hover:text-fg'"
            :disabled="disabled"
            @click="setTvMode('custom')"
          >
            Limit
          </button>
        </div>
      </div>

      <div v-if="tvMode === 'custom'" class="flex flex-wrap items-center gap-2 text-xs text-fg">
        <span class="text-muted">Max</span>
        <input
          :value="tvLimit"
          type="number"
          min="1"
          max="9999"
          aria-label="Max TV requests"
          :disabled="disabled"
          class="field w-20 text-center text-base sm:text-sm tabular-nums"
          @input="onNumberInput($event, 'tvLimit')"
        />
        <span class="text-muted">{{ tvUnitPlural }} every</span>
        <input
          :value="tvWindowDays"
          type="number"
          min="1"
          max="365"
          aria-label="TV rolling window in days"
          :disabled="disabled"
          class="field w-20 text-center text-base sm:text-sm tabular-nums"
          @input="onNumberInput($event, 'tvWindowDays')"
        />
        <span class="text-muted">days</span>
      </div>

      <p class="text-[11px] text-muted leading-snug">
        {{ tvSummary }}
      </p>
    </div>
  </div>
</template>

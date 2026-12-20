<script setup lang="ts">
import { computed } from 'vue';
import { Check, EyeOff } from 'lucide-vue-next';
import { type LifecycleTone, type ObiVersionChip, toneColorVar } from './types';

const props = withDefaults(
  defineProps<{
    title: string;
    year?: number | string | null;
    contentRating?: string | null;
    score?: string | null;
    scoreTitle?: string | null;
    posterUrl?: string | null;
    mediaType?: string | null;
    status?: LifecycleTone;
    versions?: ObiVersionChip[];
    progress?: string | null;
    metaRight?: string | null;
    selected?: boolean;
    selectable?: boolean;
    checked?: boolean;
    monitored?: boolean;
    showMonitoredDot?: boolean;
  }>(),
  {
    year: null,
    contentRating: null,
    score: null,
    scoreTitle: null,
    posterUrl: null,
    mediaType: null,
    status: 'muted',
    versions: () => [],
    progress: null,
    metaRight: null,
    selected: false,
    selectable: false,
    checked: false,
    monitored: true,
    showMonitoredDot: true,
  },
);

const emit = defineEmits<{
  select: [];
  toggleCheck: [];
}>();

const hairlineStyle = computed(() => ({
  backgroundColor: toneColorVar(props.status),
}));

const parsedProgressPct = computed<number | null>(() => {
  if (!props.progress) return null;
  const m = props.progress.match(/(\d+)\s*\/\s*(\d+)/);
  if (!m) return null;
  const avail = Number(m[1]);
  const total = Number(m[2]);
  if (!Number.isFinite(avail) || !Number.isFinite(total) || total <= 0) return null;
  return Math.max(0, Math.min(100, Math.round((avail / total) * 100)));
});

const fallbackMonogram = computed(() => {
  const words = props.title.trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return 'M';
  if (words.length === 1) return words[0].slice(0, 2).toUpperCase();
  return `${words[0][0]}${words[1][0]}`.toUpperCase();
});

function handlePlateClick(): void {
  if (props.selectable) {
    emit('toggleCheck');
  } else {
    emit('select');
  }
}
</script>

<template>
  <article
    class="cv-card group flex flex-col overflow-hidden rounded-xl border bg-card shadow-xs transition-all cursor-pointer select-none focus-visible:outline-2 focus-visible:outline-accent"
    :class="[
      selected || checked
        ? 'border-accent ring-2 ring-accent ring-offset-2 ring-offset-bg shadow-md'
        : 'border-border hover:border-accent/50',
    ]"
    tabindex="0"
    role="button"
    :aria-pressed="selectable ? checked : selected"
    :aria-label="year ? `${title} (${year})` : title"
    @click="handlePlateClick"
    @keydown.enter.prevent="handlePlateClick"
    @keydown.space.prevent="handlePlateClick"
  >
    <!-- v1 2:3 Poster Zone with hover zoom, monitored dot, frosted badges & TV progress bar -->
    <div class="relative aspect-[2/3] w-full overflow-hidden bg-obi">
      <img
        v-if="posterUrl"
        :src="posterUrl"
        :alt="title"
        loading="lazy"
        decoding="async"
        referrerpolicy="no-referrer"
        class="h-full w-full object-cover block transition-transform duration-300 group-hover:scale-105"
      />
      <div
        v-else
        class="flex h-full w-full flex-col justify-between p-3 bg-obi text-muted"
      >
        <div class="flex items-center justify-between gap-2 text-[10px] font-mono uppercase tracking-widest">
          <span>{{ mediaType || 'MEDIA' }}</span>
          <span v-if="year" class="tabular-nums">{{ year }}</span>
        </div>
        <div class="font-mono text-2xl font-bold tracking-tight text-subtle">
          {{ fallbackMonogram }}
        </div>
        <div class="text-xs font-medium text-fg line-clamp-2">
          {{ title }}
        </div>
      </div>

      <!-- Selected poster tint overlay -->
      <div
        v-if="selectable && checked"
        class="pointer-events-none absolute inset-0 bg-accent/20 transition-colors"
      />

      <!-- Top-left: Monitored status dot + optional rating score pill -->
      <div
        v-if="showMonitoredDot || score"
        class="pointer-events-none absolute left-2 top-2 z-10 flex items-center gap-1.5"
      >
        <span
          v-if="showMonitoredDot"
          class="h-2.5 w-2.5 rounded-full border border-black/50 shadow-xs"
          :class="monitored ? 'bg-emerald-500' : 'bg-zinc-500/80'"
          aria-hidden="true"
        />
        <span
          v-if="score"
          data-obi-score
          :title="scoreTitle ?? undefined"
          class="inline-flex items-center rounded-md border border-border/60 bg-bg/85 px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums text-warn backdrop-blur-xs shadow-xs"
        >
          {{ score }}
        </span>
      </div>

      <!-- Top-right: Frosted quality / version badge (v1 style) -->
      <div
        v-if="versions.length > 0"
        class="pointer-events-none absolute right-1.5 top-1.5 z-10 flex flex-col items-end gap-1"
      >
        <span
          class="inline-flex items-center gap-1 rounded-md border border-border/60 bg-bg/85 px-1.5 py-0.5 text-[10px] font-semibold text-fg backdrop-blur-xs shadow-xs"
        >
          <span
            class="h-1.5 w-1.5 rounded-full shrink-0"
            :style="{ backgroundColor: toneColorVar(versions[0].status) }"
          />
          <span>{{ versions[0].label }}</span>
        </span>
        <span
          v-if="versions.length > 1"
          class="inline-flex items-center rounded-md border border-border/60 bg-bg/85 px-1.5 py-0.5 text-[10px] font-semibold text-info backdrop-blur-xs shadow-xs"
        >
          {{ versions.length }}v
        </span>
      </div>

      <!-- Bottom TV Episode Progress Bar (v1 style) -->
      <div
        v-if="parsedProgressPct !== null"
        class="pointer-events-none absolute inset-x-0 bottom-0 bg-gradient-to-t from-black/80 via-black/45 to-transparent p-2 pt-5"
      >
        <div class="mb-1 flex items-center justify-between font-mono text-[10px] tabular-nums text-white/90">
          <span>{{ progress }}</span>
          <span>{{ parsedProgressPct }}%</span>
        </div>
        <div class="h-1 w-full overflow-hidden rounded-full bg-white/25">
          <div
            class="h-full rounded-full"
            :class="parsedProgressPct === 100 ? 'bg-emerald-400' : 'bg-amber-400'"
            :style="{ width: `${parsedProgressPct}%` }"
          />
        </div>
      </div>

      <!-- Subtle bottom lifecycle hairline when no TV progress bar -->
      <div
        v-else
        class="absolute inset-x-0 bottom-0 h-[2px]"
        :style="hairlineStyle"
      />
    </div>

    <!-- Clean v1 Card Footer -->
    <div class="flex flex-1 flex-col justify-between gap-1.5 bg-card p-2.5 min-w-0">
      <div class="flex items-center gap-1.5 min-w-0">
        <span
          v-if="selectable"
          data-obi-checkbox
          aria-hidden="true"
          class="flex h-4 w-4 shrink-0 items-center justify-center rounded border transition-colors"
          :class="checked ? 'border-accent bg-accent text-accent-fg' : 'border-border-strong bg-bg text-transparent'"
        >
          <Check class="h-3 w-3" />
        </span>
        <span class="truncate text-xs font-semibold tracking-tight text-fg" :title="title">
          {{ title }}
        </span>
      </div>

      <div
        v-if="versions.length > 0 || year || contentRating || !monitored || progress || metaRight"
        data-obi-meta-row
        class="flex flex-wrap items-center justify-between gap-x-1.5 gap-y-1 min-w-0"
      >
        <div v-if="versions.length > 0" class="flex flex-wrap items-center gap-1 min-w-0">
          <span
            v-for="(ver, idx) in versions"
            :key="`${ver.label}-${idx}`"
            class="inline-flex items-center gap-1 rounded-full bg-obi px-1.5 py-0.5 text-[10px] font-medium leading-none text-muted"
          >
            <span
              class="h-1.5 w-1.5 shrink-0 rounded-full"
              :style="{ backgroundColor: toneColorVar(ver.status) }"
            />
            <span class="truncate">{{ ver.label }}</span>
          </span>
        </div>

        <div
          v-if="year || contentRating || !monitored || progress || metaRight"
          class="ml-auto flex items-center gap-1.5 shrink-0"
        >
          <EyeOff
            v-if="!monitored"
            class="h-3 w-3 text-subtle"
            aria-hidden="true"
          />
          <span
            v-if="contentRating"
            data-obi-content-rating
            class="border border-border bg-obi px-1 py-0.5 font-mono text-[9px] leading-none text-muted rounded-chip"
          >
            {{ contentRating }}
          </span>
          <span
            v-if="progress || metaRight"
            class="font-mono text-[10px] tabular-nums text-muted"
          >
            {{ progress || metaRight }}
          </span>
          <span
            v-if="year"
            class="font-mono text-[10px] sm:text-[11px] tabular-nums text-muted"
          >
            {{ year }}
          </span>
        </div>
      </div>

      <slot name="obi-footer" />
    </div>
  </article>
</template>

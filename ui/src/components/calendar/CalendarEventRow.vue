<script setup lang="ts">
/**
 * Presentational release event list row shared across Calendar Agenda, Mobile Month, and Mobile Week views.
 */
import { type LifecycleTone, toneColorVar } from '@/components/primitives/types';
import type { CalendarEntryResponse } from '@/api/dashboard';
import { episodeCode } from '@/lib/format';

withDefaults(
  defineProps<{
    event: CalendarEntryResponse;
    tone: LifecycleTone;
    statusLabel: string;
    variant?: 'agenda' | 'card' | 'bg';
  }>(),
  {
    variant: 'agenda',
  },
);

const emit = defineEmits<{
  select: [event: CalendarEntryResponse];
}>();
</script>

<template>
  <button
    type="button"
    class="w-full relative text-left cursor-pointer min-w-0"
    :class="
      variant === 'agenda'
        ? 'px-4 py-2.5 pl-5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 hover:bg-obi/50'
        : variant === 'card'
          ? 'pl-3.5 pr-3 py-2 border border-border bg-card hover:border-border-strong rounded-ui flex items-center justify-between gap-2'
          : 'pl-3.5 pr-3 py-2 border border-border bg-bg hover:border-border-strong rounded-ui flex items-center justify-between gap-2'
    "
    @click="emit('select', event)"
  >
    <span
      class="absolute inset-y-0 left-0 w-[3px]"
      :class="variant !== 'agenda' ? 'rounded-l-ui' : ''"
      :style="{ backgroundColor: toneColorVar(tone) }"
    />
    <div class="min-w-0 flex-1 space-y-0.5">
      <div
        class="flex items-center min-w-0"
        :class="variant === 'agenda' ? 'flex-wrap gap-2' : 'gap-1.5'"
      >
        <span class="font-mono text-xs font-semibold text-fg shrink-0">
          {{
            event.season_number != null && event.episode_number != null
              ? episodeCode(event.season_number, event.episode_number)
              : event.event_kind.toUpperCase()
          }}
        </span>
        <span
          class="font-medium text-fg truncate"
          :class="variant === 'agenda' ? 'text-sm' : 'text-xs'"
        >
          {{ event.title }}
        </span>
      </div>
      <div v-if="event.episode_title" class="text-xs text-muted truncate">
        {{ event.episode_title }}
      </div>
    </div>
    <span class="font-mono text-[11px] shrink-0" :style="{ color: toneColorVar(tone) }">
      {{ statusLabel }}
    </span>
  </button>
</template>

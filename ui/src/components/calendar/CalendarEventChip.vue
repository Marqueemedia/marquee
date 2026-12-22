<script setup lang="ts">
/**
 * Compact release event chip shared across Desktop Calendar Month and Week grid cells.
 */
import { type LifecycleTone, toneColorVar } from '@/components/primitives/types';
import type { CalendarEntryResponse } from '@/api/dashboard';
import { episodeCode } from '@/lib/format';

withDefaults(
  defineProps<{
    event: CalendarEntryResponse;
    tone: LifecycleTone;
    comfortable?: boolean;
  }>(),
  {
    comfortable: false,
  },
);

const emit = defineEmits<{
  select: [event: CalendarEntryResponse];
}>();
</script>

<template>
  <button
    type="button"
    class="w-full relative pl-2 pr-1.5 text-left border border-border bg-card hover:border-border-strong rounded-[2px] cursor-pointer block min-w-0"
    :class="comfortable ? 'py-1.5' : 'py-1'"
    @click="emit('select', event)"
  >
    <span
      class="absolute inset-y-0 left-0 w-[2px]"
      :style="{ backgroundColor: toneColorVar(tone) }"
    />
    <div class="font-mono text-[10px] font-semibold text-fg truncate">
      {{
        event.season_number != null && event.episode_number != null
          ? episodeCode(event.season_number, event.episode_number)
          : event.event_kind.toUpperCase()
      }}
    </div>
    <div class="text-[11px] text-muted truncate">{{ event.title }}</div>
  </button>
</template>

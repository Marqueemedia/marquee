<script setup lang="ts">
/**
 * Alphabet A-Z quick-jump scrubber rail for library browse views.
 */
import type { ScrubberBucketResponse } from '@/api/libraries';

defineProps<{
  buckets: ScrubberBucketResponse[];
  activeLetter: string | null;
}>();

const emit = defineEmits<{
  pick: [letter: string | null];
}>();
</script>

<template>
  <nav
    v-if="buckets.length > 1"
    aria-label="Alphabetical jump scrubber"
    class="hidden md:flex sticky top-16 flex-col items-center gap-0.5 border border-border bg-card py-1.5 px-1 rounded-ui self-start shrink-0"
  >
    <button
      v-for="b in buckets"
      :key="b.letter"
      type="button"
      :aria-label="`Jump to ${b.letter} (${b.count} items)`"
      :aria-pressed="activeLetter === b.letter"
      :title="`${b.letter} (${b.count})`"
      class="flex h-6 w-7 items-center justify-center font-mono text-[11px] font-medium rounded-ui transition-colors cursor-pointer"
      :class="
        activeLetter === b.letter
          ? 'bg-accent text-accent-fg font-semibold'
          : 'text-muted hover:bg-obi hover:text-fg'
      "
      @click="emit('pick', activeLetter === b.letter ? null : b.letter)"
    >
      {{ b.letter }}
    </button>
  </nav>
</template>

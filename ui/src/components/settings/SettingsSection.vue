<script setup lang="ts">
/** Flat 1px-bordered `--card` plate with an `--obi` micro-label header for settings forms. */
withDefaults(
  defineProps<{
    title: string;
    description?: string | null;
    /** Removes body padding (for embedded ledgers/tables). */
    flush?: boolean;
  }>(),
  { description: null, flush: false },
);
</script>

<template>
  <section class="plate">
    <header class="plate-header">
      <div class="min-w-0">
        <h2 class="text-base font-semibold tracking-tight text-fg truncate">{{ title }}</h2>
      </div>
      <div v-if="$slots.actions" class="flex shrink-0 flex-wrap items-center gap-2">
        <slot name="actions" />
      </div>
    </header>
    <div :class="flush ? '' : 'plate-body space-y-4'">
      <p v-if="description" class="text-sm text-muted text-pretty" :class="flush ? 'px-5 pt-3.5' : ''">
        {{ description }}
      </p>
      <slot />
    </div>
  </section>
</template>

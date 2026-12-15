<script setup lang="ts">
import { ref } from 'vue';
import { SlidersHorizontal } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import { type CommandMetric, toneColorVar } from './types';

withDefaults(
  defineProps<{
    title?: string;
    metrics?: CommandMetric[];
    secondaryFilterCount?: number;
    showSecondaryToggle?: boolean;
  }>(),
  {
    title: undefined,
    metrics: () => [],
    secondaryFilterCount: 0,
    showSecondaryToggle: false,
  },
);

const { t } = useI18n();
const secondaryOpen = ref(false);
</script>

<template>
  <section class="border-b border-border pb-3.5 space-y-3 min-w-0">
    <div class="flex flex-col gap-3 lg:flex-row lg:items-center lg:justify-between min-w-0">
      <!-- Left: Optional title, live tabular metrics, and quick filters -->
      <div class="flex flex-wrap items-center gap-2 min-w-0">
        <slot name="left">
          <h2 v-if="title" class="text-base font-semibold tracking-tight text-fg">
            {{ title }}
          </h2>
        </slot>

        <span
          v-for="(metric, idx) in metrics"
          :key="`${metric.label}-${idx}`"
          class="inline-flex items-center gap-1.5 rounded-full border border-border bg-card px-2.5 py-0.5 font-mono text-[11px] tabular-nums text-muted shadow-xs"
        >
          <span
            v-if="metric.tone"
            class="h-1.5 w-1.5 rounded-full shrink-0"
            :style="{ backgroundColor: toneColorVar(metric.tone) }"
          />
          <span>{{ metric.label }}</span>
        </span>

        <slot name="filters" />
      </div>

      <!-- Right: Secondary filter drawer toggle + view switcher / actions -->
      <div class="flex flex-wrap items-center gap-2 shrink-0">
        <button
          v-if="showSecondaryToggle"
          type="button"
          class="inline-flex h-10 sm:h-8 items-center gap-1.5 border px-2.5 text-xs font-medium rounded-ui transition-colors cursor-pointer"
          :class="
            secondaryOpen || secondaryFilterCount > 0
              ? 'border-border-strong bg-obi text-fg'
              : 'border-border bg-card text-muted hover:text-fg hover:bg-obi'
          "
          :aria-expanded="secondaryOpen"
          @click="secondaryOpen = !secondaryOpen"
        >
          <SlidersHorizontal class="h-3.5 w-3.5 shrink-0" />
          <span>{{ t('common.filters') }}</span>
          <span
            v-if="secondaryFilterCount > 0"
            class="bg-accent-soft px-1.5 py-0.2 font-mono text-[10px] font-semibold tabular-nums text-accent rounded-chip"
          >
            {{ secondaryFilterCount }}
          </span>
        </button>

        <slot name="actions" />
      </div>
    </div>

    <!-- Collapsible Secondary Filter Strip -->
    <div
      v-if="showSecondaryToggle && secondaryOpen"
      class="rounded-xl border border-border bg-card p-3.5 shadow-xs"
    >
      <slot name="secondary" />
    </div>

    <!-- Optional inline banner (e.g. SSE scan progress bar) -->
    <slot name="banner" />
  </section>
</template>

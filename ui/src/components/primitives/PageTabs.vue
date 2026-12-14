<script setup lang="ts">
import type { ComponentPublicInstance } from 'vue';
import { type PageTabItem, toneColorVar, toneSoftVar } from './types';

const props = withDefaults(
  defineProps<{
    modelValue: string;
    tabs: PageTabItem[];
    ariaLabel?: string;
  }>(),
  {
    ariaLabel: 'Section tabs',
  },
);

const emit = defineEmits<{
  'update:modelValue': [value: string];
}>();

const tabButtons = new Map<string, HTMLButtonElement>();

function setTabButtonRef(id: string, el: Element | ComponentPublicInstance | null): void {
  if (el instanceof HTMLButtonElement) {
    tabButtons.set(id, el);
  } else {
    tabButtons.delete(id);
  }
}

function selectTab(id: string, disabled?: boolean): void {
  if (disabled) return;
  emit('update:modelValue', id);
}

function handleKeydown(event: KeyboardEvent, index: number): void {
  const enabledIndices = props.tabs
    .map((tab, idx) => (tab.disabled ? -1 : idx))
    .filter((idx) => idx !== -1);

  if (enabledIndices.length === 0) return;

  let nextIdx: number | undefined;
  const pos = enabledIndices.indexOf(index);

  if (event.key === 'ArrowRight') {
    nextIdx = enabledIndices[(pos + 1) % enabledIndices.length];
  } else if (event.key === 'ArrowLeft') {
    nextIdx = enabledIndices[(pos - 1 + enabledIndices.length) % enabledIndices.length];
  } else if (event.key === 'Home') {
    nextIdx = enabledIndices[0];
  } else if (event.key === 'End') {
    nextIdx = enabledIndices[enabledIndices.length - 1];
  }

  if (nextIdx !== undefined) {
    event.preventDefault();
    const targetTab = props.tabs[nextIdx];
    emit('update:modelValue', targetTab.id);
    tabButtons.get(targetTab.id)?.focus();
  }
}
</script>

<template>
  <div
    role="tablist"
    :aria-label="ariaLabel"
    class="flex items-center gap-1 overflow-x-auto border-b border-border max-w-full"
  >
    <button
      v-for="(tab, idx) in tabs"
      :key="tab.id"
      :ref="(el) => setTabButtonRef(tab.id, el)"
      type="button"
      role="tab"
      :aria-selected="modelValue === tab.id"
      :tabindex="modelValue === tab.id ? 0 : -1"
      :disabled="tab.disabled"
      class="relative inline-flex min-h-[40px] sm:min-h-[36px] shrink-0 items-center gap-2 border-b-2 px-3.5 py-2 text-xs font-medium whitespace-nowrap transition-colors cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed"
      :class="
        modelValue === tab.id
          ? 'border-accent text-fg font-semibold'
          : 'border-transparent text-muted hover:text-fg'
      "
      @click="selectTab(tab.id, tab.disabled)"
      @keydown="handleKeydown($event, idx)"
    >
      <span>{{ tab.label }}</span>
      <span
        v-if="tab.count !== undefined && tab.count !== null"
        class="px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums leading-none rounded-chip"
        :style="
          tab.tone
            ? {
                color: toneColorVar(tab.tone),
                backgroundColor: toneSoftVar(tab.tone),
              }
            : {
                color: 'var(--muted)',
                backgroundColor: 'var(--chip)',
              }
        "
      >
        {{ tab.count }}
      </span>
    </button>
  </div>
</template>

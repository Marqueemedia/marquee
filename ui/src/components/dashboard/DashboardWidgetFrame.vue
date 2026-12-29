<script setup lang="ts">
/**
 * Reusable framed widget shell with header, count badge, and action slot.
 */
import { RouterLink } from 'vue-router';
import { ArrowDown, ArrowRight, ArrowUp, Columns2, EyeOff, Maximize2 } from 'lucide-vue-next';

withDefaults(
  defineProps<{
    title: string;
    titleTo?: string | null;
    width: 'full' | 'half';
    customizeMode?: boolean;
    canMoveUp?: boolean;
    canMoveDown?: boolean;
  }>(),
  {
    titleTo: null,
    customizeMode: false,
    canMoveUp: true,
    canMoveDown: true,
  },
);

const emit = defineEmits<{
  moveUp: [];
  moveDown: [];
  toggleWidth: [];
  hide: [];
}>();
</script>

<template>
  <section
    class="rounded-xl border bg-card shadow-xs overflow-hidden flex flex-col min-w-0"
    :class="[
      width === 'full' ? 'lg:col-span-2' : 'lg:col-span-1',
      customizeMode ? 'border-dashed border-accent' : 'border-border',
    ]"
  >
    <header class="flex items-center justify-between gap-2 border-b border-border px-4 py-3 min-w-0">
      <div class="flex items-center gap-2 min-w-0">
        <RouterLink
          v-if="titleTo && !customizeMode"
          :to="titleTo"
          class="group inline-flex items-center gap-1.5 text-sm font-semibold tracking-tight text-fg truncate hover:text-accent transition-colors"
        >
          <span class="truncate">{{ title }}</span>
          <ArrowRight class="h-3.5 w-3.5 shrink-0 text-muted group-hover:text-accent transition-transform group-hover:translate-x-0.5" />
        </RouterLink>
        <span v-else class="text-sm font-semibold tracking-tight text-fg truncate">{{ title }}</span>
        <slot name="header-badge" />
      </div>

      <div v-if="customizeMode" class="flex items-center gap-1.5 sm:gap-1 shrink-0">
        <button
          type="button"
          class="flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-md border border-border bg-bg text-muted hover:text-fg cursor-pointer disabled:opacity-35"
          :disabled="!canMoveUp"
          aria-label="Move widget up"
          title="Move up"
          @click="emit('moveUp')"
        >
          <ArrowUp class="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          class="flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-md border border-border bg-bg text-muted hover:text-fg cursor-pointer disabled:opacity-35"
          :disabled="!canMoveDown"
          aria-label="Move widget down"
          title="Move down"
          @click="emit('moveDown')"
        >
          <ArrowDown class="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          class="inline-flex h-10 sm:h-7 items-center gap-1 px-2 sm:px-1.5 rounded-md border border-border bg-bg font-mono text-[10px] text-muted hover:text-fg cursor-pointer"
          :aria-label="width === 'full' ? 'Switch to half width' : 'Switch to full width'"
          :title="width === 'full' ? 'Switch to half width' : 'Switch to full width'"
          @click="emit('toggleWidth')"
        >
          <Columns2 v-if="width === 'full'" class="h-3 w-3" />
          <Maximize2 v-else class="h-3 w-3" />
          <span>{{ width === 'full' ? '1/2' : 'FULL' }}</span>
        </button>
        <button
          type="button"
          class="flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center rounded-md border border-border bg-bg text-muted hover:text-err cursor-pointer"
          aria-label="Hide widget"
          title="Hide widget"
          @click="emit('hide')"
        >
          <EyeOff class="h-3.5 w-3.5" />
        </button>
      </div>

      <div v-else class="flex items-center gap-2 shrink-0">
        <slot name="header-actions" />
      </div>
    </header>

    <div class="p-4 flex-1 min-w-0">
      <slot />
    </div>
  </section>
</template>

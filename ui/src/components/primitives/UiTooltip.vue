<script setup lang="ts">
import {
  TooltipArrow,
  TooltipContent,
  TooltipPortal,
  TooltipRoot,
  TooltipTrigger,
} from 'reka-ui';

withDefaults(
  defineProps<{
    label: string;
    side?: 'top' | 'right' | 'bottom' | 'left';
    sideOffset?: number;
    disabled?: boolean;
  }>(),
  {
    side: 'right',
    sideOffset: 8,
    disabled: false,
  },
);
</script>

<template>
  <slot v-if="disabled || !label" />
  <TooltipRoot v-else>
    <TooltipTrigger as-child>
      <slot />
    </TooltipTrigger>
    <TooltipPortal>
      <TooltipContent
        :side="side"
        :side-offset="sideOffset"
        class="z-[80] select-none rounded-ui border border-border-strong bg-card px-2.5 py-1 text-xs font-medium text-fg shadow-lg"
      >
        {{ label }}
        <TooltipArrow class="fill-card stroke-border-strong" :width="10" :height="5" />
      </TooltipContent>
    </TooltipPortal>
  </TooltipRoot>
</template>

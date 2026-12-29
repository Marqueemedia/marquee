<script setup lang="ts">
import { computed } from 'vue';
import {
  SelectContent,
  SelectItem,
  SelectItemIndicator,
  SelectItemText,
  SelectPortal,
  SelectRoot,
  SelectTrigger,
  SelectValue,
  SelectViewport,
} from 'reka-ui';
import { Check, ChevronDown } from 'lucide-vue-next';

export interface UiSelectOption {
  value: string;
  label: string;
  disabled?: boolean;
}

const EMPTY_SENTINEL = '__marquee_empty__';

const props = withDefaults(
  defineProps<{
    modelValue: string;
    options: UiSelectOption[];
    placeholder?: string;
    ariaLabel?: string;
    disabled?: boolean;
    size?: 'sm' | 'md';
  }>(),
  {
    placeholder: 'Select…',
    ariaLabel: undefined,
    disabled: false,
    size: 'md',
  },
);

const emit = defineEmits<{
  'update:modelValue': [value: string];
}>();

const internalValue = computed({
  get: () => (props.modelValue === '' ? EMPTY_SENTINEL : props.modelValue),
  set: (val: string) => {
    emit('update:modelValue', val === EMPTY_SENTINEL ? '' : val);
  },
});

const normalizedOptions = computed(() =>
  props.options.map((opt) => ({
    ...opt,
    internalValue: opt.value === '' ? EMPTY_SENTINEL : opt.value,
  })),
);

const selectedLabel = computed(
  () => props.options.find((opt) => opt.value === props.modelValue)?.label ?? '',
);
</script>

<template>
  <SelectRoot v-model="internalValue" :disabled="disabled">
    <SelectTrigger
      data-ui-select-trigger
      :aria-label="ariaLabel"
      class="inline-flex items-center justify-between gap-2 rounded-ui border border-border bg-card text-fg shadow-xs transition-colors hover:border-border-strong focus:border-accent focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:cursor-not-allowed disabled:opacity-55 cursor-pointer"
      :class="
        size === 'sm'
          ? 'min-h-10 sm:min-h-8 px-2.5 text-base sm:text-xs'
          : 'min-h-10 sm:min-h-9 px-3 text-base sm:text-sm'
      "
    >
      <SelectValue :placeholder="placeholder" class="truncate">
        {{ selectedLabel || placeholder }}
      </SelectValue>
      <ChevronDown class="h-3.5 w-3.5 shrink-0 text-muted" aria-hidden="true" />
    </SelectTrigger>

    <SelectPortal>
      <SelectContent
        position="popper"
        :side-offset="4"
        class="z-[75] max-h-72 min-w-[var(--reka-select-trigger-width)] overflow-hidden rounded-xl border border-border-strong bg-card text-fg shadow-xl"
      >
        <SelectViewport class="p-1">
          <SelectItem
            v-for="opt in normalizedOptions"
            :key="opt.internalValue"
            :value="opt.internalValue"
            :disabled="opt.disabled"
            class="relative flex min-h-9 sm:min-h-8 cursor-pointer select-none items-center justify-between gap-2 rounded-md px-2.5 py-1.5 text-sm sm:text-xs text-fg outline-none data-[highlighted]:bg-obi data-[state=checked]:font-semibold data-[disabled]:pointer-events-none data-[disabled]:opacity-45"
          >
            <SelectItemText>{{ opt.label }}</SelectItemText>
            <SelectItemIndicator class="inline-flex items-center text-accent">
              <Check class="h-3.5 w-3.5" aria-hidden="true" />
            </SelectItemIndicator>
          </SelectItem>
        </SelectViewport>
      </SelectContent>
    </SelectPortal>
  </SelectRoot>
</template>

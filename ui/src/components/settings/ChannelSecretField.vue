<script setup lang="ts">
/**
 * Reusable masked secret input with accessible show/hide toggle and optional "Clear saved" checkbox.
 * Used by `NotificationChannelModal.vue` to keep secret autofill hardening (`autocomplete="new-password"`)
 * and mobile touch hit targets consistent across all notification providers.
 */
import { Eye, EyeOff } from 'lucide-vue-next';

defineProps<{
  id: string;
  label: string;
  modelValue: string;
  showSecrets: boolean;
  configured?: boolean;
  placeholder?: string | null;
  hint?: string | null;
  clearable?: boolean;
  clearValue?: boolean;
  clearId?: string;
}>();

const emit = defineEmits<{
  'update:modelValue': [value: string];
  'update:showSecrets': [value: boolean];
  'update:clearValue': [value: boolean];
}>();
</script>

<template>
  <div class="block space-y-1">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <label :for="id" class="micro-label block">
        {{ label }}
        <span v-if="configured" class="text-ok ml-1">(Configured)</span>
      </label>
      <label
        v-if="clearable && configured"
        class="inline-flex items-center gap-1 text-[11px] text-muted cursor-pointer"
      >
        <input
          :id="clearId"
          :checked="Boolean(clearValue)"
          type="checkbox"
          class="rounded border-border"
          @change="emit('update:clearValue', ($event.target as HTMLInputElement).checked)"
        />
        <span>Clear saved</span>
      </label>
    </div>
    <div class="relative">
      <input
        :id="id"
        :value="modelValue"
        :type="showSecrets ? 'text' : 'password'"
        :disabled="Boolean(clearValue)"
        class="field font-mono text-base sm:text-sm pr-10"
        :placeholder="configured ? '•••••••• (leave blank to keep)' : (placeholder ?? '')"
        autocomplete="new-password"
        @input="emit('update:modelValue', ($event.target as HTMLInputElement).value)"
      />
      <button
        type="button"
        class="absolute right-1.5 top-1/2 -translate-y-1/2 p-1.5 text-muted hover:text-fg disabled:opacity-40"
        :disabled="Boolean(clearValue)"
        :aria-label="showSecrets ? 'Hide secrets' : 'Show secrets'"
        :aria-pressed="showSecrets"
        @click="emit('update:showSecrets', !showSecrets)"
      >
        <EyeOff v-if="showSecrets" class="h-4 w-4" />
        <Eye v-else class="h-4 w-4" />
      </button>
    </div>
    <p v-if="hint" class="text-[11px] text-muted">{{ hint }}</p>
  </div>
</template>

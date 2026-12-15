<script setup lang="ts">
import { useI18n } from 'vue-i18n';
import { Loader2, Save, SlidersHorizontal } from 'lucide-vue-next';
import type { InstanceFormState } from './types';

const { t } = useI18n();

defineProps<{
  form: InstanceFormState;
  isDirty: boolean;
  saving: boolean;
}>();

const emit = defineEmits<{
  save: [];
}>();
</script>

<template>
  <form class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="emit('save')">
    <header class="border-b border-border bg-obi px-4 py-2.5 flex items-center justify-between gap-2">
      <div class="flex items-center gap-2">
        <SlidersHorizontal class="h-3.5 w-3.5 text-muted" />
        <span class="micro-label">{{ t('settingsNetwork.instanceCardTitle') }}</span>
      </div>
      <span class="text-xs text-muted hidden sm:inline">{{ t('settingsNetwork.instanceCardDesc') }}</span>
    </header>

    <div class="p-4 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
      <label class="block space-y-1">
        <span class="micro-label">{{ t('settingsNetwork.instanceName') }}</span>
        <input
          v-model="form.instance_name"
          type="text"
          class="field text-base sm:text-sm"
          required
        />
      </label>
      <label class="block space-y-1">
        <span class="micro-label">{{ t('settingsNetwork.timezone') }}</span>
        <input
          v-model="form.timezone"
          type="text"
          class="field font-mono text-base sm:text-sm"
        />
        <span class="block text-[11px] text-muted">{{ t('settingsNetwork.timezoneHint') }}</span>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">{{ t('settingsNetwork.language') }}</span>
        <input
          v-model="form.language"
          type="text"
          class="field font-mono text-base sm:text-sm"
        />
        <span class="block text-[11px] text-muted">{{ t('settingsNetwork.languageHint') }}</span>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">{{ t('settingsNetwork.logLevel') }}</span>
        <select v-model="form.log_level" class="field text-base sm:text-sm">
          <option value="error">error</option>
          <option value="warn">warn</option>
          <option value="info">info</option>
          <option value="debug">debug</option>
          <option value="trace">trace</option>
        </select>
      </label>
    </div>

    <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
      <button
        type="submit"
        class="btn h-10 sm:h-8"
        :class="{ 'btn-primary': isDirty }"
        :disabled="saving"
      >
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>{{ t('settingsNetwork.saveInstance') }}</span>
      </button>
    </footer>
  </form>
</template>

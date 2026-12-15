<script setup lang="ts">
import { useI18n } from 'vue-i18n';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';

/**
 * Explicit confirmation dialog (Cancel / X / Escape / Confirm only — never backdrop dismiss).
 * Optional checkbox options (e.g. "Add to blocklist", "Delete files") are rendered via the
 * default slot; inline error text via `error`.
 */
withDefaults(
  defineProps<{
    open: boolean;
    title: string;
    message?: string | null;
    confirmLabel?: string | null;
    cancelLabel?: string | null;
    danger?: boolean;
    busy?: boolean;
    error?: string | null;
    confirmDisabled?: boolean;
  }>(),
  {
    message: null,
    confirmLabel: null,
    cancelLabel: null,
    danger: false,
    busy: false,
    error: null,
    confirmDisabled: false,
  },
);

const emit = defineEmits<{ close: []; confirm: [] }>();
const { t } = useI18n();
</script>

<template>
  <ArchitecturalModal :open="open" :title="title" size="sm" :busy="busy" @close="emit('close')">
    <div class="space-y-3">
      <p v-if="message" class="text-sm text-muted break-words">{{ message }}</p>
      <slot />
      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
    </div>
    <template #footer>
      <button type="button" class="btn" :disabled="busy" @click="emit('close')">
        {{ cancelLabel || t('common.cancel') }}
      </button>
      <button
        type="button"
        class="btn"
        :class="danger ? 'btn-danger' : 'btn-primary'"
        :disabled="busy || confirmDisabled"
        data-confirm
        @click="emit('confirm')"
      >
        {{ confirmLabel || t('common.confirm') }}
      </button>
    </template>
  </ArchitecturalModal>
</template>

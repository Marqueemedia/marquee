<script setup lang="ts">
/**
 * Reusable accessible dialog primitive with focus trapping, overlay stack Escape handling, and scroll lock.
 *
 * Supports responsive mobile bottom-sheet / desktop centered layouts via `dvh` sizing and `#header`/`#footer` slots.
 */
import { computed, ref } from 'vue';
import { X } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import { useFocusTrap } from '@/composables/useFocusTrap';
import { useOverlayStack } from '@/composables/useOverlayStack';

const props = withDefaults(
  defineProps<{
    open: boolean;
    title: string;
    subtitle?: string | null;
    size?: 'sm' | 'md' | 'lg' | 'xl' | 'full';
    align?: 'top' | 'center';
    busy?: boolean;
    closeOnEscape?: boolean;
  }>(),
  {
    subtitle: null,
    size: 'md',
    align: 'top',
    busy: false,
    closeOnEscape: true,
  },
);

const emit = defineEmits<{
  close: [];
}>();

const { t } = useI18n();

const widthClass = computed(() => {
  switch (props.size) {
    case 'sm':
      return 'max-w-md';
    case 'lg':
      return 'max-w-2xl';
    case 'xl':
      return 'max-w-4xl';
    case 'full':
      return 'max-w-6xl';
    case 'md':
    default:
      return 'max-w-lg';
  }
});

const dialogPanelRef = ref<HTMLElement | null>(null);
const isOpenRef = computed(() => props.open);

useFocusTrap(dialogPanelRef, isOpenRef);
useOverlayStack(isOpenRef, {
  lockScroll: true,
  onEscape: () => {
    if (props.closeOnEscape && !props.busy) {
      emit('close');
    }
  },
});

function requestClose(): void {
  if (props.busy) return;
  emit('close');
}
</script>

<template>
  <Teleport to="body">
    <Transition name="modal">
      <div
        v-if="open"
        class="fixed inset-0 z-50 flex justify-center"
        :class="
          align === 'center'
            ? 'items-center p-3 sm:p-6'
            : 'items-start px-3 py-4 sm:px-6 sm:pt-[8dvh] sm:pb-6'
        "
        role="dialog"
        aria-modal="true"
        :aria-label="title"
      >
        <!-- Backdrop: intentionally never closes modal on outside click -->
        <div
          class="fixed inset-0 bg-black/55 backdrop-blur-xs"
          aria-hidden="true"
          data-modal-backdrop
        />

        <div
          ref="dialogPanelRef"
          data-modal-panel
          tabindex="-1"
          class="relative z-10 flex w-full flex-col rounded-xl border border-border bg-card shadow-xl overflow-hidden outline-none"
          :class="[
            widthClass,
            align === 'center' ? 'max-h-[90dvh]' : 'max-h-[calc(100dvh-2rem)] sm:max-h-[86dvh]',
          ]"
        >
          <header class="flex items-start justify-between gap-3 border-b border-border px-5 py-4 shrink-0">
            <div class="min-w-0">
              <h2 class="text-base font-semibold tracking-tight text-fg">
                {{ title }}
              </h2>
              <p v-if="subtitle" class="text-xs text-muted mt-0.5">
                {{ subtitle }}
              </p>
            </div>
            <button
              type="button"
              class="flex h-10 w-10 sm:h-8 sm:w-8 shrink-0 items-center justify-center rounded-md border border-border bg-bg text-muted hover:text-fg hover:bg-obi cursor-pointer transition-colors disabled:opacity-45 disabled:cursor-not-allowed"
              :disabled="busy"
              :aria-label="t('common.close')"
              @click="requestClose"
            >
              <X class="h-4 w-4" />
            </button>
          </header>

          <div class="flex-1 overflow-y-auto p-5 min-h-0">
            <slot />
          </div>

          <footer
            v-if="$slots.footer"
            class="flex flex-wrap items-center justify-end gap-2 border-t border-border bg-obi/50 px-5 py-3.5 shrink-0"
          >
            <slot name="footer" />
          </footer>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

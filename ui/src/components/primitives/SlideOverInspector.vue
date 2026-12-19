<script setup lang="ts">
import { computed, ref } from 'vue';
import { useMediaQuery } from '@vueuse/core';
import { X } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import { useFocusTrap } from '@/composables/useFocusTrap';
import { useOverlayStack } from '@/composables/useOverlayStack';

const props = withDefaults(
  defineProps<{
    open: boolean;
    title: string;
    subtitle?: string | null;
    mode?: 'docked' | 'overlay';
    widthClass?: string;
    busy?: boolean;
    dockMinWidth?: string;
  }>(),
  {
    subtitle: null,
    mode: 'overlay',
    widthClass: 'sm:w-[440px]',
    busy: false,
    dockMinWidth: '(min-width: 1280px)',
  },
);

const emit = defineEmits<{
  close: [];
}>();

const { t } = useI18n();
const isDockViewport = useMediaQuery(computed(() => props.dockMinWidth));

const renderInlineDocked = computed(() => props.mode === 'docked' && isDockViewport.value);
const isTeleportedOverlay = computed(() => props.open && !renderInlineDocked.value);
const isOpenRef = computed(() => props.open);

const overlayPanelRef = ref<HTMLElement | null>(null);

function requestClose(): void {
  if (props.busy) return;
  emit('close');
}

useFocusTrap(overlayPanelRef, isTeleportedOverlay);
useOverlayStack(isTeleportedOverlay, {
  lockScroll: true,
  onEscape: requestClose,
});
useOverlayStack(
  computed(() => isOpenRef.value && renderInlineDocked.value),
  {
    lockScroll: false,
    onEscape: requestClose,
  },
);
</script>

<template>
  <!-- Docked Desktop Rail (xl+ when mode === 'docked') -->
  <aside
    v-if="open && renderInlineDocked"
    class="rounded-xl border border-border bg-card shadow-xs flex flex-col min-w-0 max-h-[calc(100dvh-6rem)] overflow-hidden"
    role="region"
    :aria-label="title"
  >
    <header class="flex items-start justify-between gap-3 border-b border-border px-4 py-3 shrink-0">
      <div class="min-w-0">
        <div v-if="subtitle" class="micro-label truncate">
          {{ subtitle }}
        </div>
        <h3 class="text-sm font-semibold tracking-tight text-fg truncate mt-0.5">
          {{ title }}
        </h3>
      </div>
      <button
        type="button"
        class="flex h-8 w-8 shrink-0 items-center justify-center border border-border bg-bg text-muted hover:text-fg hover:bg-obi rounded-ui cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed"
        :disabled="busy"
        :aria-label="t('common.close')"
        @click="requestClose"
      >
        <X class="h-4 w-4" />
      </button>
    </header>

    <div class="flex-1 overflow-y-auto p-4 min-h-0">
      <slot />
    </div>

    <footer
      v-if="$slots.footer"
      class="border-t border-border bg-obi px-4 py-3 shrink-0"
    >
      <slot name="footer" />
    </footer>
  </aside>

  <!-- Slide-Over Sheet (< xl, or whenever mode === 'overlay') -->
  <Teleport v-else to="body">
    <Transition name="drawer-right">
      <div
        v-if="isTeleportedOverlay"
        class="fixed inset-0 z-50 flex items-end sm:items-stretch sm:justify-end"
        role="dialog"
        aria-modal="true"
        :aria-label="title"
      >
        <!-- Backdrop (click closes inspector sheet when not busy) -->
        <div
          class="fixed inset-0 bg-black/55 backdrop-blur-xs"
          aria-hidden="true"
          @click="requestClose"
        />

        <!-- Panel: 90dvh bottom sheet on phones, full-dvh right drawer on sm+ -->
        <aside
          ref="overlayPanelRef"
          data-drawer-panel
          tabindex="-1"
          class="relative z-10 flex w-full max-h-[90dvh] sm:max-h-none sm:h-dvh flex-col border-t sm:border-t-0 sm:border-l border-border bg-card rounded-t-xl sm:rounded-none shadow-2xl outline-none"
          :class="widthClass"
        >
          <header class="flex items-start justify-between gap-3 border-b border-border px-4 py-3 shrink-0">
            <div class="min-w-0">
              <div v-if="subtitle" class="micro-label truncate">
                {{ subtitle }}
              </div>
              <h3 class="text-base sm:text-sm font-semibold tracking-tight text-fg truncate mt-0.5">
                {{ title }}
              </h3>
            </div>
            <button
              type="button"
              class="flex h-10 w-10 sm:h-8 sm:w-8 shrink-0 items-center justify-center border border-border bg-bg text-muted hover:text-fg hover:bg-obi rounded-ui cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed"
              :disabled="busy"
              :aria-label="t('common.close')"
              @click="requestClose"
            >
              <X class="h-4 w-4" />
            </button>
          </header>

          <div class="flex-1 overflow-y-auto p-4 pb-[max(1rem,env(safe-area-inset-bottom))] sm:pb-4 min-h-0">
            <slot />
          </div>

          <footer
            v-if="$slots.footer"
            class="border-t border-border bg-obi px-4 py-3 pb-[max(0.75rem,env(safe-area-inset-bottom))] sm:pb-3 shrink-0"
          >
            <slot name="footer" />
          </footer>
        </aside>
      </div>
    </Transition>
  </Teleport>
</template>

<script setup lang="ts">
/**
 * Fixed toast notification viewport rendering ephemeral status and action toasts from `useToastStore`.
 */
import { useRouter } from 'vue-router';
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  Info,
  X,
} from 'lucide-vue-next';
import { useToastStore, type ToastItem, type ToastTone } from '@/stores/toasts';

const router = useRouter();
const toasts = useToastStore();

function toneBorderClass(tone: ToastTone): string {
  switch (tone) {
    case 'ok':
      return 'border-ok/40';
    case 'warn':
      return 'border-warn/40';
    case 'err':
      return 'border-err/45';
    case 'info':
    default:
      return 'border-info/40';
  }
}

function toneStripeClass(tone: ToastTone): string {
  switch (tone) {
    case 'ok':
      return 'bg-ok';
    case 'warn':
      return 'bg-warn';
    case 'err':
      return 'bg-err';
    case 'info':
    default:
      return 'bg-info';
  }
}

function toneIconClass(tone: ToastTone): string {
  switch (tone) {
    case 'ok':
      return 'text-ok';
    case 'warn':
      return 'text-warn';
    case 'err':
      return 'text-err';
    case 'info':
    default:
      return 'text-info';
  }
}

function handleAction(toast: ToastItem): void {
  if (!toast.action) return;
  if (toast.action.onClick) {
    toast.action.onClick();
  }
  if (toast.action.to) {
    void router.push(toast.action.to);
  }
  toasts.dismiss(toast.id);
}
</script>

<template>
  <Teleport to="body">
    <div
      data-toast-viewport
      aria-live="polite"
      aria-relevant="additions text"
      class="pointer-events-none fixed right-3 bottom-[4.5rem] left-3 z-[70] flex flex-col gap-2 sm:left-auto sm:right-4 md:bottom-4 sm:w-96 pb-[env(safe-area-inset-bottom)]"
    >
      <TransitionGroup name="toast">
        <div
          v-for="(toast, idx) in toasts.items"
          :key="toast.id"
          data-toast-item
          :data-toast-tone="toast.tone"
          :role="toast.tone === 'err' ? 'alert' : 'status'"
          class="pointer-events-auto relative items-start gap-2.5 overflow-hidden rounded-ui border bg-card/95 px-3.5 py-2.5 shadow-xl backdrop-blur-sm"
          :class="[
            toneBorderClass(toast.tone),
            idx < toasts.items.length - 2 ? 'hidden sm:flex' : 'flex',
          ]"
          @mouseenter="toasts.pause(toast.id)"
          @mouseleave="toasts.resume(toast.id)"
          @focusin="toasts.pause(toast.id)"
          @focusout="toasts.resume(toast.id)"
        >
          <span
            class="absolute inset-y-0 left-0 w-1"
            :class="toneStripeClass(toast.tone)"
            aria-hidden="true"
          />

          <CheckCircle2
            v-if="toast.tone === 'ok'"
            class="mt-0.5 h-4 w-4 shrink-0"
            :class="toneIconClass(toast.tone)"
            aria-hidden="true"
          />
          <AlertTriangle
            v-else-if="toast.tone === 'warn'"
            class="mt-0.5 h-4 w-4 shrink-0"
            :class="toneIconClass(toast.tone)"
            aria-hidden="true"
          />
          <AlertCircle
            v-else-if="toast.tone === 'err'"
            class="mt-0.5 h-4 w-4 shrink-0"
            :class="toneIconClass(toast.tone)"
            aria-hidden="true"
          />
          <Info
            v-else
            class="mt-0.5 h-4 w-4 shrink-0"
            :class="toneIconClass(toast.tone)"
            aria-hidden="true"
          />

          <div class="min-w-0 flex-1 space-y-0.5">
            <div class="text-xs font-semibold text-fg leading-snug break-words">
              {{ toast.title }}
            </div>
            <p
              v-if="toast.description"
              class="text-xs text-muted leading-snug break-words"
            >
              {{ toast.description }}
            </p>
            <button
              v-if="toast.action"
              type="button"
              class="mt-1 inline-flex items-center font-mono text-[11px] font-semibold text-accent hover:underline cursor-pointer"
              @click="handleAction(toast)"
            >
              {{ toast.action.label }}
            </button>
          </div>

          <button
            type="button"
            class="flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-muted hover:bg-obi hover:text-fg transition-colors cursor-pointer"
            aria-label="Dismiss notification"
            @click="toasts.dismiss(toast.id)"
          >
            <X class="h-3.5 w-3.5" />
          </button>
        </div>
      </TransitionGroup>
    </div>
  </Teleport>
</template>

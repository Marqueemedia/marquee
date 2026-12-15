<script setup lang="ts">
import { useId } from 'vue';
import { useI18n } from 'vue-i18n';

withDefaults(
  defineProps<{
    showWordmark?: boolean;
    compact?: boolean;
    variant?: 'mark' | 'badge';
  }>(),
  {
    showWordmark: true,
    compact: false,
    variant: 'mark',
  },
);

const { t } = useI18n();
const uid = useId();
</script>

<template>
  <div class="inline-flex items-center gap-2.5 min-w-0">
    <div
      class="flex shrink-0 items-center justify-center rounded-md border border-border bg-card text-fg shadow-xs"
      :class="compact ? 'h-8 w-8' : 'h-8 w-8'"
      aria-hidden="true"
    >
      <svg
        v-if="variant === 'badge'"
        viewBox="0 0 64 64"
        fill="none"
        xmlns="http://www.w3.org/2000/svg"
        class="h-6 w-6"
      >
        <defs>
          <linearGradient :id="`marquee-bg-${uid}`" x1="0" y1="0" x2="64" y2="64" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stop-color="#1B1B1F" />
            <stop offset="100%" stop-color="#09090B" />
          </linearGradient>
          <radialGradient :id="`marquee-halo-${uid}`" cx="50%" cy="22%" r="50%">
            <stop offset="0%" stop-color="#E4E4E7" stop-opacity="0.28" />
            <stop offset="100%" stop-color="#E4E4E7" stop-opacity="0" />
          </radialGradient>
          <linearGradient :id="`marquee-stroke-${uid}`" x1="14" y1="18" x2="50" y2="49" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stop-color="#FFFFFF" />
            <stop offset="50%" stop-color="#D4D4D8" />
            <stop offset="100%" stop-color="#A1A1AA" />
          </linearGradient>
        </defs>
        <rect
          x="2"
          y="2"
          width="60"
          height="60"
          rx="14"
          :fill="`url(#marquee-bg-${uid})`"
          stroke="#2E2E34"
          stroke-width="1.5"
        />
        <rect x="2" y="2" width="60" height="60" rx="14" :fill="`url(#marquee-halo-${uid})`" />
        <circle cx="24" cy="17.5" r="2.3" fill="#D4D4D8" />
        <circle cx="32" cy="14.5" r="2.7" fill="#FFFFFF" />
        <circle cx="40" cy="17.5" r="2.3" fill="#D4D4D8" />
        <path
          d="M14 48V20.5C14 19.1 15.6 18.3 16.7 19.2L32 32.8L47.3 19.2C48.4 18.3 50 19.1 50 20.5V48"
          :stroke="`url(#marquee-stroke-${uid})`"
          stroke-width="6.2"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
      </svg>
      <svg
        v-else
        viewBox="0 0 64 64"
        fill="none"
        xmlns="http://www.w3.org/2000/svg"
        class="h-5 w-5 text-fg"
      >
        <circle cx="23.5" cy="16.5" r="2.8" fill="currentColor" opacity="0.72" />
        <circle cx="32" cy="13" r="3.2" fill="currentColor" />
        <circle cx="40.5" cy="16.5" r="2.8" fill="currentColor" opacity="0.72" />
        <path
          d="M12 50V20.5C12 19 13.7 18.2 14.9 19.1L32 34L49.1 19.1C50.3 18.2 52 19 52 20.5V50"
          stroke="currentColor"
          stroke-width="6.8"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
      </svg>
    </div>
    <span
      v-if="showWordmark"
      class="truncate text-sm font-semibold tracking-tight text-rail-fg"
    >
      {{ t('app.name') }}
    </span>
  </div>
</template>

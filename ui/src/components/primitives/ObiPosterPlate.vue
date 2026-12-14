<script setup lang="ts">
import { computed } from 'vue';
import { Check, EyeOff } from 'lucide-vue-next';
import { type LifecycleTone, type ObiVersionChip, toneColorVar } from './types';

const props = withDefaults(
  defineProps<{
    title: string;
    year?: number | string | null;
    posterUrl?: string | null;
    mediaType?: string | null;
    status?: LifecycleTone;
    versions?: ObiVersionChip[];
    progress?: string | null;
    metaRight?: string | null;
    selected?: boolean;
    selectable?: boolean;
    checked?: boolean;
    monitored?: boolean;
  }>(),
  {
    year: null,
    posterUrl: null,
    mediaType: null,
    status: 'muted',
    versions: () => [],
    progress: null,
    metaRight: null,
    selected: false,
    selectable: false,
    checked: false,
    monitored: true,
  },
);

const emit = defineEmits<{
  select: [];
  toggleCheck: [];
}>();

const hairlineStyle = computed(() => ({
  backgroundColor: toneColorVar(props.status),
}));

const fallbackMonogram = computed(() => {
  const words = props.title.trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return 'M';
  if (words.length === 1) return words[0].slice(0, 2).toUpperCase();
  return `${words[0][0]}${words[1][0]}`.toUpperCase();
});

function handlePlateClick(): void {
  if (props.selectable) {
    emit('toggleCheck');
  } else {
    emit('select');
  }
}
</script>

<template>
  <article
    class="cv-card group flex flex-col overflow-hidden border bg-card rounded-ui transition-colors cursor-pointer select-none focus-visible:outline-2 focus-visible:outline-accent"
    :class="[
      selected || checked
        ? 'border-accent ring-1 ring-accent'
        : 'border-border hover:border-border-strong',
    ]"
    tabindex="0"
    role="button"
    :aria-pressed="selectable ? checked : selected"
    :aria-label="year ? `${title} (${year})` : title"
    @click="handlePlateClick"
    @keydown.enter.prevent="handlePlateClick"
    @keydown.space.prevent="handlePlateClick"
  >
    <!-- Unobstructed 2:3 Poster Zone — Zero corner overlays or hover buttons -->
    <div class="relative aspect-[2/3] w-full overflow-hidden bg-bg">
      <img
        v-if="posterUrl"
        :src="posterUrl"
        :alt="title"
        loading="lazy"
        decoding="async"
        referrerpolicy="no-referrer"
        class="h-full w-full object-cover block"
      />
      <div
        v-else
        class="flex h-full w-full flex-col justify-between p-3 bg-card text-muted"
      >
        <div class="flex items-center justify-between gap-2 text-[10px] font-mono uppercase tracking-widest">
          <span>{{ mediaType || 'MEDIA' }}</span>
          <span v-if="year" class="tabular-nums">{{ year }}</span>
        </div>
        <div class="font-mono text-2xl font-bold tracking-tight text-subtle">
          {{ fallbackMonogram }}
        </div>
        <div class="text-xs font-medium text-fg line-clamp-2">
          {{ title }}
        </div>
      </div>

      <!-- 2px bottom lifecycle hairline -->
      <div
        class="absolute inset-x-0 bottom-0 h-[2px]"
        :style="hairlineStyle"
      />
    </div>

    <!-- Docked Modernist Obi-Strip -->
    <div class="flex flex-1 flex-col justify-between gap-1.5 border-t border-border bg-obi p-2.5 min-w-0">
      <div class="flex items-start justify-between gap-1.5 min-w-0">
        <div class="flex items-center gap-1.5 min-w-0 flex-1">
          <span
            v-if="selectable"
            data-obi-checkbox
            aria-hidden="true"
            class="flex h-4 w-4 shrink-0 items-center justify-center border rounded-chip transition-colors"
            :class="checked ? 'border-accent bg-accent text-accent-fg' : 'border-border-strong bg-card text-transparent'"
          >
            <Check class="h-3 w-3" />
          </span>
          <span class="truncate text-xs font-semibold tracking-tight text-fg">
            {{ title }}
          </span>
        </div>

        <div class="flex items-center gap-1 shrink-0">
          <EyeOff
            v-if="!monitored"
            class="h-3 w-3 text-subtle"
            aria-hidden="true"
          />
          <span
            v-if="year"
            class="font-mono text-[11px] tabular-nums text-muted"
          >
            {{ year }}
          </span>
        </div>
      </div>

      <div
        v-if="versions.length > 0 || progress || metaRight"
        class="flex flex-wrap items-center justify-between gap-1 min-w-0"
      >
        <div class="flex flex-wrap items-center gap-1 min-w-0">
          <span
            v-for="(ver, idx) in versions"
            :key="`${ver.label}-${idx}`"
            class="inline-flex items-center gap-1 bg-chip px-1.5 py-0.5 font-mono text-[10px] font-medium uppercase leading-none text-fg rounded-chip"
          >
            <span
              class="h-1.5 w-1.5 shrink-0 rounded-[1px]"
              :style="{ backgroundColor: toneColorVar(ver.status) }"
            />
            <span class="truncate">{{ ver.label }}</span>
          </span>
        </div>

        <span
          v-if="progress || metaRight"
          class="font-mono text-[10px] tabular-nums text-muted shrink-0"
        >
          {{ progress || metaRight }}
        </span>
      </div>

      <slot name="obi-footer" />
    </div>
  </article>
</template>

<script setup lang="ts">
import { computed } from 'vue';
import { EyeOff, SlidersHorizontal } from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import { type LifecycleTone, toneColorVar, toneSoftVar } from './types';

const props = withDefaults(
  defineProps<{
    label: string;
    libraryName?: string | null;
    folderPath?: string | null;
    profileName?: string | null;
    status?: LifecycleTone;
    statusLabel?: string | null;
    sizeLabel?: string | null;
    specs?: string | null;
    releaseGroup?: string | null;
    cfScore?: number | null;
    cfCutoff?: number | null;
    monitored?: boolean;
    routingMode?: 'auto' | 'pinned' | null;
    active?: boolean;
    clickable?: boolean;
    size?: 'sm' | 'md';
  }>(),
  {
    libraryName: null,
    folderPath: null,
    profileName: null,
    status: 'muted',
    statusLabel: null,
    sizeLabel: null,
    specs: null,
    releaseGroup: null,
    cfScore: null,
    cfCutoff: null,
    monitored: true,
    routingMode: null,
    active: false,
    clickable: false,
    size: 'md',
  },
);

const emit = defineEmits<{
  select: [];
}>();

const { t } = useI18n();

const lifecycleColor = computed(() => toneColorVar(props.status));
const lifecycleSoft = computed(() => toneSoftVar(props.status));

const hasScoreBar = computed(
  () => typeof props.cfScore === 'number' && typeof props.cfCutoff === 'number' && props.cfCutoff > 0,
);

const scorePercent = computed(() => {
  if (!hasScoreBar.value) return 0;
  const raw = Math.round(((props.cfScore ?? 0) / (props.cfCutoff ?? 1)) * 100);
  return Math.max(0, Math.min(100, raw));
});

const formattedScore = computed(() => {
  if (typeof props.cfScore !== 'number') return null;
  const prefix = props.cfScore > 0 ? '+' : '';
  return `${prefix}${props.cfScore.toLocaleString()}`;
});

const formattedCutoff = computed(() => {
  if (typeof props.cfCutoff !== 'number') return null;
  return props.cfCutoff.toLocaleString();
});
</script>

<template>
  <component
    :is="clickable ? 'button' : 'div'"
    :type="clickable ? 'button' : undefined"
    class="relative w-full text-left overflow-hidden border rounded-xl shadow-xs transition-colors min-w-0"
    :class="[
      size === 'sm' ? 'p-2.5 pl-3 space-y-1.5' : 'p-3 pl-3.5 space-y-2',
      active
        ? 'border-border-strong bg-obi'
        : 'border-border bg-card',
      clickable ? 'cursor-pointer hover:border-border-strong hover:bg-obi' : '',
    ]"
    @click="clickable ? emit('select') : undefined"
  >
    <!-- 2px / 3px sharp architectural lifecycle edge -->
    <span
      class="absolute inset-y-0 left-0"
      :class="size === 'sm' ? 'w-[2px]' : 'w-[3px]'"
      :style="{ backgroundColor: lifecycleColor }"
      aria-hidden="true"
    />

    <!-- Top row: Version Target label + Profile + Size / Status -->
    <div class="flex items-start justify-between gap-2 min-w-0">
      <div class="min-w-0 flex-1">
        <div class="flex flex-wrap items-center gap-1.5 min-w-0">
          <span class="font-mono text-xs font-semibold text-fg truncate">
            {{ label }}
          </span>
          <span
            v-if="libraryName"
            class="px-1.5 py-0.5 font-mono text-[10px] text-accent border border-accent/40 bg-accent-soft rounded-chip truncate max-w-[140px]"
            :title="libraryName"
          >
            {{ libraryName }}
          </span>
          <span
            v-if="routingMode === 'pinned'"
            class="px-1.5 py-0.5 font-mono text-[10px] text-muted border border-border bg-obi rounded-chip"
            title="Pinned to this library (routing rules skipped)"
          >
            Pinned
          </span>
          <EyeOff
            v-if="!monitored"
            class="h-3 w-3 shrink-0 text-subtle"
            aria-hidden="true"
          />
        </div>
        <div v-if="profileName" class="mt-1 flex items-center gap-1.5 min-w-0">
          <span
            class="inline-flex items-center gap-1 px-1.5 py-0.5 text-[11px] font-medium rounded-chip border truncate max-w-full"
            :class="
              profileName === 'No Profile'
                ? 'border-warn/40 bg-warn-soft text-warn'
                : 'border-border-strong bg-bg text-fg'
            "
            :title="`Quality Profile: ${profileName}`"
          >
            <SlidersHorizontal
              class="h-3 w-3 shrink-0"
              :class="profileName === 'No Profile' ? 'text-warn' : 'text-accent'"
              aria-hidden="true"
            />
            <span class="truncate">{{ profileName }}</span>
          </span>
        </div>
        <div
          v-if="folderPath"
          class="font-mono text-[10px] text-subtle truncate mt-0.5"
          :title="folderPath"
        >
          {{ folderPath }}
        </div>
      </div>

      <div class="flex items-center gap-2 shrink-0">
        <span
          v-if="sizeLabel"
          class="font-mono text-[11px] tabular-nums text-muted"
        >
          {{ sizeLabel }}
        </span>
        <span
          v-if="statusLabel"
          class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase tracking-wider rounded-chip border"
          :style="{
            color: lifecycleColor,
            backgroundColor: lifecycleSoft,
            borderColor: 'var(--border)',
          }"
        >
          {{ statusLabel }}
        </span>
      </div>
    </div>

    <!-- Monospace MediaInfo / Release Group line -->
    <div
      v-if="specs || releaseGroup"
      class="font-mono text-[11px] text-muted break-words min-w-0"
    >
      <span v-if="specs">{{ specs }}</span>
      <span v-if="specs && releaseGroup"> · </span>
      <span v-if="releaseGroup" class="text-fg font-medium">{{ releaseGroup }}</span>
    </div>

    <slot name="specs" />

    <!-- Custom Format Score & 4px progress bar -->
    <div v-if="hasScoreBar || formattedScore" class="space-y-1 pt-0.5">
      <div class="flex items-center justify-between text-[11px] font-mono tabular-nums">
        <span class="text-muted">{{ t('appearance.preview.cfScore') }}</span>
        <span class="text-fg">
          {{ formattedScore }}
          <template v-if="formattedCutoff"> / {{ formattedCutoff }}</template>
        </span>
      </div>
      <div v-if="hasScoreBar" class="h-1 w-full overflow-hidden bg-chip rounded-[1px]">
        <div
          class="h-full transition-all duration-150"
          :style="{
            width: `${scorePercent}%`,
            backgroundColor: lifecycleColor,
          }"
        />
      </div>
    </div>

    <slot name="actions" />
  </component>
</template>

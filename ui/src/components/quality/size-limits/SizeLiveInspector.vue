<script setup lang="ts">
/**
 * Sidebar inspector for tuning the selected quality tier's min, max, and preferred MB/min limits with real-world sample checks and storage estimates.
 */
import { Check, HardDrive, Loader2, RotateCcw, Save, X } from 'lucide-vue-next';
import { computed } from 'vue';
import type { QualityDefinitionResponse } from '@/api/quality';
import { formatSizeFromMbMin, qualityDisplayLabel } from '@/lib/quality';
import type { RuntimeOption, TierMeta } from './tierMeta';

const props = defineProps<{
  selectedTierId: string;
  selectedMeta: TierMeta;
  selectedDef: QualityDefinitionResponse;
  activeRuntime: RuntimeOption;
  showMbMin: boolean;
  dirty: boolean;
  saving: boolean;
}>();

const emit = defineEmits<{
  updateSliderMin: [val: number];
  updateSliderMax: [val: number];
  updateExactMin: [raw: string];
  updateExactMax: [raw: string];
  updateExactPreferred: [raw: string];
  toggleUnlimited: [checked: boolean];
  discard: [];
  save: [];
}>();

function formatMbMin(val: number): string {
  return Number.isInteger(val) ? String(val) : val.toFixed(1);
}

function sampleVerdict(mbMin: number): { ok: boolean; reason: string } {
  const lim = props.selectedDef;
  if (mbMin < lim.min_mb_per_min) {
    return { ok: false, reason: 'Too small (below min)' };
  }
  if (lim.max_mb_per_min !== null && lim.max_mb_per_min !== undefined && mbMin > lim.max_mb_per_min) {
    return { ok: false, reason: 'Too large (above max)' };
  }
  return { ok: true, reason: 'Accepted' };
}

const storageEstimate = computed(() => {
  const lim = props.selectedDef;
  const rt = props.activeRuntime;
  const avgMbMin =
    lim.max_mb_per_min === null || lim.max_mb_per_min === undefined
      ? Math.max(lim.min_mb_per_min * 1.6, 20)
      : (lim.min_mb_per_min + lim.max_mb_per_min) / 2;
  const singleGb = (avgMbMin * rt.mins) / 1024;
  const fmt = (gb: number) => (gb >= 1000 ? `${(gb / 1024).toFixed(1)} TB` : `${Math.round(gb)} GB`);
  if (rt.id === 'movie') {
    return {
      singleGb: singleGb.toFixed(1),
      aLabel: '100 Movies',
      aVal: fmt(singleGb * 100),
      bLabel: '500 Movies',
      bVal: fmt(singleGb * 500),
    };
  }
  return {
    singleGb: singleGb.toFixed(1),
    aLabel: '1 Season (10 eps)',
    aVal: fmt(singleGb * 10),
    bLabel: '10 Seasons (100 eps)',
    bVal: fmt(singleGb * 100),
  };
});
</script>

<template>
  <div class="lg:col-span-5 space-y-4 lg:sticky lg:top-4">
    <div class="plate">
      <div class="plate-header flex-wrap gap-2">
        <span class="micro-label">
          LIVE INSPECTOR · <span class="text-accent">{{ qualityDisplayLabel(selectedTierId) }}</span>
        </span>
        <span class="chip font-mono text-[10px]">{{ activeRuntime.label }}</span>
      </div>

      <div class="plate-body space-y-4">
        <!-- Min / Max Sliders -->
        <div class="rounded-ui border border-border bg-obi/40 p-3 space-y-3">
          <div class="space-y-1.5">
            <div class="flex items-center justify-between gap-2 text-xs">
              <span class="text-muted">Minimum Accepted</span>
              <span class="font-mono font-semibold text-fg shrink-0">
                {{ formatSizeFromMbMin(selectedDef.min_mb_per_min, activeRuntime.mins) }}
                <span v-if="showMbMin" class="text-muted">({{ formatMbMin(selectedDef.min_mb_per_min) }} MB/m)</span>
              </span>
            </div>
            <div class="flex items-center gap-2">
              <input
                type="range"
                min="0"
                :max="Math.round(selectedMeta.scaleMaxMbMin * 0.6)" aria-label="Minimum size in MB per minute"
                step="1"
                :value="Math.min(Math.round(selectedMeta.scaleMaxMbMin * 0.6), Math.round(selectedDef.min_mb_per_min))"
                class="flex-1 min-w-0 accent-[var(--accent)]"
                @input="emit('updateSliderMin', Number(($event.target as HTMLInputElement).value))"
              />
              <input
                :value="selectedDef.min_mb_per_min"
                type="number"
                min="0"
                step="0.1"
                aria-label="Min MB per minute"
                class="field w-24 shrink-0 font-mono text-base sm:text-xs"
                @input="emit('updateExactMin', ($event.target as HTMLInputElement).value)"
              />
            </div>
          </div>

          <div class="space-y-1.5">
            <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
              <span class="text-muted">Maximum Allowed</span>
              <div class="flex items-center gap-2.5">
                <label class="inline-flex items-center gap-1.5 cursor-pointer text-muted">
                  <input
                    type="checkbox"
                    :checked="selectedDef.max_mb_per_min === null || selectedDef.max_mb_per_min === undefined"
                    class="accent-[var(--accent)]"
                    @change="emit('toggleUnlimited', ($event.target as HTMLInputElement).checked)"
                  />
                  <span>Unlimited</span>
                </label>
                <span class="font-mono font-semibold text-fg">
                  {{ formatSizeFromMbMin(selectedDef.max_mb_per_min ?? null, activeRuntime.mins) }}
                </span>
              </div>
            </div>
            <div class="flex items-center gap-2">
              <input
                type="range"
                min="10"
                :max="selectedMeta.scaleMaxMbMin" aria-label="Maximum size in MB per minute"
                step="5"
                :disabled="selectedDef.max_mb_per_min === null || selectedDef.max_mb_per_min === undefined"
                :value="
                  selectedDef.max_mb_per_min === null || selectedDef.max_mb_per_min === undefined
                    ? selectedMeta.scaleMaxMbMin
                    : Math.min(selectedMeta.scaleMaxMbMin, Math.round(selectedDef.max_mb_per_min))
                "
                class="flex-1 min-w-0 accent-[var(--accent)] disabled:opacity-40"
                @input="emit('updateSliderMax', Number(($event.target as HTMLInputElement).value))"
              />
              <input
                :value="selectedDef.max_mb_per_min ?? ''"
                type="number"
                min="0"
                step="0.1"
                :disabled="selectedDef.max_mb_per_min === null || selectedDef.max_mb_per_min === undefined"
                placeholder="∞"
                aria-label="Max MB per minute"
                class="field w-24 shrink-0 font-mono text-base sm:text-xs disabled:opacity-50"
                @input="emit('updateExactMax', ($event.target as HTMLInputElement).value)"
              />
            </div>
          </div>

          <div class="space-y-1.5">
            <div class="flex items-center justify-between gap-2 text-xs">
              <span class="text-muted">Preferred Target (Optional)</span>
              <span class="font-mono font-semibold text-fg shrink-0">
                {{
                  selectedDef.preferred_mb_per_min !== null &&
                  selectedDef.preferred_mb_per_min !== undefined
                    ? formatSizeFromMbMin(selectedDef.preferred_mb_per_min, activeRuntime.mins)
                    : 'Not set'
                }}
              </span>
            </div>
            <div class="flex items-center gap-2">
              <span class="text-[11px] text-muted flex-1">
                Breaks ties when two releases have the same quality and custom format score.
              </span>
              <input
                :value="selectedDef.preferred_mb_per_min ?? ''"
                type="number"
                min="0"
                step="0.1"
                placeholder="Auto"
                aria-label="Preferred MB per minute"
                class="field w-24 shrink-0 font-mono text-base sm:text-xs"
                @input="emit('updateExactPreferred', ($event.target as HTMLInputElement).value)"
              />
            </div>
          </div>

          <div v-if="dirty" class="pt-1 flex flex-wrap justify-end gap-1.5">
            <button type="button" class="btn btn-sm" :disabled="saving" @click="emit('discard')">
              <RotateCcw class="h-3.5 w-3.5" />
              <span>Discard</span>
            </button>
            <button type="button" class="btn btn-sm btn-primary" :disabled="saving" @click="emit('save')">
              <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
              <Save v-else class="h-3.5 w-3.5" />
              <span>Save Custom Limits</span>
            </button>
          </div>
        </div>

        <!-- Real-World Sample Release Checks -->
        <div class="space-y-2">
          <span class="micro-label block">REAL-WORLD RELEASE CHECKS</span>
          <div class="divide-y divide-border rounded-ui border border-border bg-bg text-xs">
            <div
              v-for="sample in selectedMeta.samples"
              :key="sample.label"
              class="flex items-center justify-between gap-2 px-3 py-2"
            >
              <div class="min-w-0">
                <div class="font-medium text-fg truncate">{{ sample.label }}</div>
                <div class="font-mono text-[11px] text-muted">
                  {{ formatSizeFromMbMin(sample.mbMin, activeRuntime.mins) }}
                  <span v-if="showMbMin">({{ sample.mbMin }} MB/m)</span>
                </div>
              </div>
              <span
                class="chip shrink-0"
                :class="sampleVerdict(sample.mbMin).ok ? 'text-ok' : 'text-err'"
              >
                <Check v-if="sampleVerdict(sample.mbMin).ok" class="h-3 w-3" />
                <X v-else class="h-3 w-3" />
                {{ sampleVerdict(sample.mbMin).reason }}
              </span>
            </div>
          </div>
        </div>
      </div>
    </div>

    <!-- Storage Estimator -->
    <div class="plate">
      <div class="plate-header">
        <div class="flex items-center gap-1.5">
          <HardDrive class="h-3.5 w-3.5 text-accent" />
          <span class="micro-label">STORAGE ESTIMATOR</span>
        </div>
        <span class="font-mono text-[11px] text-muted">~{{ storageEstimate.singleGb }} GB / item</span>
      </div>
      <div class="plate-body grid grid-cols-2 gap-2.5 text-xs">
        <div class="rounded-ui border border-border bg-bg p-2.5">
          <div class="text-[11px] text-muted">{{ storageEstimate.aLabel }}</div>
          <div class="font-mono text-base font-semibold text-fg tabular-nums mt-0.5">
            {{ storageEstimate.aVal }}
          </div>
        </div>
        <div class="rounded-ui border border-border bg-bg p-2.5">
          <div class="text-[11px] text-muted">{{ storageEstimate.bLabel }}</div>
          <div class="font-mono text-base font-semibold text-fg tabular-nums mt-0.5">
            {{ storageEstimate.bVal }}
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * Header bar for switching Movies/TV Series size limits, selecting preset strategies, toggling preview runtimes, and editing exact MB/min overrides.
 */
import { Check, Loader2, RotateCcw, Save, SlidersHorizontal } from 'lucide-vue-next';
import type { QualityDefinitionResponse } from '@/api/quality';
import { formatSizeFromMbMin, qualityDisplayLabel } from '@/lib/quality';
import {
  RUNTIME_OPTIONS,
  type RuntimeId,
  type RuntimeOption,
  type SizeStrategyCardOption,
} from './tierMeta';

defineProps<{
  draft: QualityDefinitionResponse[];
  presetOptions: readonly SizeStrategyCardOption[];
  activePreset: string;
  activePresetName: string;
  activeRuntime: RuntimeOption;
  dirty: boolean;
  saving: boolean;
}>();

const showMbMin = defineModel<boolean>('showMbMin', { required: true });
const showCustomTable = defineModel<boolean>('showCustomTable', { required: true });
const runtimeId = defineModel<RuntimeId>('runtimeId', { required: true });
const mediaType = defineModel<'movie' | 'series'>('mediaType', { required: true });

const emit = defineEmits<{
  selectStrategy: [presetKey: string];
  updateMin: [tierName: string, raw: string];
  updateMax: [tierName: string, raw: string];
  updatePreferred: [tierName: string, raw: string];
  discard: [];
  save: [];
}>();
</script>

<template>
  <div class="grid gap-4 lg:grid-cols-12">
    <div class="plate lg:col-span-8">
      <div class="plate-header flex-wrap gap-2">
        <div class="flex flex-wrap items-center gap-2 min-w-0">
          <span class="micro-label">GLOBAL SIZE STRATEGY</span>
          <span class="chip text-ok">
            <Check class="h-3 w-3" />
            {{ activePresetName }}
          </span>
          <span v-if="dirty" class="chip text-warn">UNSAVED</span>
        </div>
        <div class="flex flex-wrap items-center gap-2.5 shrink-0">
          <div class="inline-flex rounded-ui border border-border overflow-hidden" role="group" aria-label="Size limit media type">
            <button
              type="button"
              class="px-2.5 py-1 text-xs font-medium cursor-pointer transition-colors"
              :class="
                mediaType === 'movie'
                  ? 'bg-accent text-accent-fg font-semibold'
                  : 'bg-bg text-muted hover:text-fg'
              "
              @click="mediaType = 'movie'"
            >
              Movies
            </button>
            <button
              type="button"
              class="px-2.5 py-1 text-xs font-medium cursor-pointer transition-colors border-l border-border"
              :class="
                mediaType === 'series'
                  ? 'bg-accent text-accent-fg font-semibold'
                  : 'bg-bg text-muted hover:text-fg'
              "
              @click="mediaType = 'series'"
            >
              TV Series
            </button>
          </div>
          <label class="inline-flex items-center gap-1.5 text-xs text-muted cursor-pointer select-none">
            <input v-model="showMbMin" type="checkbox" class="accent-[var(--accent)]" />
            <span>Show raw MB/min</span>
          </label>
          <button type="button" class="btn btn-sm" @click="showCustomTable = !showCustomTable">
            <SlidersHorizontal class="h-3.5 w-3.5" />
            <span>{{ showCustomTable ? 'Hide Exact Table' : 'Exact MB/min Table' }}</span>
          </button>
        </div>
      </div>

      <div class="plate-body space-y-4">
        <div class="grid gap-2 grid-cols-1 sm:grid-cols-2 lg:grid-cols-5">
          <button
            v-for="p in presetOptions"
            :key="p.key"
            type="button"
            :disabled="saving"
            :aria-pressed="activePreset === p.key"
            class="text-left rounded-ui border p-2.5 transition-colors flex flex-col justify-between min-w-0 cursor-pointer"
            :class="
              activePreset === p.key
                ? 'border-accent bg-accent/10 ring-1 ring-accent/40'
                : 'border-border bg-bg hover:border-border-strong'
            "
            @click="emit('selectStrategy', p.key)"
          >
            <div class="space-y-1">
              <div class="flex items-start justify-between gap-1">
                <span class="text-xs font-semibold text-fg leading-snug">{{ p.name }}</span>
                <span v-if="activePreset === p.key" class="chip text-ok text-[10px] shrink-0">ACTIVE</span>
                <span v-else class="chip text-[10px] shrink-0">{{ p.badge }}</span>
              </div>
              <p class="text-[11px] text-muted leading-snug">{{ p.tagline }}</p>
            </div>
          </button>
        </div>

        <!-- Power User Exact MB/min Table -->
        <div
          v-if="showCustomTable"
          class="rounded-ui border border-border bg-obi/40 p-3 space-y-3"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="min-w-0">
              <div class="text-xs font-semibold text-fg">Exact MB/min Overrides</div>
              <p class="text-[11px] text-muted">
                Leave Max blank for Unlimited. Changes preview live in GB for the selected runtime.
              </p>
            </div>
            <div v-if="dirty" class="flex items-center gap-1.5 shrink-0">
              <button type="button" class="btn btn-sm" :disabled="saving" @click="emit('discard')">
                <RotateCcw class="h-3.5 w-3.5" />
                <span>Discard</span>
              </button>
              <button type="button" class="btn btn-sm btn-primary" :disabled="saving" @click="emit('save')">
                <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
                <Save v-else class="h-3.5 w-3.5" />
                <span>Save Limits</span>
              </button>
            </div>
          </div>

          <div class="grid gap-2 sm:grid-cols-2">
            <div
              v-for="tier in draft"
              :key="String(tier.id)"
              class="rounded-ui border border-border bg-bg p-2.5 space-y-2 min-w-0"
            >
              <div class="flex items-center justify-between gap-2">
                <span class="text-xs font-semibold text-fg truncate">{{ qualityDisplayLabel(tier.quality_name) }}</span>
                <span class="text-[11px] font-mono text-muted shrink-0">
                  {{ formatSizeFromMbMin(tier.min_mb_per_min, activeRuntime.mins) }} –
                  {{ formatSizeFromMbMin(tier.max_mb_per_min ?? null, activeRuntime.mins) }}
                </span>
              </div>
              <div class="grid grid-cols-3 gap-2">
                <label class="block space-y-1">
                  <span class="micro-label">Min MB/min</span>
                  <input
                    :value="tier.min_mb_per_min"
                    type="number"
                    min="0"
                    step="0.1"
                    class="field font-mono text-base sm:text-xs"
                    @input="emit('updateMin', tier.quality_name, ($event.target as HTMLInputElement).value)"
                  />
                </label>
                <label class="block space-y-1">
                  <span class="micro-label">Pref MB/min</span>
                  <input
                    :value="tier.preferred_mb_per_min ?? ''"
                    type="number"
                    min="0"
                    step="0.1"
                    placeholder="Auto"
                    class="field font-mono text-base sm:text-xs"
                    @input="emit('updatePreferred', tier.quality_name, ($event.target as HTMLInputElement).value)"
                  />
                </label>
                <label class="block space-y-1">
                  <span class="micro-label">Max MB/min</span>
                  <input
                    :value="tier.max_mb_per_min ?? ''"
                    type="number"
                    min="0"
                    step="0.1"
                    placeholder="Unlimited"
                    class="field font-mono text-base sm:text-xs"
                    @input="emit('updateMax', tier.quality_name, ($event.target as HTMLInputElement).value)"
                  />
                </label>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>

    <!-- Runtime Context Switcher -->
    <div class="plate lg:col-span-4 flex flex-col justify-between">
      <div class="plate-header">
        <span class="micro-label">PREVIEW SIZES AS</span>
      </div>
      <div class="plate-body space-y-3">
        <p class="text-xs text-muted">
          Limits are stored in MB/min and automatically scale to each movie or episode's actual runtime.
        </p>
        <div class="grid grid-cols-3 gap-1.5">
          <button
            v-for="rt in RUNTIME_OPTIONS"
            :key="rt.id"
            type="button"
            class="min-h-9 sm:min-h-8 px-2 py-1 rounded-ui border text-xs font-medium cursor-pointer transition-colors"
            :class="
              runtimeId === rt.id
                ? 'border-accent bg-accent text-accent-fg font-semibold'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="runtimeId = rt.id"
          >
            {{ rt.label }}
          </button>
        </div>
        <div class="rounded-ui border border-border bg-obi/40 p-2.5 text-[11px] text-muted">
          Click any quality tier below to inspect &amp; tune its Min/Max sliders on the right.
        </div>
      </div>
    </div>
  </div>
</template>

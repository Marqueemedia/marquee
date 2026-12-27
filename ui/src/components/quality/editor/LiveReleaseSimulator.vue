<script setup lang="ts">
/**
 * Interactive release-name tester showing real-time quality and custom format scoring.
 */
import { Check, FlaskConical, Loader2, X } from 'lucide-vue-next';
import type { SimulationResponse } from '@/api/quality';

defineProps<{
  simulation: SimulationResponse | null;
  simulating: boolean;
  simulationError?: string;
  showRawScores: boolean;
  customReleaseTitle: string;
  customSizeGb: string;
}>();

const emit = defineEmits<{
  'update:customReleaseTitle': [value: string];
  'update:customSizeGb': [value: string];
  run: [];
}>();
</script>

<template>
  <div class="min-w-0 lg:col-span-5 lg:sticky lg:top-4">
    <div class="plate">
      <div class="plate-header">
        <div class="flex items-center gap-2">
          <FlaskConical class="h-3.5 w-3.5 text-accent" />
          <span class="micro-label">LIVE RELEASE SIMULATOR</span>
          <Loader2 v-if="simulating" class="h-3 w-3 animate-spin text-muted" />
        </div>
        <span v-if="simulation && showRawScores" class="font-mono text-[10px] text-muted">
          Cutoff CF: {{ simulation.effective_cutoff_format_score }}
        </span>
      </div>

      <div class="plate-body space-y-3">
        <!-- Custom Release Tester -->
        <div class="flex flex-col sm:flex-row gap-1.5">
          <input
            :value="customReleaseTitle" aria-label="Release title to test"
            type="text"
            placeholder="Test any release name…"
            class="field flex-1 min-w-0 font-mono text-base sm:text-xs"
            @input="emit('update:customReleaseTitle', ($event.target as HTMLInputElement).value)"
            @keyup.enter="emit('run')"
          />
          <div class="flex items-center gap-1.5 shrink-0">
            <input
              :value="customSizeGb"
              type="number"
              step="0.5"
              min="0.1"
              class="field w-20 font-mono text-base sm:text-xs"
              title="Size (GB)"
              aria-label="Size in GB"
              @input="emit('update:customSizeGb', ($event.target as HTMLInputElement).value)"
            />
            <button type="button" class="btn btn-sm shrink-0" :disabled="simulating" @click="emit('run')">
              Test
            </button>
          </div>
        </div>

        <p v-if="simulationError" class="alert alert-err text-xs" role="alert">
          {{ simulationError }}
        </p>

        <!-- Best Pick Callout -->
        <div
          v-if="simulation?.best_pick"
          class="rounded-ui border border-ok/50 bg-ok-soft p-3 space-y-1"
        >
          <div class="flex items-center gap-1.5 text-xs font-semibold text-ok">
            <Check class="h-3.5 w-3.5 shrink-0" />
            <span>Would grab first: {{ simulation.best_pick.quality_label }} ({{ simulation.best_pick.size_gb }} GB)</span>
          </div>
          <div class="font-mono text-[11px] text-muted truncate">
            {{ simulation.best_pick.raw_title }}
          </div>
        </div>
        <div
          v-else-if="simulation"
          class="rounded-ui border border-err/50 bg-err-soft p-3 text-xs text-err"
        >
          No sample releases would be grabbed with these settings.
        </div>

        <!-- Ranked Release List -->
        <div v-if="simulation?.releases.length" class="space-y-2 max-h-[600px] overflow-y-auto pr-0.5">
          <div
            v-for="rel in simulation.releases"
            :key="rel.raw_title"
            class="rounded-ui border p-2.5 space-y-1.5 text-xs"
            :class="
              rel.is_best_pick
                ? 'border-ok/50 bg-ok-soft/60'
                : rel.accepted
                  ? 'border-border bg-bg'
                  : 'border-dashed border-border bg-card opacity-70'
            "
          >
            <div class="flex items-start justify-between gap-2">
              <div class="min-w-0">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span v-if="rel.rank" class="font-mono text-[10px] text-ok font-semibold">#{{ rel.rank }}</span>
                  <span class="font-semibold text-fg">{{ rel.quality_label }}</span>
                  <span class="font-mono text-[11px] text-muted">· {{ rel.size_gb }} GB</span>
                  <span
                    v-if="showRawScores || rel.custom_format_score !== 0"
                    class="font-mono text-[11px] text-muted tabular-nums"
                  >
                    · {{ rel.custom_format_score >= 0 ? '+' : '' }}{{ rel.custom_format_score }}
                  </span>
                </div>
                <div class="text-[11px] text-muted">{{ rel.label }}</div>
              </div>
              <span
                class="chip shrink-0"
                :class="
                  rel.accepted
                    ? rel.meets_cutoff
                      ? 'text-ok'
                      : 'text-warn'
                    : 'text-err'
                "
              >
                <Check v-if="rel.accepted" class="h-3 w-3" />
                <X v-else class="h-3 w-3" />
                {{ rel.accepted ? (rel.meets_cutoff ? 'Cutoff Met' : 'OK · Upgrade') : 'NO' }}
              </span>
            </div>

            <div class="font-mono text-[10px] text-muted truncate">{{ rel.raw_title }}</div>

            <div v-if="rel.matched_formats.length" class="flex flex-wrap gap-1">
              <span v-for="mf in rel.matched_formats" :key="mf.id" class="chip text-[10px]">
                {{ mf.name }}
                <template v-if="showRawScores">
                  ({{ mf.score >= 0 ? '+' : '' }}{{ mf.score }})
                </template>
              </span>
            </div>
            <div v-if="rel.rejection_reasons.length" class="text-[11px] text-err">
              {{ rel.rejection_reasons.join(' · ') }}
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

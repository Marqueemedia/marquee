<script setup lang="ts">
/**
 * Plain-English summary banner explaining what a quality profile will grab and upgrade.
 */
import { Loader2, RotateCcw, Save, Trash2 } from 'lucide-vue-next';
import type { SimulationResponse } from '@/api/quality';
import type { DraftState } from './presets';

defineProps<{
  draft: DraftState;
  dirty: boolean;
  saving: boolean;
  simulation: SimulationResponse | null;
}>();

const emit = defineEmits<{
  dirty: [];
  mediaTypeChange: [];
  discard: [];
  save: [];
  requestDelete: [];
}>();
</script>

<template>
  <div class="plate">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex flex-wrap items-center gap-2 min-w-0 flex-1">
        <input
          v-model="draft.name"
          type="text"
          aria-label="Profile name"
          class="field w-auto min-w-[180px] font-semibold text-base sm:text-sm"
          @input="emit('dirty')"
        />
        <select
          v-if="draft.mode !== 'simple'"
          v-model="draft.media_type"
          aria-label="Media type"
          class="field w-auto max-w-full text-base sm:text-xs"
          @change="emit('mediaTypeChange')"
        >
          <option value="any">Movies &amp; TV</option>
          <option value="movie">Movies</option>
          <option value="series">TV Series</option>
          <option value="anime">Anime</option>
        </select>
        <span v-else class="chip uppercase">{{ draft.media_type }}</span>
        <span class="chip uppercase">{{ draft.source }}</span>
        <span v-if="dirty" class="chip text-warn">UNSAVED</span>
      </div>
      <div class="flex items-center gap-1.5 shrink-0">
        <button
          v-if="dirty"
          type="button"
          class="btn btn-sm"
          :disabled="saving"
          @click="emit('discard')"
        >
          <RotateCcw class="h-3.5 w-3.5" />
          <span>Discard</span>
        </button>
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="saving || !dirty"
          @click="emit('save')"
        >
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Profile</span>
        </button>
        <button
          type="button"
          class="btn btn-sm btn-danger"
          :disabled="saving"
          aria-label="Delete profile"
          title="Delete profile"
          @click="emit('requestDelete')"
        >
          <Trash2 class="h-3.5 w-3.5" />
        </button>
      </div>
    </div>

    <div class="plate-body space-y-3">
      <div class="flex flex-col sm:flex-row sm:items-center gap-2 pb-2 border-b border-border">
        <label class="flex flex-col sm:flex-row sm:items-center gap-1.5 sm:gap-2 min-w-0">
          <span class="micro-label shrink-0">Default Version Label</span>
          <input
            v-model="draft.default_label"
            type="text"
            maxlength="64"
            aria-label="Default version label"
            placeholder="e.g. 4K HDR, 1080p, Anime"
            class="field w-full sm:w-52 text-base sm:text-sm"
            @input="emit('dirty')"
          />
        </label>
        <p class="text-[11px] text-muted">
          Optional short label used automatically for requests, mobile adds, and scans when no routing rule override is set.
        </p>
      </div>

      <p class="text-xs text-fg leading-relaxed">
        {{ simulation?.summary.narrative ?? 'Evaluating profile behavior…' }}
      </p>

      <div v-if="simulation?.summary" class="grid gap-3 md:grid-cols-3 pt-2 border-t border-border">
        <div class="rounded-ui border border-border bg-bg p-2.5 space-y-1.5">
          <div class="text-[11px] font-semibold text-ok">Will Download</div>
          <div class="flex flex-wrap gap-1">
            <span
              v-for="q in simulation.summary.will_download"
              :key="q"
              class="chip text-ok text-[10px]"
            >
              {{ q }}
            </span>
            <span v-if="!simulation.summary.will_download.length" class="text-[11px] text-muted">
              Nothing allowed
            </span>
          </div>
        </div>

        <div class="rounded-ui border border-border bg-bg p-2.5 space-y-1.5">
          <div class="text-[11px] font-semibold text-err">Always Blocked</div>
          <div class="flex flex-wrap gap-1">
            <span
              v-for="b in simulation.summary.will_block"
              :key="b"
              class="chip text-err text-[10px]"
            >
              {{ b }}
            </span>
            <span v-if="!simulation.summary.will_block.length" class="text-[11px] text-muted">
              None
            </span>
          </div>
        </div>

        <div class="rounded-ui border border-border bg-bg p-2.5 space-y-1.5">
          <div class="text-[11px] font-semibold text-accent">Upgrade Story</div>
          <p class="text-[11px] text-muted leading-relaxed">
            {{ simulation.summary.upgrade_story }}
          </p>
        </div>
      </div>
    </div>
  </div>
</template>

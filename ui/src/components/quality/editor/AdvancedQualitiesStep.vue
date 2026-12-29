<script setup lang="ts">
/**
 * Step 1 of `AdvancedModeEditor`: Allowed quality tier ordering, upgrade target,
 * profile language gating, quality groups, and per-tier min/max/preferred size overrides.
 */
import { ArrowDown, ArrowUp } from 'lucide-vue-next';
import { computed, ref, watch } from 'vue';
import type { QualityDefinitionResponse, QualityTierConfig } from '@/api/quality';
import { formatSizeFromMbMin, qualityDisplayLabel } from '@/lib/quality';
import type { DraftState } from './presets';

const props = defineProps<{
  draft: DraftState;
  definitions: QualityDefinitionResponse[];
  showRawScores: boolean;
}>();

const emit = defineEmits<{
  dirty: [];
  error: [message: string];
}>();

const editingLimitsTier = ref<string | null>(null);

const isTvProfile = computed(
  () => props.draft.media_type === 'series' || props.draft.media_type === 'anime',
);

watch(
  () => props.draft.id,
  () => {
    editingLimitsTier.value = null;
  },
);

const PROFILE_LANGUAGE_OPTIONS = [
  { value: 'any', label: 'Any' },
  { value: 'original', label: 'Original' },
  { value: 'English', label: 'English' },
  { value: 'French', label: 'French' },
  { value: 'Spanish', label: 'Spanish' },
  { value: 'Spanish (Latino)', label: 'Spanish (Latino)' },
  { value: 'German', label: 'German' },
  { value: 'Italian', label: 'Italian' },
  { value: 'Japanese', label: 'Japanese' },
  { value: 'Korean', label: 'Korean' },
  { value: 'Portuguese', label: 'Portuguese' },
  { value: 'Portuguese (Brazil)', label: 'Portuguese (Brazil)' },
  { value: 'Russian', label: 'Russian' },
  { value: 'Chinese', label: 'Chinese' },
  { value: 'Hindi', label: 'Hindi' },
  { value: 'Dutch', label: 'Dutch' },
  { value: 'Swedish', label: 'Swedish' },
  { value: 'Polish', label: 'Polish' },
  { value: 'Arabic', label: 'Arabic' },
  { value: 'Turkish', label: 'Turkish' },
] as const;

function isTargetTier(tier: QualityTierConfig): boolean {
  const cutoff = props.draft.cutoff_quality.trim().toLowerCase();
  if (!cutoff) return false;
  if (tier.name.toLowerCase() === cutoff) return true;
  if (tier.group && tier.group.trim().toLowerCase() === cutoff) return true;
  return false;
}

function moveTier(idx: number, delta: -1 | 1): void {
  const nextIdx = idx + delta;
  if (nextIdx < 0 || nextIdx >= props.draft.qualities.length) return;
  const copy = [...props.draft.qualities];
  const [item] = copy.splice(idx, 1);
  copy.splice(nextIdx, 0, item);
  props.draft.qualities = copy;
  emit('dirty');
}

function toggleTierAllowed(idx: number, ev?: Event): void {
  const tier = props.draft.qualities[idx];
  if (tier.allowed) {
    const others = props.draft.qualities.filter((q, i) => i !== idx && q.allowed);
    if (!others.length) {
      if (ev?.target instanceof HTMLInputElement) {
        ev.target.checked = true;
      }
      emit('error', 'At least one quality tier must remain allowed.');
      return;
    }
    tier.allowed = false;
    if (isTargetTier(tier) && !others.some((q) => isTargetTier(q))) {
      props.draft.cutoff_quality = others[0].group?.trim() || others[0].name;
    }
  } else {
    tier.allowed = true;
  }
  emit('dirty');
}

function setCutoff(tier: QualityTierConfig): void {
  if (!tier.allowed) tier.allowed = true;
  props.draft.cutoff_quality = tier.group?.trim() || tier.name;
  emit('dirty');
}

function tierSizeHint(tier: QualityTierConfig): { label: string; isOverride: boolean } {
  const targetMedia = isTvProfile.value ? 'series' : 'movie';
  const lower = tier.name.toLowerCase();
  const globalDef =
    props.definitions.find(
      (d) => (d.media_type ?? 'movie') === targetMedia && d.quality_name.toLowerCase() === lower,
    ) ?? props.definitions.find((d) => d.quality_name.toLowerCase() === lower);
  const hasOverride =
    (tier.min_mb_per_min !== null && tier.min_mb_per_min !== undefined) ||
    (tier.max_mb_per_min !== null && tier.max_mb_per_min !== undefined) ||
    (tier.preferred_mb_per_min !== null && tier.preferred_mb_per_min !== undefined);
  const effMin = tier.min_mb_per_min ?? globalDef?.min_mb_per_min ?? 0;
  const effMax =
    tier.max_mb_per_min !== null && tier.max_mb_per_min !== undefined
      ? tier.max_mb_per_min
      : (globalDef?.max_mb_per_min ?? null);
  if (!hasOverride && !globalDef) return { label: '', isOverride: false };
  const mins = isTvProfile.value ? 50 : 120;
  return {
    label: `${formatSizeFromMbMin(effMin, mins)} – ${formatSizeFromMbMin(effMax, mins)}`,
    isOverride: hasOverride,
  };
}

function updateTierLimit(
  idx: number,
  field: 'min_mb_per_min' | 'max_mb_per_min' | 'preferred_mb_per_min',
  raw: string,
): void {
  const trimmed = raw.trim();
  if (trimmed === '') {
    props.draft.qualities[idx][field] = null;
  } else {
    const parsed = Number(trimmed);
    if (Number.isFinite(parsed) && parsed >= 0) {
      props.draft.qualities[idx][field] = parsed;
    }
  }
  emit('dirty');
}

function updateTierGroup(idx: number, raw: string): void {
  const trimmed = raw.trim();
  props.draft.qualities[idx].group = trimmed || null;
  emit('dirty');
}

function resetTierLimits(idx: number): void {
  props.draft.qualities[idx].min_mb_per_min = null;
  props.draft.qualities[idx].max_mb_per_min = null;
  props.draft.qualities[idx].preferred_mb_per_min = null;
  emit('dirty');
}
</script>

<template>
  <div class="plate">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex items-center gap-2">
        <span class="chip">STEP 1</span>
        <span class="micro-label">ALLOWED QUALITIES &amp; UPGRADE TARGET</span>
      </div>
      <div class="flex flex-wrap items-center gap-3">
        <label class="inline-flex items-center gap-2 text-xs text-fg">
          <span class="micro-label">Language</span>
          <select
            v-model="draft.language"
            class="field text-base sm:text-xs py-1 min-w-32"
            @change="emit('dirty')"
          >
            <option
              v-for="opt in PROFILE_LANGUAGE_OPTIONS"
              :key="opt.value"
              :value="opt.value"
            >
              {{ opt.label }}
            </option>
          </select>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input
            v-model="draft.upgrade_allowed"
            type="checkbox"
            class="accent-[var(--accent)]"
            @change="emit('dirty')"
          />
          <span>Allow automatic upgrades</span>
        </label>
      </div>
    </div>
    <div class="plate-body space-y-1.5">
      <div
        v-for="(tier, idx) in draft.qualities"
        :key="tier.name"
        class="rounded-ui border px-3 py-2 transition-colors space-y-2"
        :class="
          tier.allowed
            ? 'border-border-strong bg-bg'
            : 'border-dashed border-border bg-card opacity-60'
        "
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex flex-wrap items-center gap-2 min-w-0">
            <div class="flex items-center gap-0.5 shrink-0">
              <button
                type="button"
                class="btn btn-sm px-1.5"
                :disabled="idx === 0"
                :aria-label="`Move ${tier.name} up`"
                title="Move tier up (higher priority)"
                @click="moveTier(idx, -1)"
              >
                <ArrowUp class="h-3 w-3" />
              </button>
              <button
                type="button"
                class="btn btn-sm px-1.5"
                :disabled="idx === draft.qualities.length - 1"
                :aria-label="`Move ${tier.name} down`"
                title="Move tier down (lower priority)"
                @click="moveTier(idx, 1)"
              >
                <ArrowDown class="h-3 w-3" />
              </button>
            </div>
            <input
              type="checkbox"
              :checked="tier.allowed"
              :aria-label="`Allow ${qualityDisplayLabel(tier.name)}`"
              class="accent-[var(--accent)] cursor-pointer"
              @change="toggleTierAllowed(idx, $event)"
            />
            <span class="text-xs font-semibold text-fg">{{ qualityDisplayLabel(tier.name) }}</span>
            <span v-if="showRawScores" class="font-mono text-[11px] text-muted">{{ tier.name }}</span>
            <span v-if="tier.allowed && isTargetTier(tier)" class="chip text-accent text-[10px]">
              TARGET
            </span>
            <span v-if="tier.group" class="chip text-info text-[10px]">
              GROUP: {{ tier.group }}
            </span>
            <span v-if="tierSizeHint(tier).isOverride" class="chip text-warn text-[10px]">
              CUSTOM LIMITS
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-1.5 shrink-0">
            <span v-if="tierSizeHint(tier).label" class="font-mono text-[11px] text-muted">
              {{ tierSizeHint(tier).label }}
            </span>
            <button
              v-if="tier.allowed"
              type="button"
              class="btn btn-sm text-[11px]"
              @click="editingLimitsTier = editingLimitsTier === tier.name ? null : tier.name"
            >
              {{ editingLimitsTier === tier.name ? 'Hide' : 'Limits & Group' }}
            </button>
            <button
              v-if="tier.allowed && !isTargetTier(tier)"
              type="button"
              class="btn btn-sm text-[11px]"
              @click="setCutoff(tier)"
            >
              Set Target
            </button>
          </div>
        </div>

        <div
          v-if="editingLimitsTier === tier.name"
          class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-2 border-t border-border pt-2"
        >
          <label class="block space-y-1">
            <span class="micro-label">Quality Group</span>
            <input
              type="text"
              :value="tier.group ?? ''"
              placeholder="e.g. WEB 1080p"
              class="field text-base sm:text-xs"
              @input="updateTierGroup(idx, ($event.target as HTMLInputElement).value)"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Min MB/min</span>
            <input
              type="number"
              min="0"
              step="1"
              :value="tier.min_mb_per_min ?? ''"
              placeholder="Global default"
              class="field font-mono text-base sm:text-xs"
              @input="updateTierLimit(idx, 'min_mb_per_min', ($event.target as HTMLInputElement).value)"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Max MB/min</span>
            <input
              type="number"
              min="0"
              step="1"
              :value="tier.max_mb_per_min ?? ''"
              placeholder="Global default"
              class="field font-mono text-base sm:text-xs"
              @input="updateTierLimit(idx, 'max_mb_per_min', ($event.target as HTMLInputElement).value)"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Preferred MB/min</span>
            <input
              type="number"
              min="0"
              step="1"
              :value="tier.preferred_mb_per_min ?? ''"
              placeholder="Optional"
              class="field font-mono text-base sm:text-xs"
              @input="updateTierLimit(idx, 'preferred_mb_per_min', ($event.target as HTMLInputElement).value)"
            />
          </label>
          <div class="flex items-end">
            <button
              type="button"
              class="btn btn-sm w-full"
              :disabled="!tierSizeHint(tier).isOverride"
              @click="resetTierLimits(idx)"
            >
              Reset to Global
            </button>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * Simple Profile Editor 2.0 — Steps 1 & 2: per-profile size strategy, quality lifecycle stages,
 * lossless remux opt-in, anime presets, cutoff, and preference upgrade mode.
 *
 * Strictly mutates `draft.simple_config` and `draft.qualities` — never overwrites global
 * `quality_definitions`.
 */
import { Check, HardDrive } from 'lucide-vue-next';
import { computed } from 'vue';
import type { QualityDefinitionResponse, SimpleAnimePresetDef } from '@/api/quality';
import { formatSizeFromMbMin, qualityDisplayLabel } from '@/lib/quality';
import {
  catalogAnimePresets,
  catalogSizeStrategies,
  catalogStages,
  defaultSimpleConfigForMedia,
  isCutoffAllowed,
  isRemuxTier,
  resolveEffectiveCutoff,
  sizeScopeForDraft,
  stageDefaultAllowedTiers,
  stageIndexForTier,
  useSimpleCatalog,
  type DraftState,
  type LifecycleStage,
  type SizeStrategyKey,
} from './presets';

const props = defineProps<{
  draft: DraftState;
  definitions: QualityDefinitionResponse[];
}>();

const emit = defineEmits<{
  dirty: [];
  openSizeLimits: [];
  error: [message: string];
}>();

const { catalog } = useSimpleCatalog();
const sizeStrategies = computed(() => catalogSizeStrategies(catalog.value));
const animePresets = computed(() => catalogAnimePresets(catalog.value));

const isTvProfile = computed(
  () => props.draft.media_type === 'series' || props.draft.media_type === 'anime',
);
const activeScope = computed(() =>
  sizeScopeForDraft(props.draft.media_type, props.draft.simple_config.archetype),
);
const activeStages = computed<LifecycleStage[]>(() =>
  catalogStages(catalog.value, props.draft.media_type, props.draft.simple_config.archetype),
);
const selectedStrategy = computed(() => props.draft.simple_config.size_strategy ?? 'inherit');

const lifecycleRuntimeBasis = computed(() => {
  if (activeScope.value === 'anime') return { mins: 24, label: '24m anime episode' };
  if (activeScope.value === 'tv_daily') return { mins: 45, label: '45m daily broadcast' };
  if (activeScope.value === 'tv_weekly') return { mins: 45, label: '45m episode' };
  return { mins: 120, label: '2h movie' };
});

function stageSizeRange(stage: LifecycleStage): string | null {
  const { mins } = lifecycleRuntimeBasis.value;
  const strategy = sizeStrategies.value.find((s) => s.key === selectedStrategy.value);
  if (strategy) {
    const scopeTiers = strategy.tiersByScope[activeScope.value] ?? strategy.tiers;
    const tier = scopeTiers.find((t) => t.name.toLowerCase() === stage.canonical.toLowerCase());
    if (tier) {
      const minStr = formatSizeFromMbMin(tier.min_mb_per_min, mins);
      if (tier.max_mb_per_min == null) return `${minStr}+`;
      return `${minStr} – ${formatSizeFromMbMin(tier.max_mb_per_min, mins)}`;
    }
  }
  const target = isTvProfile.value ? 'series' : 'movie';
  const def =
    props.definitions.find(
      (d) => (d.media_type ?? 'movie') === target && d.quality_name.toLowerCase() === stage.canonical.toLowerCase(),
    ) ?? props.definitions.find((d) => d.quality_name.toLowerCase() === stage.canonical.toLowerCase());
  if (!def) return null;
  const minStr = formatSizeFromMbMin(def.min_mb_per_min, mins);
  return def.max_mb_per_min == null ? `${minStr}+` : `${minStr} – ${formatSizeFromMbMin(def.max_mb_per_min, mins)}`;
}

function selectSizeStrategy(key: SizeStrategyKey | 'inherit'): void {
  props.draft.simple_config.size_strategy = key;
  emit('dirty');
}

function isStageAllowed(stage: LifecycleStage): boolean {
  const tierSet = new Set(stage.tiers.map((t) => t.toLowerCase()));
  return props.draft.qualities.some((q) => q.allowed && tierSet.has(q.name.toLowerCase()));
}

const allowedStages = computed(() => activeStages.value.filter((s) => isStageAllowed(s)));

const currentTargetStageId = computed(() => {
  const idx = stageIndexForTier(activeStages.value, props.draft.cutoff_quality);
  const candidate = activeStages.value[idx];
  if (candidate && isStageAllowed(candidate)) return candidate.id;
  return allowedStages.value[allowedStages.value.length - 1]?.id ?? candidate?.id ?? '';
});

function isTierAllowed(tierName: string): boolean {
  return props.draft.qualities.some(
    (q) => q.allowed && q.name.toLowerCase() === tierName.toLowerCase(),
  );
}

function ensureAllowedCutoff(preferredStage?: LifecycleStage): void {
  if (isCutoffAllowed(props.draft.qualities, props.draft.cutoff_quality)) return;
  if (preferredStage) {
    const sibling =
      preferredStage.tiers.find(
        (t) => t.toLowerCase() === preferredStage.canonical.toLowerCase() && isTierAllowed(t),
      ) ?? preferredStage.tiers.find((t) => isTierAllowed(t));
    if (sibling) {
      props.draft.cutoff_quality = sibling;
      return;
    }
  }
  props.draft.cutoff_quality = resolveEffectiveCutoff(
    props.draft.qualities,
    props.draft.cutoff_quality,
    activeStages.value,
  );
}

function applyLifecycleRange(startStageId: string, targetStageId: string, includeRemux: boolean): void {
  const stages = activeStages.value;
  let sIdx = stages.findIndex((s) => s.id === startStageId);
  let tIdx = stages.findIndex((s) => s.id === targetStageId);
  if (sIdx < 0) sIdx = 0;
  if (tIdx < 0) tIdx = stages.length - 1;
  if (sIdx > tIdx) tIdx = sIdx;

  const allowedSet = new Set<string>();
  for (let i = sIdx; i <= tIdx; i++) {
    for (const tier of stageDefaultAllowedTiers(stages[i], includeRemux)) {
      allowedSet.add(tier.toLowerCase());
    }
  }
  props.draft.qualities = props.draft.qualities.map((q) => ({
    ...q,
    allowed: allowedSet.has(q.name.toLowerCase()),
  }));
  props.draft.cutoff_quality = stages[tIdx].canonical;
  ensureAllowedCutoff(stages[tIdx]);
  emit('dirty');
}

function stageState(stageId: string): 'blocked' | 'allowed' | 'target' | 'single' {
  const stage = activeStages.value.find((s) => s.id === stageId);
  if (!stage || !isStageAllowed(stage)) return 'blocked';
  if (allowedStages.value.length === 1) return 'single';
  if (stageId === currentTargetStageId.value) return 'target';
  return 'allowed';
}

function toggleIncludeRemux(checked: boolean): void {
  props.draft.simple_config.include_remux = checked;
  if (!checked) {
    props.draft.qualities = props.draft.qualities.map((q) =>
      isRemuxTier(q.name) ? { ...q, allowed: false } : q,
    );
    ensureAllowedCutoff();
  }
  emit('dirty');
}

function toggleSubTier(stage: LifecycleStage, tierName: string, ev?: Event): void {
  const lower = tierName.toLowerCase();
  const currentlyAllowed = isTierAllowed(tierName);
  const totalAllowed = props.draft.qualities.filter((q) => q.allowed).length;
  if (currentlyAllowed && totalAllowed <= 1) {
    if (ev?.target instanceof HTMLInputElement) ev.target.checked = true;
    emit('error', 'At least one quality tier must remain allowed.');
    return;
  }
  if (!currentlyAllowed && isRemuxTier(tierName)) {
    props.draft.simple_config.include_remux = true;
  }
  props.draft.qualities = props.draft.qualities.map((q) =>
    q.name.toLowerCase() === lower
      ? { ...q, allowed: !currentlyAllowed, group: stage.group ?? q.group ?? null }
      : q,
  );
  ensureAllowedCutoff(stage);
  emit('dirty');
}

function subTierShortLabel(tierName: string): string {
  switch (tierName) {
    case 'WEBDL-2160p':
    case 'WEBDL-1080p':
    case 'WEBDL-720p':
      return 'WEB-DL';
    case 'WEBRip-2160p':
    case 'WEBRip-1080p':
    case 'WEBRip-720p':
      return 'WEBRip';
    case 'Remux-2160p':
    case 'Remux-1080p':
      return 'Remux';
    case 'Bluray-2160p':
    case 'Bluray-1080p':
    case 'Bluray-720p':
      return 'Blu-ray';
    case 'HDTV-1080p':
      return '1080p HDTV';
    case 'HDTV-720p':
      return '720p HDTV';
    default:
      return qualityDisplayLabel(tierName);
  }
}

function onStagePillClick(stageId: string): void {
  const stages = activeStages.value;
  const idx = stages.findIndex((s) => s.id === stageId);
  if (idx < 0) return;
  const stage = stages[idx];
  const currentlyAllowed = isStageAllowed(stage);
  const tierSet = new Set(stage.tiers.map((t) => t.toLowerCase()));

  if (currentlyAllowed) {
    if (allowedStages.value.length <= 1) return;
    const wasTarget = stageId === currentTargetStageId.value;
    props.draft.qualities = props.draft.qualities.map((q) =>
      tierSet.has(q.name.toLowerCase()) ? { ...q, allowed: false } : q,
    );
    if (wasTarget) {
      const remaining = stages.filter((s) => s.id !== stageId && isStageAllowed(s));
      const nextTarget = remaining[remaining.length - 1];
      if (nextTarget) props.draft.cutoff_quality = nextTarget.canonical;
    }
    ensureAllowedCutoff();
  } else {
    const prevTargetIdx = stages.findIndex((s) => s.id === currentTargetStageId.value);
    const hadAnyAllowed = allowedStages.value.length > 0;
    const defaultSet = new Set(
      stageDefaultAllowedTiers(stage, Boolean(props.draft.simple_config.include_remux)).map((t) =>
        t.toLowerCase(),
      ),
    );
    props.draft.qualities = props.draft.qualities.map((q) =>
      defaultSet.has(q.name.toLowerCase())
        ? { ...q, allowed: true, group: stage.group ?? q.group ?? null }
        : q,
    );
    if (!hadAnyAllowed || idx > prevTargetIdx) {
      props.draft.cutoff_quality = stage.canonical;
    }
    ensureAllowedCutoff(stage);
  }
  emit('dirty');
}

function setTargetStage(stageId: string): void {
  const stage = activeStages.value.find((s) => s.id === stageId);
  if (!stage) return;
  if (!isStageAllowed(stage)) {
    const defaultSet = new Set(
      stageDefaultAllowedTiers(stage, Boolean(props.draft.simple_config.include_remux)).map((t) =>
        t.toLowerCase(),
      ),
    );
    props.draft.qualities = props.draft.qualities.map((q) =>
      defaultSet.has(q.name.toLowerCase())
        ? { ...q, allowed: true, group: stage.group ?? q.group ?? null }
        : q,
    );
  }
  props.draft.cutoff_quality =
    stage.tiers.find((t) => isTierAllowed(t) && t.toLowerCase() === stage.canonical.toLowerCase()) ??
    stage.tiers.find((t) => isTierAllowed(t)) ??
    stage.canonical;
  emit('dirty');
}

function applyAnimePreset(preset: SimpleAnimePresetDef): void {
  if (props.draft.simple_config.anime_preset === preset.id) {
    props.draft.simple_config.anime_preset = null;
    emit('dirty');
    return;
  }
  const base = defaultSimpleConfigForMedia('anime', true, preset.id);
  props.draft.simple_config = {
    ...base,
    ...preset.config,
    avoid_groups: [...(preset.config.avoid_groups ?? [])],
    prefer_groups: [...(preset.config.prefer_groups ?? [])],
  };
  props.draft.upgrade_allowed = true;
  applyLifecycleRange(
    preset.start_stage,
    preset.target_stage,
    Boolean(props.draft.simple_config.include_remux),
  );
}
</script>

<template>
  <!-- Step 1: Per-Profile Size Strategy -->
  <div class="plate">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex flex-wrap items-center gap-2">
        <span class="chip">STEP 1</span>
        <HardDrive class="h-3.5 w-3.5 text-muted" />
        <span class="micro-label">FILE SIZE TARGET</span>
        <span class="chip text-ok text-[10px]">THIS PROFILE ONLY</span>
      </div>
      <button
        type="button"
        class="text-[11px] font-mono text-muted hover:text-fg underline-offset-2 hover:underline cursor-pointer"
        @click="emit('openSizeLimits')"
      >
        Global Size Table →
      </button>
    </div>
    <div class="plate-body space-y-3">
      <p class="text-xs text-muted">
        Pick the file-size curve just for this profile — changing it never alters your other profiles or global defaults.
      </p>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
        <button
          v-for="preset in sizeStrategies"
          :key="preset.key"
          type="button"
          class="rounded-ui border p-2.5 text-left transition-colors cursor-pointer"
          :class="
            selectedStrategy === preset.key
              ? 'border-accent border-l-2 border-l-[var(--accent)] bg-accent/10'
              : 'border-border bg-bg hover:border-accent/50'
          "
          @click="selectSizeStrategy(preset.key)"
        >
          <div class="flex items-center justify-between gap-2">
            <span class="text-xs font-semibold text-fg flex items-center gap-1.5">
              <Check v-if="selectedStrategy === preset.key" class="h-3 w-3 text-accent" />
              <span>{{ preset.name }}</span>
            </span>
            <span class="font-mono text-[10px] px-1.5 py-0.5 rounded-chip border border-border bg-chip text-muted">
              {{ preset.badge }}
            </span>
          </div>
          <p class="mt-1 text-[11px] text-muted leading-snug">{{ preset.tagline }}</p>
        </button>
      </div>
      <label class="inline-flex items-center gap-2 text-[11px] text-muted cursor-pointer">
        <input
          type="checkbox"
          class="accent-[var(--accent)]"
          :checked="selectedStrategy === 'inherit'"
          @change="selectSizeStrategy(($event.target as HTMLInputElement).checked ? 'inherit' : 'balanced')"
        />
        <span>Inherit global size table from Advanced Rules</span>
      </label>
    </div>
  </div>

  <!-- Step 2: Quality Lifecycle Timeline -->
  <div class="plate">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex items-center gap-2">
        <span class="chip">STEP 2</span>
        <span class="micro-label">
          {{ activeScope === 'tv_daily' ? 'DAILY & BROADCAST LIFECYCLE' : isTvProfile ? 'TV / ANIME QUALITY LIFECYCLE' : 'MOVIE QUALITY LIFECYCLE' }}
        </span>
      </div>
      <div class="flex flex-wrap items-center gap-3">
        <label class="inline-flex items-center gap-1.5 text-xs text-fg cursor-pointer">
          <input
            type="checkbox"
            class="accent-[var(--accent)]"
            :checked="Boolean(draft.simple_config.include_remux)"
            @change="toggleIncludeRemux(($event.target as HTMLInputElement).checked)"
          />
          <span>Include Remux</span>
        </label>
        <label class="inline-flex items-center gap-1.5 text-xs text-fg cursor-pointer">
          <input
            v-model="draft.upgrade_allowed"
            type="checkbox"
            class="accent-[var(--accent)]"
            @change="emit('dirty')"
          />
          <span>Auto-upgrade</span>
        </label>
      </div>
    </div>

    <div class="plate-body space-y-3.5">
      <div v-if="draft.media_type === 'anime' && animePresets.length" class="space-y-1.5">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="micro-label block">CURATED ANIME PRESETS</span>
          <button
            v-if="draft.simple_config.anime_preset"
            type="button"
            class="text-[11px] font-medium text-muted underline hover:text-fg cursor-pointer"
            @click="draft.simple_config.anime_preset = null; emit('dirty')"
          >
            Clear anime preset
          </button>
        </div>
        <div class="grid gap-2 sm:grid-cols-2">
          <button
            v-for="ap in animePresets"
            :key="ap.id"
            type="button"
            class="rounded-ui border p-2.5 text-left transition-colors cursor-pointer"
            :class="
              draft.simple_config.anime_preset === ap.id
                ? 'border-accent bg-accent/10 ring-1 ring-accent/40'
                : 'border-border bg-bg hover:border-border-strong'
            "
            @click="applyAnimePreset(ap)"
          >
            <div class="flex items-center justify-between gap-1.5">
              <span class="text-xs font-semibold text-fg">{{ ap.name }}</span>
              <span v-if="draft.simple_config.anime_preset === ap.id" class="chip text-accent text-[10px] shrink-0">
                ACTIVE
              </span>
            </div>
            <div class="text-[10px] text-muted mt-0.5 leading-snug">{{ ap.description }}</div>
          </button>
        </div>
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2 text-xs text-muted">
        <span>Click any quality stage to allow or skip it, then pick your target cutoff.</span>
        <span class="font-mono text-[10px] tabular-nums">
          Est. size per {{ lifecycleRuntimeBasis.label }}
        </span>
      </div>

      <div class="grid grid-cols-2 gap-2 sm:grid-cols-3">
        <div
          v-for="stage in activeStages"
          :key="stage.id"
          class="rounded-ui border transition-colors flex flex-col justify-between"
          :class="
            stageState(stage.id) === 'target' || stageState(stage.id) === 'single'
              ? 'border-ok/60 bg-ok-soft'
              : stageState(stage.id) === 'allowed'
                ? 'border-accent bg-accent/10'
                : 'border-dashed border-border bg-bg opacity-55 hover:opacity-90'
          "
        >
          <button
            type="button"
            class="w-full p-2 text-left cursor-pointer"
            :title="stage.hint"
            @click="onStagePillClick(stage.id)"
          >
            <div class="flex items-center justify-between gap-1">
              <span class="text-xs font-semibold text-fg truncate">{{ stage.shortLabel }}</span>
              <span
                class="font-mono text-[10px] font-semibold shrink-0"
                :class="
                  stageState(stage.id) === 'target' || stageState(stage.id) === 'single'
                    ? 'text-ok'
                    : stageState(stage.id) === 'allowed'
                      ? 'text-accent'
                      : 'text-muted'
                "
              >
                {{
                  stageState(stage.id) === 'single'
                    ? 'ONLY'
                    : stageState(stage.id) === 'target'
                      ? 'TARGET'
                      : stageState(stage.id) === 'allowed'
                        ? 'ALLOWED'
                        : 'SKIP'
                }}
              </span>
            </div>
            <div class="mt-0.5 text-[10px] text-muted truncate">{{ stage.hint }}</div>
            <div v-if="stageSizeRange(stage)" class="mt-1 font-mono text-[10px] tabular-nums text-fg/80 truncate">
              ≈ {{ stageSizeRange(stage) }}
            </div>
          </button>
          <div
            v-if="stage.tiers.length > 1 && isStageAllowed(stage)"
            class="flex flex-wrap items-center gap-x-2.5 gap-y-1 border-t border-border/60 px-2 py-1.5"
          >
            <label
              v-for="tierName in stage.tiers"
              :key="tierName"
              class="inline-flex items-center gap-1 text-[10px] text-fg cursor-pointer select-none"
            >
              <input
                type="checkbox"
                class="accent-[var(--accent)]"
                :checked="isTierAllowed(tierName)"
                :aria-label="`Allow ${tierName}`"
                @change="toggleSubTier(stage, tierName, $event)"
              />
              <span>{{ subTierShortLabel(tierName) }}</span>
            </label>
          </div>
        </div>
      </div>

      <div class="grid gap-3 sm:grid-cols-2 pt-1">
        <label class="block space-y-1">
          <span class="micro-label">Upgrade Until (Target Cutoff)</span>
          <select
            :value="currentTargetStageId"
            class="field text-base sm:text-xs"
            :disabled="allowedStages.length <= 1"
            @change="setTargetStage(($event.target as HTMLSelectElement).value)"
          >
            <option v-for="s in allowedStages" :key="s.id" :value="s.id">{{ s.label }}</option>
          </select>
        </label>

        <div class="space-y-1">
          <span class="micro-label block">Same-Quality Upgrades</span>
          <div class="grid grid-cols-2 gap-1.5">
            <button
              type="button"
              class="rounded-ui border px-2 py-1.5 text-left text-[11px] cursor-pointer"
              :class="
                draft.simple_config.preference_upgrade_mode === 'major_improvements'
                  ? 'border-accent bg-accent/10 text-fg font-semibold'
                  : 'border-border bg-bg text-muted'
              "
              @click="draft.simple_config.preference_upgrade_mode = 'major_improvements'; emit('dirty')"
            >
              <div>Major upgrades</div>
              <div class="text-[10px] font-normal text-muted">HDR, Atmos, WEB-DL</div>
            </button>
            <button
              type="button"
              class="rounded-ui border px-2 py-1.5 text-left text-[11px] cursor-pointer"
              :class="
                draft.simple_config.preference_upgrade_mode !== 'major_improvements'
                  ? 'border-accent bg-accent/10 text-fg font-semibold'
                  : 'border-border bg-bg text-muted'
              "
              @click="draft.simple_config.preference_upgrade_mode = 'tiebreak_only'; emit('dirty')"
            >
              <div>Grab once &amp; stop</div>
              <div class="text-[10px] font-normal text-muted">Tie-break only</div>
            </button>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

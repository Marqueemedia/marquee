<script setup lang="ts">
/**
 * Guided Simple Lifecycle Mode quality profile editor.
 */
import { Check, HardDrive, Loader2, X } from 'lucide-vue-next';
import { computed, ref } from 'vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import BadGroupsFeedCard from '@/components/quality/BadGroupsFeedCard.vue';
import {
  applyQualitySizePreset,
  type QualityDefinitionResponse,
  type SimpleAnimePresetDef,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import { formatSizeFromMbMin, qualityDisplayLabel } from '@/lib/quality';
import {
  catalogAnimePresets,
  catalogSizeStrategies,
  catalogStages,
  defaultSimpleConfig,
  detectActiveSizeStrategy,
  isCutoffAllowed,
  resolveEffectiveCutoff,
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
  resimulate: [];
  openSizeLimits: [];
  definitionsUpdated: [definitions: QualityDefinitionResponse[]];
  notify: [message: string];
  error: [message: string];
}>();

const { catalog } = useSimpleCatalog();
const applyingSizePreset = ref<string | null>(null);
const pendingSizePreset = ref<SizeStrategyKey | null>(null);
const sizePresetError = ref<string | null>(null);
const avoidGroupInput = ref('');
const preferGroupInput = ref('');

const sizeStrategies = computed(() => catalogSizeStrategies(catalog.value));
const animePresets = computed(() => catalogAnimePresets(catalog.value));
const isTvProfile = computed(
  () => props.draft.media_type === 'series' || props.draft.media_type === 'anime',
);
const scopedDefinitions = computed(() => {
  const target = isTvProfile.value ? 'series' : 'movie';
  const matches = props.definitions.filter((d) => (d.media_type ?? 'movie') === target);
  return matches.length > 0 ? matches : props.definitions;
});
const activeSizeStrategy = computed(() =>
  detectActiveSizeStrategy(scopedDefinitions.value, sizeStrategies.value),
);

const activeStages = computed<LifecycleStage[]>(() =>
  catalogStages(catalog.value, props.draft.media_type),
);

const lifecycleRuntimeBasis = computed(() => {
  const mt = props.draft.media_type ?? 'movie';
  if (mt === 'anime') return { mins: 24, label: '24m anime episode' };
  if (mt === 'series') return { mins: 45, label: '45m episode' };
  return { mins: 120, label: '2h movie' };
});

function stageSizeRange(stage: LifecycleStage): string | null {
  const def = scopedDefinitions.value.find(
    (d) => d.quality_name.toLowerCase() === stage.canonical.toLowerCase(),
  );
  if (!def) return null;
  const { mins } = lifecycleRuntimeBasis.value;
  const minStr = formatSizeFromMbMin(def.min_mb_per_min, mins);
  if (def.max_mb_per_min === null || def.max_mb_per_min === undefined) {
    return `${minStr}+`;
  }
  const maxStr = formatSizeFromMbMin(def.max_mb_per_min, mins);
  return `${minStr} – ${maxStr}`;
}

const pendingSizePresetName = computed(() => {
  if (!pendingSizePreset.value) return '';
  return (
    sizeStrategies.value.find((p) => p.key === pendingSizePreset.value)?.name ??
    pendingSizePreset.value
  );
});

function requestApplySizeStrategy(presetKey: SizeStrategyKey): void {
  if (applyingSizePreset.value) return;
  sizePresetError.value = null;
  pendingSizePreset.value = presetKey;
}

function closeSizePresetModal(): void {
  if (applyingSizePreset.value) return;
  pendingSizePreset.value = null;
  sizePresetError.value = null;
}

async function confirmApplySizeStrategy(): Promise<void> {
  if (!pendingSizePreset.value || applyingSizePreset.value) return;
  const presetKey = pendingSizePreset.value;
  applyingSizePreset.value = presetKey;
  sizePresetError.value = null;
  try {
    const updated = await applyQualitySizePreset({ preset: presetKey });
    pendingSizePreset.value = null;
    emit('definitionsUpdated', updated);
    const label = sizeStrategies.value.find((p) => p.key === presetKey)?.name ?? presetKey;
    emit('notify', `Applied "${label}" global size strategy.`);
  } catch (err) {
    sizePresetError.value =
      err instanceof ApiClientError ? err.message : 'Failed to apply size strategy.';
  } finally {
    applyingSizePreset.value = null;
  }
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
  const fallback = allowedStages.value[allowedStages.value.length - 1];
  return fallback?.id ?? candidate?.id ?? activeStages.value[0]?.id ?? '';
});

function applyLifecycleRange(startStageId: string, targetStageId: string): void {
  const stages = activeStages.value;
  let sIdx = stages.findIndex((s) => s.id === startStageId);
  let tIdx = stages.findIndex((s) => s.id === targetStageId);
  if (sIdx < 0) sIdx = 0;
  if (tIdx < 0) tIdx = stages.length - 1;
  if (sIdx > tIdx) tIdx = sIdx;

  const allowedSet = new Set<string>();
  for (let i = sIdx; i <= tIdx; i++) {
    for (const tier of stages[i].tiers) allowedSet.add(tier.toLowerCase());
  }
  props.draft.qualities = props.draft.qualities.map((q) => ({
    ...q,
    allowed: allowedSet.has(q.name.toLowerCase()),
  }));
  props.draft.cutoff_quality = stages[tIdx].canonical;
  emit('dirty');
}

function stageState(stageId: string): 'blocked' | 'allowed' | 'target' | 'single' {
  const stage = activeStages.value.find((s) => s.id === stageId);
  if (!stage || !isStageAllowed(stage)) return 'blocked';
  if (allowedStages.value.length === 1) return 'single';
  if (stageId === currentTargetStageId.value) return 'target';
  return 'allowed';
}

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

function toggleSubTier(stage: LifecycleStage, tierName: string, ev?: Event): void {
  const lower = tierName.toLowerCase();
  const currentlyAllowed = isTierAllowed(tierName);
  const totalAllowed = props.draft.qualities.filter((q) => q.allowed).length;
  if (currentlyAllowed && totalAllowed <= 1) {
    if (ev?.target instanceof HTMLInputElement) {
      ev.target.checked = true;
    }
    emit('error', 'At least one quality tier must remain allowed.');
    return;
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
    case 'HDTV-720p':
      return '720p HDTV';
    case 'SD':
      return 'SD';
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
    // Keep at least one quality stage allowed
    if (allowedStages.value.length <= 1) return;
    const wasTarget = stageId === currentTargetStageId.value;
    props.draft.qualities = props.draft.qualities.map((q) =>
      tierSet.has(q.name.toLowerCase()) ? { ...q, allowed: false } : q,
    );
    if (wasTarget) {
      const remaining = stages.filter((s) => s.id !== stageId && isStageAllowed(s));
      const nextTarget = remaining[remaining.length - 1];
      if (nextTarget) {
        props.draft.cutoff_quality =
          nextTarget.tiers.find(
            (t) => t.toLowerCase() === nextTarget.canonical.toLowerCase() && isTierAllowed(t),
          ) ??
          nextTarget.tiers.find((t) => isTierAllowed(t)) ??
          nextTarget.canonical;
      }
    }
    ensureAllowedCutoff();
  } else {
    const prevTargetIdx = stages.findIndex((s) => s.id === currentTargetStageId.value);
    const hadAnyAllowed = allowedStages.value.length > 0;
    props.draft.qualities = props.draft.qualities.map((q) =>
      tierSet.has(q.name.toLowerCase())
        ? { ...q, allowed: true, group: stage.group ?? q.group ?? null }
        : q,
    );
    if (!hadAnyAllowed || idx > prevTargetIdx) {
      props.draft.cutoff_quality = stage.canonical;
    }
    ensureAllowedCutoff();
  }
  emit('dirty');
}

function setTargetStage(stageId: string): void {
  const stage = activeStages.value.find((s) => s.id === stageId);
  if (!stage) return;
  const tierSet = new Set(stage.tiers.map((t) => t.toLowerCase()));
  if (!isStageAllowed(stage)) {
    props.draft.qualities = props.draft.qualities.map((q) =>
      tierSet.has(q.name.toLowerCase())
        ? { ...q, allowed: true, group: stage.group ?? q.group ?? null }
        : q,
    );
  }
  const activeCanonical =
    stage.tiers.find((t) => isTierAllowed(t) && t.toLowerCase() === stage.canonical.toLowerCase()) ??
    stage.tiers.find((t) => isTierAllowed(t)) ??
    stage.canonical;
  props.draft.cutoff_quality = activeCanonical;
  emit('dirty');
}

function applyAnimePreset(preset: SimpleAnimePresetDef): void {
  if (props.draft.simple_config.anime_preset === preset.id) {
    props.draft.simple_config.anime_preset = null;
    emit('dirty');
    return;
  }
  props.draft.simple_config = {
    ...defaultSimpleConfig(true),
    ...preset.config,
    avoid_groups: [...(preset.config.avoid_groups ?? [])],
    prefer_groups: [...(preset.config.prefer_groups ?? [])],
  };
  props.draft.upgrade_allowed = true;
  applyLifecycleRange(preset.start_stage, preset.target_stage);
}

function addGroupChip(listKey: 'avoid_groups' | 'prefer_groups'): void {
  const raw = listKey === 'avoid_groups' ? avoidGroupInput.value : preferGroupInput.value;
  const entries = raw
    .split(/[,\s]+/)
    .map((s) => s.trim())
    .filter(Boolean);
  if (!entries.length) return;
  const list = props.draft.simple_config[listKey] ?? [];
  props.draft.simple_config[listKey] = list;
  for (const name of entries) {
    if (!list.some((g) => g.toLowerCase() === name.toLowerCase())) {
      list.push(name);
    }
  }
  if (listKey === 'avoid_groups') avoidGroupInput.value = '';
  else preferGroupInput.value = '';
  emit('dirty');
}

function removeGroupChip(listKey: 'avoid_groups' | 'prefer_groups', name: string): void {
  props.draft.simple_config[listKey] = (props.draft.simple_config[listKey] ?? []).filter(
    (g) => g !== name,
  );
  emit('dirty');
}
</script>

<template>
  <!-- Step 1: Global Size Strategy -->
  <div class="plate">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex flex-wrap items-center gap-2">
        <span class="chip">STEP 1</span>
        <HardDrive class="h-3.5 w-3.5 text-muted" />
        <span class="micro-label">GLOBAL SIZE STRATEGY</span>
        <span class="chip text-info text-[10px]">GLOBAL · SAVES IMMEDIATELY</span>
        <span v-if="activeSizeStrategy === 'custom'" class="chip text-warn">CUSTOM</span>
      </div>
      <button
        type="button"
        class="text-[11px] font-mono text-muted hover:text-fg underline-offset-2 hover:underline cursor-pointer"
        @click="emit('openSizeLimits')"
      >
        Fine-tune in Size Limits →
      </button>
    </div>
    <div class="plate-body space-y-3">
      <p class="text-xs text-muted">
        Choose your default file size floors and ceilings across all quality tiers. Approximate file sizes update immediately in Step 2 below.
      </p>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
        <button
          v-for="preset in sizeStrategies"
          :key="preset.key"
          type="button"
          :disabled="applyingSizePreset !== null"
          class="rounded-ui border p-2.5 text-left transition-colors cursor-pointer disabled:opacity-60"
          :class="
            activeSizeStrategy === preset.key
              ? 'border-accent border-l-2 border-l-[var(--accent)] bg-accent/10'
              : 'border-border bg-bg hover:border-accent/50'
          "
          @click="requestApplySizeStrategy(preset.key)"
        >
          <div class="flex items-center justify-between gap-2">
            <span class="text-xs font-semibold text-fg flex items-center gap-1.5">
              <Loader2
                v-if="applyingSizePreset === preset.key"
                class="h-3 w-3 animate-spin text-accent"
              />
              <Check
                v-else-if="activeSizeStrategy === preset.key"
                class="h-3 w-3 text-accent"
              />
              <span>{{ preset.name }}</span>
            </span>
            <span
              class="font-mono text-[10px] px-1.5 py-0.5 rounded-chip border"
              :class="
                activeSizeStrategy === preset.key
                  ? 'border-accent/50 bg-accent/15 text-fg'
                  : 'border-border bg-chip text-muted'
              "
            >
              {{ preset.badge }}
            </span>
          </div>
          <p class="mt-1 text-[11px] text-muted leading-snug">{{ preset.tagline }}</p>
        </button>
      </div>
    </div>
  </div>

  <!-- Step 2: Lifecycle Timeline -->
  <div class="plate">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex items-center gap-2">
        <span class="chip">STEP 2</span>
        <span class="micro-label">
          {{ isTvProfile ? 'TV / ANIME QUALITY LIFECYCLE' : 'MOVIE QUALITY LIFECYCLE' }}
        </span>
      </div>
      <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
        <input
          v-model="draft.upgrade_allowed"
          type="checkbox"
          class="accent-[var(--accent)]"
          @change="emit('dirty')"
        />
        <span>Auto-upgrade over time</span>
      </label>
    </div>

    <div class="plate-body space-y-3.5">
      <!-- Curated Anime Presets when media_type === anime -->
      <div v-if="draft.media_type === 'anime' && animePresets.length" class="space-y-1.5">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="micro-label">CURATED ANIME PRESETS</span>
          <button
            v-if="draft.simple_config.anime_preset"
            type="button"
            class="text-[11px] font-mono text-muted hover:text-fg underline-offset-2 hover:underline cursor-pointer"
            @click="draft.simple_config.anime_preset = null; emit('dirty')"
          >
            Clear anime preset
          </button>
        </div>
        <div class="grid gap-2 sm:grid-cols-3">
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
        <span>Click any quality below to allow or skip it individually, then choose your upgrade cutoff.</span>
        <span class="font-mono text-[10px] tabular-nums">
          Est. size per {{ lifecycleRuntimeBasis.label }}
        </span>
      </div>

      <!-- Individual Quality Stage Toggles with per-profile sub-tier checkboxes -->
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
            <div
              v-if="stageSizeRange(stage)"
              class="mt-1 font-mono text-[10px] tabular-nums text-fg/80 truncate"
            >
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

      <!-- Target Cutoff Dropdown -->
      <div class="pt-1 max-w-sm">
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
      </div>
    </div>
  </div>

  <!-- Step 3: Video Format, Language & Compatibility -->
  <div class="plate">
    <div class="plate-header">
      <div class="flex items-center gap-2">
        <span class="chip">STEP 3</span>
        <span class="micro-label">VIDEO FORMAT, AUDIO &amp; COMPATIBILITY</span>
      </div>
    </div>
    <div class="plate-body space-y-3.5">
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Video Encoding</span>
          <select v-model="draft.simple_config.codec" class="field text-base sm:text-xs" @change="emit('dirty')">
            <option value="any">Any (H.264 / H.265)</option>
            <option value="h264">Prefer H.264 (Best compatibility)</option>
            <option value="h265">Prefer H.265 / HEVC (Smaller files)</option>
            <option value="h264_only">H.264 Only (Block HEVC &amp; AV1)</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Audio Language</span>
          <select v-model="draft.simple_config.language" class="field text-base sm:text-xs" @change="emit('dirty')">
            <option value="english_prefer">Prefer English</option>
            <option value="english_only">English Only</option>
            <option value="original">Original Language</option>
            <option value="any">Any Language</option>
          </select>
        </label>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-2.5 cursor-pointer">
          <input v-model="draft.simple_config.prefer_hdr" type="checkbox" class="mt-0.5 accent-[var(--accent)]" @change="emit('dirty')" />
          <div class="min-w-0">
            <div class="text-xs font-semibold text-fg">Prefer HDR</div>
            <div class="text-[11px] text-muted">Boost Dolby Vision + HDR10 hybrid &amp; HDR10+ releases.</div>
          </div>
        </label>

        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-2.5 cursor-pointer">
          <input v-model="draft.simple_config.avoid_incompatible" type="checkbox" class="mt-0.5 accent-[var(--accent)]" @change="emit('dirty')" />
          <div class="min-w-0">
            <div class="text-xs font-semibold text-fg">Avoid Incompatible Video</div>
            <div class="text-[11px] text-muted">Block AV1 &amp; Dolby Vision without HDR10 fallback (prevents green/purple tint).</div>
          </div>
        </label>

        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-2.5 cursor-pointer">
          <input v-model="draft.simple_config.prefer_surround" type="checkbox" class="mt-0.5 accent-[var(--accent)]" @change="emit('dirty')" />
          <div class="min-w-0">
            <div class="text-xs font-semibold text-fg">Prefer Surround / Atmos</div>
            <div class="text-[11px] text-muted">Boost TrueHD Atmos, DTS-HD MA, and DD+ Atmos audio tracks.</div>
          </div>
        </label>

        <label class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-2.5 cursor-pointer">
          <input v-model="draft.simple_config.block_junk" type="checkbox" class="mt-0.5 accent-[var(--accent)]" @change="emit('dirty')" />
          <div class="min-w-0">
            <div class="text-xs font-semibold text-fg">Block Junk Releases</div>
            <div class="text-[11px] text-muted">Reject 3D SBS/HOU, hardcoded subs, BR-DISK folders, and samples.</div>
          </div>
        </label>

        <label
          v-if="draft.media_type === 'anime'"
          class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-2.5 cursor-pointer sm:col-span-2"
        >
          <input v-model="draft.simple_config.prefer_seadex" type="checkbox" class="mt-0.5 accent-[var(--accent)]" @change="emit('dirty')" />
          <div class="min-w-0">
            <div class="text-xs font-semibold text-fg">Boost SeaDex Best Releases</div>
            <div class="text-[11px] text-muted">Award +3000 for SeaDex Best and +1500 for Alt releases when AniList ID is linked.</div>
          </div>
        </label>
      </div>
    </div>
  </div>

  <!-- Step 4: Release Groups & Auto-Updating Community Blocklist -->
  <div class="plate">
    <div class="plate-header">
      <div class="flex items-center gap-2">
        <span class="chip">STEP 4</span>
        <span class="micro-label">RELEASE GROUPS &amp; COMMUNITY BLOCKLIST</span>
      </div>
    </div>
    <div class="plate-body space-y-3.5">
      <BadGroupsFeedCard
        v-model:enabled="draft.simple_config.block_known_bad_groups"
        variant="inline"
        @dirty="emit('dirty')"
        @synced="emit('resimulate')"
        @notify="(msg) => emit('notify', msg)"
        @error="(msg) => emit('error', msg)"
      />

      <!-- Avoid & Prefer Release Group Chips -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div class="space-y-2 rounded-ui border border-border bg-bg p-3">
          <span class="micro-label block">Extra Avoid Groups</span>
          <div class="flex gap-1.5">
            <input
              v-model="avoidGroupInput"
              type="text"
              aria-label="Extra avoid release groups"
              placeholder="e.g. YTS, MeGusta"
              class="field flex-1 font-mono text-base sm:text-xs"
              @keyup.enter.prevent="addGroupChip('avoid_groups')"
            />
            <button type="button" class="btn btn-sm" @click="addGroupChip('avoid_groups')">Add</button>
          </div>
          <div v-if="(draft.simple_config.avoid_groups ?? []).length" class="flex flex-wrap gap-1.5">
            <span v-for="g in draft.simple_config.avoid_groups ?? []" :key="g" class="chip text-err">
              {{ g }}
              <button
                type="button"
                class="ml-1 cursor-pointer"
                :aria-label="`Remove avoid group ${g}`"
                @click="removeGroupChip('avoid_groups', g)"
              >
                <X class="h-3 w-3" />
              </button>
            </span>
          </div>
        </div>

        <div class="space-y-2 rounded-ui border border-border bg-bg p-3">
          <span class="micro-label block">Favorite / Prefer Groups</span>
          <div class="flex gap-1.5">
            <input
              v-model="preferGroupInput"
              type="text"
              aria-label="Favorite or preferred release groups"
              placeholder="e.g. FLUX, NTb, FraMeSToR"
              class="field flex-1 font-mono text-base sm:text-xs"
              @keyup.enter.prevent="addGroupChip('prefer_groups')"
            />
            <button type="button" class="btn btn-sm" @click="addGroupChip('prefer_groups')">Add</button>
          </div>
          <div v-if="(draft.simple_config.prefer_groups ?? []).length" class="flex flex-wrap gap-1.5">
            <span v-for="g in draft.simple_config.prefer_groups ?? []" :key="g" class="chip text-ok">
              {{ g }}
              <button
                type="button"
                class="ml-1 cursor-pointer"
                :aria-label="`Remove preferred group ${g}`"
                @click="removeGroupChip('prefer_groups', g)"
              >
                <X class="h-3 w-3" />
              </button>
            </span>
          </div>
        </div>
      </div>
    </div>
  </div>

  <ConfirmModal
    :open="Boolean(pendingSizePreset)"
    title="Apply Global Size Strategy"
    :message="
      pendingSizePreset
        ? `Apply the '${pendingSizePresetName}' global size strategy? This immediately overwrites file size floors and ceilings across all quality profiles and tiers.`
        : null
    "
    confirm-label="Apply Strategy"
    :busy="applyingSizePreset !== null"
    :error="sizePresetError"
    @close="closeSizePresetModal"
    @confirm="confirmApplySizeStrategy"
  />
</template>

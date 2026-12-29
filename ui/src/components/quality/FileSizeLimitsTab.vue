<script setup lang="ts">
/**
 * Global per-media-type (Movies vs. TV Series) MB/min file size limits tab with preset application and inline/inspector overrides.
 */
import { computed, ref, watch } from 'vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import {
  applyQualitySizePreset,
  updateQualityDefinition,
  type QualityDefinitionResponse,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import { formatSizeFromMbMin, qualityDisplayLabel } from '@/lib/quality';
import {
  catalogSizeStrategies,
  detectActiveSizeStrategy,
  useSimpleCatalog,
} from './editor/presets';
import SizeStrategyHeader from './size-limits/SizeStrategyHeader.vue';
import SizeLiveInspector from './size-limits/SizeLiveInspector.vue';
import {
  CUSTOM_PRESET_OPTION,
  RUNTIME_OPTIONS,
  TIER_META,
  type RuntimeId,
  type SizeStrategyCardOption,
  type TierMeta,
} from './size-limits/tierMeta';

const props = defineProps<{
  definitions: QualityDefinitionResponse[];
}>();

const emit = defineEmits<{
  updated: [definitions: QualityDefinitionResponse[]];
  notify: [message: string];
  error: [message: string];
}>();

function cloneDefs(list: QualityDefinitionResponse[]): QualityDefinitionResponse[] {
  return list.map((d) => ({ ...d }));
}

const { catalog } = useSimpleCatalog();
const sizeStrategies = computed(() => catalogSizeStrategies(catalog.value));
const presetOptions = computed<SizeStrategyCardOption[]>(() => [
  ...sizeStrategies.value,
  CUSTOM_PRESET_OPTION,
]);

const draft = ref<QualityDefinitionResponse[]>(cloneDefs(props.definitions));
const mediaType = ref<'movie' | 'series'>('movie');
const dirtyIds = ref<Set<string>>(new Set());
const saving = ref(false);
const runtimeId = ref<RuntimeId>('movie');
const selectedTierId = ref<string>('Bluray-1080p');
const showMbMin = ref(false);
const showCustomTable = ref(false);

const scopedDraft = computed(() => {
  const matches = draft.value.filter(
    (d) => (d.media_type ?? 'movie') === mediaType.value,
  );
  // Fall back to all rows if legacy mocked definitions omit `media_type`.
  return matches.length > 0 ? matches : draft.value;
});

const activeScope = computed(() => (mediaType.value === 'series' ? 'tv_weekly' : 'movie'));
const activePreset = ref<string>(
  detectActiveSizeStrategy(scopedDraft.value, sizeStrategies.value, activeScope.value),
);

const dirty = computed(() => dirtyIds.value.size > 0);

watch(
  () => props.definitions,
  (val) => {
    draft.value = cloneDefs(val);
    activePreset.value = detectActiveSizeStrategy(
      scopedDraft.value,
      sizeStrategies.value,
      activeScope.value,
    );
    dirtyIds.value = new Set();
  },
  { deep: true },
);

watch(mediaType, (mt) => {
  if (mt === 'series' && runtimeId.value === 'movie') {
    runtimeId.value = 'drama';
  } else if (mt === 'movie' && runtimeId.value !== 'movie') {
    runtimeId.value = 'movie';
  }
  activePreset.value = detectActiveSizeStrategy(
    scopedDraft.value,
    sizeStrategies.value,
    mt === 'series' ? 'tv_weekly' : 'movie',
  );
});

watch(sizeStrategies, (strategies) => {
  if (!dirty.value) {
    activePreset.value = detectActiveSizeStrategy(
      scopedDraft.value,
      strategies,
      activeScope.value,
    );
  }
});

const activeRuntime = computed(
  () => RUNTIME_OPTIONS.find((r) => r.id === runtimeId.value) ?? RUNTIME_OPTIONS[0],
);

const activePresetName = computed(
  () => presetOptions.value.find((p) => p.key === activePreset.value)?.name ?? 'Custom',
);

const mainGroups = computed(() => {
  const groups: { key: TierMeta['group']; items: TierMeta[] }[] = [
    { key: '4K (2160p)', items: [] },
    { key: 'Full HD (1080p)', items: [] },
    { key: 'HD (720p)', items: [] },
  ];
  for (const m of TIER_META) {
    const g = groups.find((x) => x.key === m.group);
    if (g) g.items.push(m);
  }
  return groups;
});

const legacyTiers = computed(() => TIER_META.filter((m) => m.group === 'Legacy / SD'));

function findScopedDef(tierName: string): QualityDefinitionResponse | undefined {
  const lower = tierName.toLowerCase();
  return (
    draft.value.find(
      (d) =>
        (d.media_type ?? 'movie') === mediaType.value &&
        d.quality_name.toLowerCase() === lower,
    ) ?? draft.value.find((d) => d.quality_name.toLowerCase() === lower)
  );
}

function getTierDef(tierName: string): QualityDefinitionResponse {
  const found = findScopedDef(tierName);
  if (found) return found;
  return {
    id: '0',
    media_type: mediaType.value,
    quality_name: tierName,
    title: qualityDisplayLabel(tierName),
    min_mb_per_min: 10,
    max_mb_per_min: 150,
    preferred_mb_per_min: null,
  };
}

const selectedMeta = computed(
  () => TIER_META.find((m) => m.id === selectedTierId.value) ?? TIER_META[5],
);
const selectedDef = computed(() => getTierDef(selectedTierId.value));

function formatMbMin(val: number): string {
  return Number.isInteger(val) ? String(val) : val.toFixed(1);
}

function formatRange(def: QualityDefinitionResponse): string {
  const mins = activeRuntime.value.mins;
  const minStr = formatSizeFromMbMin(def.min_mb_per_min, mins);
  const maxStr = formatSizeFromMbMin(def.max_mb_per_min ?? null, mins);
  if (showMbMin.value) {
    const rawMax =
      def.max_mb_per_min === null || def.max_mb_per_min === undefined
        ? '∞'
        : formatMbMin(def.max_mb_per_min);
    return `${minStr} – ${maxStr} (${formatMbMin(def.min_mb_per_min)}–${rawMax} MB/m)`;
  }
  return `${minStr} – ${maxStr}`;
}

function barStyle(meta: TierMeta): Record<string, string> {
  const lim = getTierDef(meta.id);
  const leftPct = Math.min(94, (lim.min_mb_per_min / meta.scaleMaxMbMin) * 100);
  const rightPct =
    lim.max_mb_per_min === null || lim.max_mb_per_min === undefined
      ? 100
      : Math.min(100, (lim.max_mb_per_min / meta.scaleMaxMbMin) * 100);
  const widthPct = Math.max(4, rightPct - leftPct);
  return {
    left: `${leftPct}%`,
    width: `${widthPct}%`,
  };
}

function markTierDirty(def: QualityDefinitionResponse): void {
  const next = new Set(dirtyIds.value);
  next.add(String(def.id));
  dirtyIds.value = next;
  activePreset.value = 'custom';
}

function clampPreferred(def: QualityDefinitionResponse): void {
  if (def.preferred_mb_per_min === null || def.preferred_mb_per_min === undefined) return;
  let pref = Math.max(def.preferred_mb_per_min, def.min_mb_per_min);
  if (def.max_mb_per_min !== null && def.max_mb_per_min !== undefined) {
    pref = Math.min(pref, def.max_mb_per_min);
  }
  def.preferred_mb_per_min = Math.round(pref * 10) / 10;
}

function updateSelectedMin(val: number): void {
  const def = findScopedDef(selectedTierId.value);
  if (!def) return;
  def.min_mb_per_min = Math.max(0, val);
  if (
    def.max_mb_per_min !== null &&
    def.max_mb_per_min !== undefined &&
    def.max_mb_per_min < def.min_mb_per_min + 5
  ) {
    def.max_mb_per_min = def.min_mb_per_min + 5;
  }
  clampPreferred(def);
  markTierDirty(def);
}

function updateSelectedMax(val: number): void {
  const def = findScopedDef(selectedTierId.value);
  if (!def) return;
  def.max_mb_per_min = Math.max(val, def.min_mb_per_min + 5);
  clampPreferred(def);
  markTierDirty(def);
}

function updateTierExactMin(tierName: string, raw: string): void {
  const parsed = Number(raw);
  if (!Number.isFinite(parsed) || parsed < 0) return;
  const def = findScopedDef(tierName);
  if (!def) return;
  def.min_mb_per_min = Math.round(parsed * 10) / 10;
  if (
    def.max_mb_per_min !== null &&
    def.max_mb_per_min !== undefined &&
    def.max_mb_per_min < def.min_mb_per_min
  ) {
    def.max_mb_per_min = def.min_mb_per_min;
  }
  clampPreferred(def);
  markTierDirty(def);
}

function updateTierExactMax(tierName: string, raw: string): void {
  const trimmed = raw.trim();
  const def = findScopedDef(tierName);
  if (!def) return;
  if (!trimmed) {
    def.max_mb_per_min = null;
    markTierDirty(def);
    return;
  }
  const parsed = Number(trimmed);
  if (!Number.isFinite(parsed) || parsed < 0) return;
  def.max_mb_per_min = Math.max(Math.round(parsed * 10) / 10, def.min_mb_per_min);
  clampPreferred(def);
  markTierDirty(def);
}

function updateTierExactPreferred(tierName: string, raw: string): void {
  const trimmed = raw.trim();
  const def = findScopedDef(tierName);
  if (!def) return;
  if (!trimmed) {
    def.preferred_mb_per_min = null;
    markTierDirty(def);
    return;
  }
  const parsed = Number(trimmed);
  if (!Number.isFinite(parsed) || parsed < 0) return;
  def.preferred_mb_per_min = Math.round(parsed * 10) / 10;
  clampPreferred(def);
  markTierDirty(def);
}

function toggleUnlimited(checked: boolean): void {
  const def = findScopedDef(selectedTierId.value);
  if (!def) return;
  def.max_mb_per_min = checked
    ? null
    : Math.max(Math.round(selectedMeta.value.scaleMaxMbMin * 0.75), def.min_mb_per_min + 5);
  clampPreferred(def);
  markTierDirty(def);
}

function discardCustomChanges(): void {
  draft.value = cloneDefs(props.definitions);
  dirtyIds.value = new Set();
  activePreset.value = detectActiveSizeStrategy(scopedDraft.value, sizeStrategies.value);
}

const pendingPresetKey = ref<string | null>(null);
const presetError = ref<string | null>(null);

const pendingPresetName = computed(() => {
  if (!pendingPresetKey.value) return '';
  return (
    presetOptions.value.find((p) => p.key === pendingPresetKey.value)?.name ??
    pendingPresetKey.value
  );
});

const pendingPresetMessage = computed(() => {
  if (!pendingPresetKey.value) return null;
  const discardNote = dirty.value ? ' and discard your unsaved custom size edits' : '';
  return `Apply the "${pendingPresetName.value}" size preset? This immediately overwrites the global file size floors and ceilings across all quality tiers${discardNote}.`;
});

function selectStrategy(presetKey: string): void {
  if (presetKey === 'custom') {
    activePreset.value = 'custom';
    showMbMin.value = true;
    showCustomTable.value = true;
    return;
  }
  presetError.value = null;
  pendingPresetKey.value = presetKey;
}

function closePresetModal(): void {
  if (saving.value) return;
  pendingPresetKey.value = null;
  presetError.value = null;
}

async function confirmApplyPreset(): Promise<void> {
  if (!pendingPresetKey.value || saving.value) return;
  const presetKey = pendingPresetKey.value;
  saving.value = true;
  presetError.value = null;
  try {
    const res = await applyQualitySizePreset({ preset: presetKey, media_type: mediaType.value });
    // Merge returned rows for the active media type so the other media type's rows are preserved.
    const byId = new Map<string, QualityDefinitionResponse>();
    for (const d of draft.value) byId.set(String(d.id), d);
    for (const d of res) byId.set(String(d.id), { ...d });
    const merged = Array.from(byId.values());
    draft.value = cloneDefs(merged);
    dirtyIds.value = new Set();
    activePreset.value = detectActiveSizeStrategy(scopedDraft.value, sizeStrategies.value);
    pendingPresetKey.value = null;
    emit('updated', merged);
    const displayName = presetOptions.value.find((p) => p.key === presetKey)?.name ?? presetKey;
    const scopeLabel = mediaType.value === 'series' ? 'TV Series' : 'Movies';
    emit('notify', `Applied "${displayName}" size preset to ${scopeLabel}.`);
  } catch (err) {
    presetError.value =
      err instanceof ApiClientError ? err.message : 'Failed to apply size preset.';
  } finally {
    saving.value = false;
  }
}

async function saveLimits(): Promise<void> {
  if (saving.value || !dirtyIds.value.size) return;
  saving.value = true;
  const savedIds = new Set<string>();
  const updatedMap = new Map<string, QualityDefinitionResponse>();
  try {
    const toUpdate = draft.value.filter((d) => dirtyIds.value.has(String(d.id)));
    for (const def of toUpdate) {
      const updated = await updateQualityDefinition(String(def.id), {
        title: def.title,
        min_mb_per_min: def.min_mb_per_min,
        max_mb_per_min: def.max_mb_per_min ?? null,
        preferred_mb_per_min: def.preferred_mb_per_min ?? null,
      });
      const id = String(updated.id);
      updatedMap.set(id, updated);
      savedIds.add(id);
    }
    const merged = draft.value.map((d) => updatedMap.get(String(d.id)) ?? d);
    draft.value = cloneDefs(merged);
    dirtyIds.value = new Set();
    emit('updated', merged);
    emit('notify', `Saved custom size limits for ${toUpdate.length} quality tier(s).`);
  } catch (err) {
    if (savedIds.size > 0) {
      const merged = draft.value.map((d) => updatedMap.get(String(d.id)) ?? d);
      draft.value = cloneDefs(merged);
      const nextDirty = new Set(dirtyIds.value);
      for (const id of savedIds) nextDirty.delete(id);
      dirtyIds.value = nextDirty;
      emit('updated', merged);
    }
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to save custom size limits.');
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <div class="space-y-5">
    <SizeStrategyHeader
      v-model:show-mb-min="showMbMin"
      v-model:show-custom-table="showCustomTable"
      v-model:runtime-id="runtimeId"
      v-model:media-type="mediaType"
      :draft="scopedDraft"
      :preset-options="presetOptions"
      :active-preset="activePreset"
      :active-preset-name="activePresetName"
      :active-runtime="activeRuntime"
      :dirty="dirty"
      :saving="saving"
      @select-strategy="selectStrategy"
      @update-min="updateTierExactMin"
      @update-max="updateTierExactMax"
      @update-preferred="updateTierExactPreferred"
      @discard="discardCustomChanges"
      @save="saveLimits"
    />

    <!-- Main 2-Column Workspace -->
    <div class="grid gap-5 lg:grid-cols-12 items-start">
      <!-- Left: Grouped Visual Range Bars -->
      <div class="lg:col-span-7 space-y-4">
        <div v-for="group in mainGroups" :key="group.key" class="plate">
          <div class="plate-header">
            <span class="micro-label">{{ group.key }}</span>
          </div>
          <div class="plate-body space-y-2">
            <button
              v-for="meta in group.items"
              :key="meta.id"
              type="button"
              class="w-full text-left rounded-ui border p-3 transition-colors cursor-pointer"
              :class="
                selectedTierId === meta.id
                  ? 'border-accent bg-accent/10 ring-1 ring-accent/40'
                  : 'border-border bg-bg hover:border-border-strong'
              "
              @click="selectedTierId = meta.id"
            >
              <div class="flex flex-wrap items-center justify-between gap-2 mb-2">
                <div class="flex items-center gap-2">
                  <span class="text-xs font-semibold text-fg">{{ qualityDisplayLabel(meta.id) }}</span>
                  <span v-if="selectedTierId === meta.id" class="chip text-accent text-[10px]">INSPECTING</span>
                </div>
                <span class="text-xs font-mono tabular-nums text-fg">{{ formatRange(getTierDef(meta.id)) }}</span>
              </div>
              <div class="relative h-2 rounded-full bg-obi overflow-hidden">
                <div
                  class="absolute top-0 bottom-0 rounded-full bg-ok/65 border-x-2 border-ok"
                  :style="barStyle(meta)"
                />
              </div>
            </button>
          </div>
        </div>

        <!-- Collapsed Legacy / SD Tiers -->
        <details class="rounded-ui border border-border bg-card p-3.5">
          <summary class="text-xs font-semibold text-muted cursor-pointer select-none">
            Legacy, SD &amp; Pre-Retail Formats (HDTV / DVD / TS / CAM)
          </summary>
          <div class="mt-3 space-y-2">
            <button
              v-for="meta in legacyTiers"
              :key="meta.id"
              type="button"
              class="w-full text-left rounded-ui border p-2.5 flex items-center justify-between text-xs cursor-pointer transition-colors"
              :class="
                selectedTierId === meta.id
                  ? 'border-accent bg-accent/10'
                  : 'border-border bg-bg hover:border-border-strong'
              "
              @click="selectedTierId = meta.id"
            >
              <span class="font-medium text-fg">{{ qualityDisplayLabel(meta.id) }}</span>
              <span class="font-mono text-muted">{{ formatRange(getTierDef(meta.id)) }}</span>
            </button>
          </div>
        </details>
      </div>

      <SizeLiveInspector
        :selected-tier-id="selectedTierId"
        :selected-meta="selectedMeta"
        :selected-def="selectedDef"
        :active-runtime="activeRuntime"
        :show-mb-min="showMbMin"
        :dirty="dirty"
        :saving="saving"
        @update-slider-min="updateSelectedMin"
        @update-slider-max="updateSelectedMax"
        @update-exact-min="(raw) => updateTierExactMin(selectedTierId, raw)"
        @update-exact-max="(raw) => updateTierExactMax(selectedTierId, raw)"
        @update-exact-preferred="(raw) => updateTierExactPreferred(selectedTierId, raw)"
        @toggle-unlimited="toggleUnlimited"
        @discard="discardCustomChanges"
        @save="saveLimits"
      />
    </div>

    <ConfirmModal
      :open="Boolean(pendingPresetKey)"
      title="Apply Global Size Preset"
      :message="pendingPresetMessage"
      confirm-label="Apply Preset"
      :busy="saving"
      :error="presetError"
      @close="closePresetModal"
      @confirm="confirmApplyPreset"
    />
  </div>
</template>

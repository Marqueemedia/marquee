<script setup lang="ts">
/**
 * Advanced quality profile editor for tier ordering, quality groups, per-tier min/max/preferred size limits, language gating, and custom format scores.
 */
import { AlertTriangle, ArrowDown, ArrowUp, ChevronDown, ChevronRight, Plus, Search } from 'lucide-vue-next';
import { computed, reactive, ref, watch } from 'vue';
import {
  createCustomFormat,
  updateCustomFormat,
  type CustomFormatResponse,
  type QualityDefinitionResponse,
  type QualityTierConfig,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import {
  CATEGORY_LABELS,
  CATEGORY_ORDER,
  CONDITION_TYPE_OPTIONS,
  STANCES,
  conditionPatternPlaceholder,
  formatSizeFromMbMin,
  qualityDisplayLabel,
  scoreToStance,
  type StanceOption,
} from '@/lib/quality';
import type { DraftState } from './presets';

const props = defineProps<{
  draft: DraftState;
  formats: CustomFormatResponse[];
  definitions: QualityDefinitionResponse[];
  showRawScores: boolean;
}>();

const emit = defineEmits<{
  dirty: [];
  reload: [];
  notify: [message: string];
  error: [message: string];
}>();

const editingLimitsTier = ref<string | null>(null);
const togglingFormatId = ref<string | null>(null);
const creatingFormat = ref(false);
const showNewFormat = ref(false);
const newFormat = reactive({
  name: '',
  condition_type: 'release_title',
  pattern: '',
  negate: false,
  include_when_renaming: false,
});

const formatSearch = ref('');
const formatFilter = ref<'active' | 'preferred' | 'blocked' | 'all'>('active');
const expandedCategories = ref<Record<string, boolean>>({});

const isTvProfile = computed(
  () => props.draft.media_type === 'series' || props.draft.media_type === 'anime',
);

function resetExpandedGroupsForCount(activeCount: number): void {
  const defaultOpen = activeCount <= 15;
  const next: Record<string, boolean> = {};
  for (const cat of CATEGORY_ORDER) {
    next[cat] = defaultOpen;
  }
  expandedCategories.value = next;
}

watch(
  () => props.draft.id,
  () => {
    formatSearch.value = '';
    editingLimitsTier.value = null;
    const activeCount = Object.values(props.draft.format_scores ?? {}).filter((s) => s !== 0).length;
    formatFilter.value = activeCount > 0 ? 'active' : 'all';
    resetExpandedGroupsForCount(activeCount);
  },
  { immediate: true },
);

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

function getFormatScore(cfId: string): number {
  return props.draft.format_scores[cfId] ?? 0;
}

function setFormatScore(cfId: string, score: number): void {
  if (!Number.isFinite(score) || score === 0) {
    delete props.draft.format_scores[cfId];
  } else {
    props.draft.format_scores[cfId] = Math.round(score);
  }
  emit('dirty');
}

function applyStance(cfId: string, st: StanceOption): void {
  const current = getFormatScore(cfId);
  // No-op when clicking the already-active stance so precision TRaSH scores aren't overwritten.
  if (scoreToStance(current) === st.key) return;
  setFormatScore(cfId, st.score);
}

function formatCompileWarningsTooltip(cf: CustomFormatResponse): string {
  return (cf.compile_warnings ?? [])
    .map((w) => `${w.pattern}: ${w.error}`)
    .join('\n');
}

const activeFormatCount = computed(() =>
  props.formats.filter((f) => getFormatScore(String(f.id)) !== 0).length,
);
const preferredFormatCount = computed(() =>
  props.formats.filter((f) => getFormatScore(String(f.id)) > 0).length,
);
const blockedFormatCount = computed(() =>
  props.formats.filter((f) => getFormatScore(String(f.id)) < 0).length,
);

const groupedFormats = computed(() => {
  const q = formatSearch.value.trim().toLowerCase();
  const buckets = new Map<string, CustomFormatResponse[]>();
  for (const cf of props.formats) {
    const score = getFormatScore(String(cf.id));
    if (formatFilter.value === 'active' && score === 0) continue;
    if (formatFilter.value === 'preferred' && score <= 0) continue;
    if (formatFilter.value === 'blocked' && score >= 0) continue;
    if (
      q &&
      !cf.name.toLowerCase().includes(q) &&
      !(cf.description?.toLowerCase().includes(q) ?? false) &&
      !cf.category.toLowerCase().includes(q)
    ) {
      continue;
    }
    const cat = cf.category || 'other';
    const arr = buckets.get(cat) ?? [];
    arr.push(cf);
    buckets.set(cat, arr);
  }

  const orderedKeys = [
    ...CATEGORY_ORDER.filter((k) => buckets.has(k)),
    ...Array.from(buckets.keys())
      .filter((k) => !(CATEGORY_ORDER as readonly string[]).includes(k))
      .sort(),
  ];

  return orderedKeys.map((key) => {
    const items = (buckets.get(key) ?? []).sort((a, b) => {
      const sa = getFormatScore(String(a.id));
      const sb = getFormatScore(String(b.id));
      const absDiff = Math.abs(sb) - Math.abs(sa);
      if (absDiff !== 0) return absDiff;
      if (sb !== sa) return sb - sa;
      return a.name.localeCompare(b.name);
    });
    return {
      key,
      label: CATEGORY_LABELS[key] ?? key,
      items,
      preferredCount: items.filter((f) => getFormatScore(String(f.id)) > 0).length,
      blockedCount: items.filter((f) => getFormatScore(String(f.id)) < 0).length,
    };
  });
});

function isCategoryOpen(cat: string): boolean {
  if (formatSearch.value.trim().length > 0) return true;
  if (cat in expandedCategories.value) return expandedCategories.value[cat];
  return groupedFormats.value.length <= 4;
}

function toggleCategory(cat: string): void {
  expandedCategories.value = {
    ...expandedCategories.value,
    [cat]: !isCategoryOpen(cat),
  };
}

const allGroupsExpanded = computed(
  () => groupedFormats.value.length > 0 && groupedFormats.value.every((g) => isCategoryOpen(g.key)),
);

function toggleAllGroups(): void {
  const nextState = !allGroupsExpanded.value;
  const next: Record<string, boolean> = { ...expandedCategories.value };
  for (const g of groupedFormats.value) next[g.key] = nextState;
  expandedCategories.value = next;
}

async function createInlineFormat(): Promise<void> {
  if (!newFormat.name.trim() || !newFormat.pattern.trim()) return;
  creatingFormat.value = true;
  try {
    await createCustomFormat({
      name: newFormat.name.trim(),
      description: null,
      include_when_renaming: newFormat.include_when_renaming,
      conditions: [
        {
          name: newFormat.name.trim(),
          condition_type: newFormat.condition_type,
          pattern: newFormat.pattern.trim(),
          negate: newFormat.negate,
          required: true,
        },
      ],
    });
    newFormat.name = '';
    newFormat.pattern = '';
    newFormat.negate = false;
    newFormat.include_when_renaming = false;
    showNewFormat.value = false;
    emit('notify', 'Created custom format.');
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to create custom format.');
  } finally {
    creatingFormat.value = false;
  }
}

async function toggleFormatIncludeWhenRenaming(cf: CustomFormatResponse): Promise<void> {
  togglingFormatId.value = String(cf.id);
  try {
    const next = !cf.include_when_renaming;
    await updateCustomFormat(String(cf.id), {
      name: cf.name,
      description: cf.description ?? null,
      include_when_renaming: next,
      conditions: cf.conditions,
    });
    emit('notify', `${next ? 'Enabled' : 'Disabled'} rename tag for "${cf.name}".`);
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to update custom format.');
  } finally {
    togglingFormatId.value = null;
  }
}
</script>

<template>
  <!-- Step 1: Allowed Qualities, Limits & Quality Groups -->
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

        <!-- Expandable Per-Tier Limits & Quality Group Drawer -->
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

  <!-- Step 2: Preferences & Custom Format Rules -->
  <div class="plate">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex items-center gap-2">
        <span class="chip">STEP 2</span>
        <span class="micro-label">PREFERENCES &amp; CUSTOM FORMAT RULES</span>
      </div>
      <button
        v-if="showRawScores"
        type="button"
        class="btn btn-sm"
        @click="showNewFormat = !showNewFormat"
      >
        <Plus class="h-3.5 w-3.5" />
        <span>New Regex Format</span>
      </button>
    </div>

    <div class="plate-body space-y-3.5">
      <!-- Raw Score Thresholds (visible in Raw Scores mode) -->
      <div
        v-if="showRawScores"
        class="grid grid-cols-1 sm:grid-cols-3 gap-3 rounded-ui border border-border bg-obi/40 p-3"
      >
        <label class="block space-y-1">
          <span class="micro-label">Min Score to Grab</span>
          <input
            v-model.number="draft.min_format_score"
            type="number"
            class="field font-mono text-base sm:text-xs"
            @input="emit('dirty')"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Upgrade Until Score</span>
          <input
            v-model.number="draft.cutoff_format_score"
            type="number"
            class="field font-mono text-base sm:text-xs"
            @input="emit('dirty')"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Min Upgrade Increment</span>
          <input
            v-model.number="draft.min_upgrade_increment"
            type="number"
            min="1"
            class="field font-mono text-base sm:text-xs"
            @input="emit('dirty')"
          />
        </label>
      </div>

      <!-- Optional Inline Regex Format Creator -->
      <div
        v-if="showRawScores && showNewFormat"
        class="rounded-ui border border-accent/40 bg-obi/40 p-3 space-y-2.5"
      >
        <div class="micro-label">QUICK CREATE CUSTOM FORMAT</div>
        <div class="grid gap-2 sm:grid-cols-2">
          <input v-model="newFormat.name" type="text" placeholder="Format name" class="field text-base sm:text-xs" />
          <select v-model="newFormat.condition_type" class="field text-base sm:text-xs">
            <option
              v-for="opt in CONDITION_TYPE_OPTIONS"
              :key="opt.value"
              :value="opt.value"
            >
              {{ opt.label }}
            </option>
          </select>
        </div>
        <input
          v-model="newFormat.pattern"
          type="text"
          :placeholder="conditionPatternPlaceholder(newFormat.condition_type)"
          class="field font-mono text-base sm:text-xs"
        />
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex flex-wrap items-center gap-3 text-xs text-muted">
            <label class="inline-flex items-center gap-1.5 cursor-pointer">
              <input v-model="newFormat.negate" type="checkbox" class="accent-[var(--accent)]" />
              <span>Negate</span>
            </label>
            <label class="inline-flex items-center gap-1.5 cursor-pointer">
              <input v-model="newFormat.include_when_renaming" type="checkbox" class="accent-[var(--accent)]" />
              <span>Include when renaming</span>
            </label>
          </div>
          <button type="button" class="btn btn-sm btn-primary" :disabled="creatingFormat" @click="createInlineFormat">
            Add Format
          </button>
        </div>
      </div>

      <!-- Search, Expand/Collapse All & Filter Pills -->
      <div class="space-y-2">
        <div class="flex flex-col sm:flex-row gap-2">
          <div class="relative flex-1">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted" />
            <input
              v-model="formatSearch"
              type="text"
              placeholder="Search custom formats…"
              class="field pl-8 text-base sm:text-xs"
            />
          </div>
          <button
            v-if="groupedFormats.length > 0 && !formatSearch.trim()"
            type="button"
            class="btn btn-sm shrink-0"
            @click="toggleAllGroups"
          >
            {{ allGroupsExpanded ? 'Collapse All' : 'Expand All' }}
          </button>
        </div>

        <div class="flex flex-wrap items-center gap-1.5">
          <button
            v-for="pill in ([
              { key: 'active', label: `Active (${activeFormatCount})` },
              { key: 'preferred', label: `Preferred (${preferredFormatCount})` },
              { key: 'blocked', label: `Blocked (${blockedFormatCount})` },
              { key: 'all', label: `All (${formats.length})` },
            ] as const)"
            :key="pill.key"
            type="button"
            class="px-2.5 py-1 rounded-ui border text-xs font-medium cursor-pointer transition-colors"
            :class="formatFilter === pill.key ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-bg text-muted hover:text-fg'"
            @click="formatFilter = pill.key"
          >
            {{ pill.label }}
          </button>
        </div>
      </div>

      <div
        v-if="groupedFormats.length === 0"
        class="rounded-ui border border-dashed border-border p-5 text-center text-xs text-muted"
      >
        No custom formats match this filter. Switch to <strong>All</strong> or import from TRaSH / Profilarr.
      </div>

      <!-- Collapsible Category Accordions -->
      <div v-else class="space-y-2">
        <div
          v-for="group in groupedFormats"
          :key="group.key"
          class="rounded-ui border border-border overflow-hidden"
        >
          <button
            type="button"
            class="flex w-full items-center justify-between gap-2 bg-obi px-3 py-2 text-left text-xs font-semibold text-fg cursor-pointer"
            @click="toggleCategory(group.key)"
          >
            <div class="flex items-center gap-2 min-w-0">
              <ChevronDown v-if="isCategoryOpen(group.key)" class="h-4 w-4 shrink-0 text-muted" />
              <ChevronRight v-else class="h-4 w-4 shrink-0 text-muted" />
              <span class="uppercase tracking-wider truncate">{{ group.label }}</span>
              <span class="chip font-mono text-[10px]">{{ group.items.length }}</span>
            </div>
            <div class="flex items-center gap-1.5 text-[11px] shrink-0">
              <span v-if="group.preferredCount > 0" class="text-ok font-medium">
                {{ group.preferredCount }} preferred
              </span>
              <span v-if="group.preferredCount > 0 && group.blockedCount > 0" class="text-muted">·</span>
              <span v-if="group.blockedCount > 0" class="text-err font-medium">
                {{ group.blockedCount }} blocked
              </span>
            </div>
          </button>

          <div v-if="isCategoryOpen(group.key)" class="divide-y divide-border bg-bg">
            <div
              v-for="cf in group.items"
              :key="String(cf.id)"
              class="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-2 px-3 py-2 text-xs"
            >
              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="font-medium text-fg">{{ cf.name }}</span>
                  <span v-if="cf.include_when_renaming" class="chip text-[10px]">RENAME TAG</span>
                  <span
                    v-if="cf.compile_warnings?.length"
                    class="chip text-warn text-[10px]"
                    :title="formatCompileWarningsTooltip(cf)"
                  >
                    <AlertTriangle class="h-3 w-3" />
                    {{ cf.compile_warnings.length }} warning{{ cf.compile_warnings.length === 1 ? '' : 's' }}
                  </span>
                </div>
                <div v-if="cf.description && !showRawScores" class="text-[11px] text-muted truncate">
                  {{ cf.description }}
                </div>
                <div v-if="showRawScores" class="flex flex-wrap items-center gap-3 text-[11px] font-mono text-muted mt-0.5">
                  <span>{{ cf.source }} · {{ cf.conditions.length }} cond</span>
                  <label class="inline-flex items-center gap-1 font-sans cursor-pointer">
                    <input
                      type="checkbox"
                      class="accent-[var(--accent)]"
                      :checked="cf.include_when_renaming"
                      :disabled="togglingFormatId === String(cf.id)"
                      @change="toggleFormatIncludeWhenRenaming(cf)"
                    />
                    <span>Include when renaming</span>
                  </label>
                </div>
              </div>

              <div class="flex flex-wrap items-center gap-1 shrink-0">
                <template v-if="showRawScores">
                  <input
                    type="number"
                    :value="getFormatScore(String(cf.id))"
                    class="field w-24 font-mono text-right text-base sm:text-xs"
                    aria-label="Custom format score"
                    @change="setFormatScore(String(cf.id), Number(($event.target as HTMLInputElement).value))"
                  />
                </template>
                <template v-else>
                  <button
                    v-for="st in STANCES"
                    :key="st.key"
                    type="button"
                    class="px-2 py-1 rounded-ui border text-[11px] transition-colors cursor-pointer"
                    :class="
                      scoreToStance(getFormatScore(String(cf.id))) === st.key
                        ? st.key === 'never'
                          ? 'border-err bg-err-soft text-err font-semibold'
                          : st.key === 'avoid'
                            ? 'border-warn bg-warn-soft text-warn font-semibold'
                            : st.key === 'top'
                              ? 'border-ok bg-ok-soft text-ok font-semibold'
                              : st.key === 'prefer'
                                ? 'border-accent bg-accent/15 text-accent font-semibold'
                                : 'border-border-strong bg-card text-fg font-semibold'
                        : 'border-border text-muted hover:text-fg'
                    "
                    @click="applyStance(String(cf.id), st)"
                  >
                    {{ st.label }}
                  </button>
                </template>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

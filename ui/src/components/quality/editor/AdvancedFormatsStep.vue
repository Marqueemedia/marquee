<script setup lang="ts">
/**
 * Step 2 of `AdvancedModeEditor`: Raw score thresholds, inline custom format quick-create,
 * search/filter pills, collapsible category accordions, and stance/score editing.
 */
import { AlertTriangle, ChevronDown, ChevronRight, Plus, Search } from 'lucide-vue-next';
import { computed, reactive, ref, watch } from 'vue';
import {
  createCustomFormat,
  updateCustomFormat,
  type CustomFormatResponse,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import {
  CATEGORY_LABELS,
  CATEGORY_ORDER,
  CONDITION_TYPE_OPTIONS,
  STANCES,
  conditionPatternPlaceholder,
  scoreToStance,
  type StanceOption,
} from '@/lib/quality';
import type { DraftState } from './presets';

const props = defineProps<{
  draft: DraftState;
  formats: CustomFormatResponse[];
  showRawScores: boolean;
}>();

const emit = defineEmits<{
  dirty: [];
  reload: [];
  notify: [message: string];
  error: [message: string];
}>();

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
    const activeCount = Object.values(props.draft.format_scores ?? {}).filter((s) => s !== 0).length;
    formatFilter.value = activeCount > 0 ? 'active' : 'all';
    resetExpandedGroupsForCount(activeCount);
  },
  { immediate: true },
);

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

      <div
        v-if="showRawScores && showNewFormat"
        class="rounded-ui border border-accent/40 bg-obi/40 p-3 space-y-2.5"
      >
        <div class="micro-label">QUICK CREATE CUSTOM FORMAT</div>
        <div class="grid gap-2 sm:grid-cols-2">
          <input
            v-model="newFormat.name"
            type="text"
            aria-label="Custom format name"
            placeholder="Format name"
            class="field text-base sm:text-xs"
          />
          <select
            v-model="newFormat.condition_type"
            aria-label="Condition type"
            class="field text-base sm:text-xs"
          >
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
          aria-label="Condition pattern"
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

      <div class="space-y-2">
        <div class="flex flex-col sm:flex-row gap-2">
          <div class="relative flex-1">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted" />
            <input
              v-model="formatSearch"
              type="text"
              aria-label="Search custom formats"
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
                    :aria-label="`Score for ${cf.name}`"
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

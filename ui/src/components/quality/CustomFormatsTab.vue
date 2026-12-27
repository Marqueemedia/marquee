<script setup lang="ts">
/**
 * Custom Formats list and multi-condition editor modal for `QualitySettingsView`.
 *
 * Manages search/category filtering, expandable compile warnings, and validated CRUD
 * creation/editing of custom formats (requiring at least one non-empty condition).
 */
import { computed, reactive, ref } from 'vue';
import { AlertTriangle, Pencil, Plus, Search, Trash2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createCustomFormat,
  updateCustomFormat,
  type CustomFormatResponse,
  type FormatCondition,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import {
  CATEGORY_LABELS,
  CONDITION_TYPE_OPTIONS,
  conditionPatternPlaceholder,
} from '@/lib/quality';

const props = defineProps<{
  formats: CustomFormatResponse[];
}>();

const emit = defineEmits<{
  reload: [];
  notify: [message: string];
  deleteFormat: [format: CustomFormatResponse];
}>();

const cfSearch = ref('');
const cfCategoryFilter = ref('all');
const expandedWarningIds = ref<Record<string, boolean>>({});

const cfModalOpen = ref(false);
const cfEditId = ref<string | null>(null);
const savingCf = ref(false);
const cfModalError = ref('');
const cfForm = reactive({
  name: '',
  description: '',
  include_when_renaming: false,
  conditions: [] as FormatCondition[],
});

const cfCategories = computed(() => {
  const set = new Set<string>();
  for (const cf of props.formats) set.add(cf.category || 'other');
  return Array.from(set).sort();
});

const filteredFormats = computed(() => {
  const q = cfSearch.value.trim().toLowerCase();
  return props.formats.filter((cf) => {
    const cat = cf.category || 'other';
    if (cfCategoryFilter.value !== 'all' && cat !== cfCategoryFilter.value) return false;
    if (!q) return true;
    return (
      cf.name.toLowerCase().includes(q) ||
      (cf.description?.toLowerCase().includes(q) ?? false) ||
      cat.toLowerCase().includes(q)
    );
  });
});

function toggleCfWarnings(id: string): void {
  expandedWarningIds.value = {
    ...expandedWarningIds.value,
    [id]: !expandedWarningIds.value[id],
  };
}

function newBlankCondition(): FormatCondition {
  return {
    name: '',
    condition_type: 'release_title',
    pattern: '',
    negate: false,
    required: true,
  };
}

function onConditionTypeChange(cond: FormatCondition): void {
  if (cond.condition_type === 'release_type' && !['single_episode', 'multi_episode', 'season_pack'].includes(cond.pattern)) {
    cond.pattern = 'single_episode';
  }
}

function openCreateCf(): void {
  cfEditId.value = null;
  cfModalError.value = '';
  cfForm.name = '';
  cfForm.description = '';
  cfForm.include_when_renaming = false;
  cfForm.conditions = [newBlankCondition()];
  cfModalOpen.value = true;
}

function openEditCf(cf: CustomFormatResponse): void {
  cfEditId.value = String(cf.id);
  cfModalError.value = '';
  cfForm.name = cf.name;
  cfForm.description = cf.description ?? '';
  cfForm.include_when_renaming = cf.include_when_renaming;
  cfForm.conditions = cf.conditions.length
    ? cf.conditions.map((c) => ({ ...c }))
    : [newBlankCondition()];
  cfModalOpen.value = true;
}

function addConditionRow(): void {
  cfForm.conditions.push(newBlankCondition());
}

function removeConditionRow(idx: number): void {
  cfForm.conditions.splice(idx, 1);
}

async function saveCf(): Promise<void> {
  if (!cfForm.name.trim()) {
    cfModalError.value = 'Custom format name is required.';
    return;
  }
  const cleanedConditions = cfForm.conditions
    .filter((c) => c.pattern.trim().length > 0)
    .map((c, idx) => ({
      name: c.name.trim() || `${cfForm.name.trim()} #${idx + 1}`,
      condition_type: c.condition_type,
      pattern: c.pattern.trim(),
      negate: Boolean(c.negate),
      required: c.required ?? true,
    }));

  if (cleanedConditions.length === 0) {
    cfModalError.value = 'Add at least one condition with a non-empty pattern.';
    return;
  }

  savingCf.value = true;
  cfModalError.value = '';

  const body = {
    name: cfForm.name.trim(),
    description: cfForm.description.trim() || null,
    include_when_renaming: cfForm.include_when_renaming,
    conditions: cleanedConditions,
  };
  try {
    if (cfEditId.value) await updateCustomFormat(cfEditId.value, body);
    else await createCustomFormat(body);
    cfModalOpen.value = false;
    emit('notify', `Saved custom format "${body.name}".`);
    emit('reload');
  } catch (err) {
    cfModalError.value = err instanceof ApiClientError ? err.message : 'Failed to save custom format.';
  } finally {
    savingCf.value = false;
  }
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-2 min-w-0 flex-1">
        <div class="relative w-full sm:w-64">
          <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted" />
          <input
            v-model="cfSearch"
            type="text"
            aria-label="Search custom formats"
            placeholder="Search custom formats…"
            class="field pl-8 text-base sm:text-xs"
          />
        </div>
        <select
          v-model="cfCategoryFilter"
          aria-label="Filter custom formats by category"
          class="field w-auto max-w-full text-base sm:text-xs"
        >
          <option value="all">All Categories ({{ formats.length }})</option>
          <option v-for="cat in cfCategories" :key="cat" :value="cat">
            {{ CATEGORY_LABELS[cat] ?? cat }}
          </option>
        </select>
      </div>
      <button type="button" class="btn btn-primary btn-sm shrink-0" @click="openCreateCf">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Custom Format</span>
      </button>
    </div>

    <div v-if="!filteredFormats.length" class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted">
      No custom formats match this filter. Create one or import from TRaSH Guides / Profilarr.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="cf in filteredFormats"
        :key="String(cf.id)"
        class="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 text-xs"
      >
        <div class="min-w-0 flex-1 space-y-0.5">
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="font-semibold text-fg">{{ cf.name }}</span>
            <span class="chip">{{ CATEGORY_LABELS[cf.category] ?? cf.category }}</span>
            <span class="chip uppercase">{{ cf.source }}</span>
            <span class="chip font-mono text-[10px]">{{ cf.conditions.length }} cond</span>
            <span v-if="cf.include_when_renaming" class="chip text-accent text-[10px]">RENAME TAG</span>
            <button
              v-if="cf.compile_warnings?.length"
              type="button"
              class="chip text-warn text-[10px] cursor-pointer hover:border-warn"
              :aria-expanded="Boolean(expandedWarningIds[String(cf.id)])"
              @click="toggleCfWarnings(String(cf.id))"
            >
              <AlertTriangle class="h-3 w-3" />
              {{ cf.compile_warnings.length }} warning{{ cf.compile_warnings.length === 1 ? '' : 's' }}
            </button>
          </div>
          <div v-if="cf.description" class="text-[11px] text-muted truncate">{{ cf.description }}</div>
          <ul
            v-if="cf.compile_warnings?.length && expandedWarningIds[String(cf.id)]"
            class="mt-1.5 space-y-1 rounded-ui border border-warn/40 bg-warn-soft p-2 font-mono text-[11px] text-warn"
          >
            <li v-for="(w, wi) in cf.compile_warnings" :key="wi" class="break-words">
              <strong>{{ w.source }}</strong> ({{ w.pattern }}): {{ w.error }}
            </li>
          </ul>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="btn btn-sm"
            :aria-label="`Edit custom format ${cf.name}`"
            @click="openEditCf(cf)"
          >
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            class="btn btn-sm btn-danger"
            :aria-label="`Delete custom format ${cf.name}`"
            @click="emit('deleteFormat', cf)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <ArchitecturalModal
      :open="cfModalOpen"
      :title="cfEditId ? 'Edit Custom Format' : 'Add Custom Format'"
      size="lg"
      :busy="savingCf"
      @close="cfModalOpen = false"
    >
      <form id="custom-format-form" class="space-y-3.5" @submit.prevent="saveCf">
        <p v-if="cfModalError" class="alert alert-err text-xs" role="alert">{{ cfModalError }}</p>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Name</span>
            <input v-model="cfForm.name" type="text" class="field text-base sm:text-sm" required />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Description</span>
            <input v-model="cfForm.description" type="text" class="field text-base sm:text-sm" />
          </label>
        </div>

        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="cfForm.include_when_renaming" type="checkbox" class="accent-[var(--accent)]" />
          <span>Include Custom Format when renaming files</span>
        </label>

        <div class="space-y-2 pt-1 border-t border-border">
          <div class="flex items-center justify-between">
            <span class="micro-label">CONDITIONS ({{ cfForm.conditions.length }})</span>
            <button type="button" class="btn btn-sm" @click="addConditionRow">
              <Plus class="h-3.5 w-3.5" />
              <span>Add Condition</span>
            </button>
          </div>

          <div v-if="!cfForm.conditions.length" class="text-xs text-muted py-3 text-center border border-dashed border-border rounded-ui">
            No conditions yet. Add at least one condition for this Custom Format to match releases.
          </div>

          <div
            v-for="(cond, idx) in cfForm.conditions"
            :key="idx"
            class="rounded-ui border border-border bg-bg p-3 space-y-2"
          >
            <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
              <label class="block space-y-1">
                <span class="micro-label">Label</span>
                <input
                  v-model="cond.name"
                  type="text"
                  placeholder="Condition name"
                  class="field text-base sm:text-xs"
                />
              </label>
              <label class="block space-y-1">
                <span class="micro-label">Type</span>
                <select
                  v-model="cond.condition_type"
                  class="field text-base sm:text-xs"
                  @change="onConditionTypeChange(cond)"
                >
                  <option
                    v-for="opt in CONDITION_TYPE_OPTIONS"
                    :key="opt.value"
                    :value="opt.value"
                  >
                    {{ opt.label }}
                  </option>
                </select>
              </label>
              <label class="block space-y-1">
                <span class="micro-label">Pattern</span>
                <select
                  v-if="cond.condition_type === 'release_type'"
                  v-model="cond.pattern"
                  class="field font-mono text-base sm:text-xs"
                >
                  <option value="single_episode">single_episode</option>
                  <option value="multi_episode">multi_episode</option>
                  <option value="season_pack">season_pack</option>
                </select>
                <input
                  v-else
                  v-model="cond.pattern"
                  type="text"
                  :placeholder="conditionPatternPlaceholder(cond.condition_type)"
                  class="field font-mono text-base sm:text-xs"
                />
              </label>
            </div>
            <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
              <div class="flex items-center gap-4 text-muted">
                <label class="inline-flex items-center gap-1.5 cursor-pointer">
                  <input v-model="cond.required" type="checkbox" class="accent-[var(--accent)]" />
                  <span>Required</span>
                </label>
                <label class="inline-flex items-center gap-1.5 cursor-pointer">
                  <input v-model="cond.negate" type="checkbox" class="accent-[var(--accent)]" />
                  <span>Negate (must NOT match)</span>
                </label>
              </div>
              <button
                type="button"
                class="btn btn-sm btn-danger"
                :disabled="cfForm.conditions.length <= 1"
                @click="removeConditionRow(idx)"
              >
                <Trash2 class="h-3.5 w-3.5" />
                <span>Remove</span>
              </button>
            </div>
          </div>
        </div>
      </form>
      <template #footer>
        <button type="button" class="btn" :disabled="savingCf" @click="cfModalOpen = false">Cancel</button>
        <button type="submit" form="custom-format-form" class="btn btn-primary" :disabled="savingCf">Save</button>
      </template>
    </ArchitecturalModal>
  </section>
</template>

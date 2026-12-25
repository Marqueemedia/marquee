<script setup lang="ts">
/**
 * Quality engine settings view (`/settings/quality`).
 *
 * Orchestrates Simple/Advanced quality profiles (`QualityProfileEditor`), custom formats,
 * quality tier size definitions, and TRaSH/catalog sync sources. Route requires `system.settings`.
 */
import { computed, defineAsyncComponent, onMounted, reactive, ref } from 'vue';
import {
  AlertTriangle,
  ArrowRightLeft,
  CheckCircle2,
  Copy,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Trash2,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import QualityProfileEditor from '@/components/quality/QualityProfileEditor.vue';

const CommunitySyncTab = defineAsyncComponent(
  () => import('@/components/quality/CommunitySyncTab.vue'),
);
const FileSizeLimitsTab = defineAsyncComponent(
  () => import('@/components/quality/FileSizeLimitsTab.vue'),
);
import {
  cloneProfileToAdvanced,
  createCustomFormat,
  deleteCustomFormat,
  deleteQualityProfile,
  listCustomFormats,
  listQualityDefinitions,
  listQualityProfiles,
  listSyncSources,
  updateCustomFormat,
  updateQualityProfile,
  type CustomFormatResponse,
  type FormatCondition,
  type QualityDefinitionResponse,
  type QualityProfileResponse,
  type SyncSourceWithPolicy,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import {
  CATEGORY_LABELS,
  CONDITION_TYPE_OPTIONS,
  conditionPatternPlaceholder,
  qualityDisplayLabel,
} from '@/lib/quality';
import { ensureSimpleCatalog } from '@/components/quality/editor/presets';

type QualityTabId = 'simple' | 'advanced' | 'saved' | 'formats' | 'definitions' | 'sync';

const activeTab = ref<QualityTabId>('simple');
const focusProfileId = ref<string | null>(null);
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const profiles = ref<QualityProfileResponse[]>([]);
const formats = ref<CustomFormatResponse[]>([]);
const definitions = ref<QualityDefinitionResponse[]>([]);
const syncSources = ref<SyncSourceWithPolicy[]>([]);

// Saved profiles tab filter
const savedSearch = ref('');
const savedModeFilter = ref<'all' | 'simple' | 'advanced'>('all');
const togglingModeId = ref<string | null>(null);
const cloningProfileId = ref<string | null>(null);
const pendingModeToggle = ref<QualityProfileResponse | null>(null);
const cfModalError = ref('');
const expandedWarningIds = ref<Record<string, boolean>>({});

function toggleCfWarnings(id: string): void {
  expandedWarningIds.value = {
    ...expandedWarningIds.value,
    [id]: !expandedWarningIds.value[id],
  };
}

// Custom Formats tab filter
const cfSearch = ref('');
const cfCategoryFilter = ref('all');

// Multi-condition Custom Format modal
const cfModalOpen = ref(false);
const cfEditId = ref<string | null>(null);
const savingCf = ref(false);
const cfForm = reactive({
  name: '',
  description: '',
  include_when_renaming: false,
  conditions: [] as FormatCondition[],
});

// Delete confirm
const deleteTarget = ref<{ kind: 'profile' | 'format'; id: string; label: string } | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);
const modeToggleError = ref<string | null>(null);

function requestDelete(target: { kind: 'profile' | 'format'; id: string; label: string }): void {
  deleteError.value = null;
  deleteTarget.value = target;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

const simpleCount = computed(() => profiles.value.filter((p) => p.mode === 'simple').length);
const advancedCount = computed(() => profiles.value.filter((p) => p.mode !== 'simple').length);

const tabs = computed(() => [
  { id: 'simple', label: 'Simple Mode', count: simpleCount.value },
  { id: 'advanced', label: 'Advanced (TRaSH / Profilarr)', count: advancedCount.value },
  { id: 'saved', label: 'Saved Profiles', count: profiles.value.length },
  { id: 'formats', label: 'Custom Formats', count: formats.value.length },
  { id: 'definitions', label: 'Size Limits', count: definitions.value.length },
  { id: 'sync', label: 'Community Sync', count: syncSources.value.length },
]);

const filteredSavedProfiles = computed(() => {
  const q = savedSearch.value.trim().toLowerCase();
  return profiles.value.filter((p) => {
    const isSimple = p.mode === 'simple';
    if (savedModeFilter.value === 'simple' && !isSimple) return false;
    if (savedModeFilter.value === 'advanced' && isSimple) return false;
    if (!q) return true;
    return (
      p.name.toLowerCase().includes(q) ||
      p.media_type.toLowerCase().includes(q) ||
      p.source.toLowerCase().includes(q)
    );
  });
});

const cfCategories = computed(() => {
  const set = new Set<string>();
  for (const cf of formats.value) set.add(cf.category || 'other');
  return Array.from(set).sort();
});

const filteredFormats = computed(() => {
  const q = cfSearch.value.trim().toLowerCase();
  return formats.value.filter((cf) => {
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

function showNotice(msg: string): void {
  error.value = '';
  feedback.value = msg;
}

function showError(msg: string): void {
  feedback.value = '';
  error.value = msg;
}

function openProfileInTab(p: QualityProfileResponse): void {
  focusProfileId.value = String(p.id);
  activeTab.value = p.mode === 'simple' ? 'simple' : 'advanced';
}

function targetSummary(p: QualityProfileResponse): string {
  const allowed = (p.qualities ?? []).filter((q) => q.allowed);
  if (!allowed.length) return qualityDisplayLabel(p.cutoff_quality);
  const lowest = qualityDisplayLabel(allowed[allowed.length - 1].name);
  const target = qualityDisplayLabel(p.cutoff_quality);
  return lowest === target ? target : `${lowest} → ${target}`;
}

async function loadAll(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [p, f, d, s] = await Promise.all([
      listQualityProfiles(),
      listCustomFormats(),
      listQualityDefinitions(),
      listSyncSources(),
      ensureSimpleCatalog(),
    ]);
    profiles.value = p;
    formats.value = f;
    definitions.value = d;
    syncSources.value = s;
    if (
      activeTab.value === 'simple' &&
      !p.some((prof) => prof.mode === 'simple') &&
      p.some((prof) => prof.mode !== 'simple')
    ) {
      activeTab.value = 'advanced';
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load quality settings.';
  } finally {
    loading.value = false;
  }
}

function requestToggleProfileMode(p: QualityProfileResponse): void {
  modeToggleError.value = null;
  pendingModeToggle.value = p;
}

async function handleCloneToAdvanced(p: QualityProfileResponse): Promise<void> {
  cloningProfileId.value = String(p.id);
  error.value = '';
  feedback.value = '';
  try {
    const cloned = await cloneProfileToAdvanced(String(p.id));
    showNotice(
      `Cloned "${p.name}" to Advanced profile "${cloned.name}" with translated Custom Formats.`,
    );
    await loadAll();
    openProfileInTab(cloned);
  } catch (err) {
    showError(
      err instanceof ApiClientError ? err.message : 'Failed to clone profile to Advanced Mode.',
    );
  } finally {
    cloningProfileId.value = null;
  }
}

async function confirmToggleProfileMode(): Promise<void> {
  if (!pendingModeToggle.value) return;
  const p = pendingModeToggle.value;
  modeToggleError.value = null;
  const ok = await toggleProfileMode(p);
  if (ok) {
    pendingModeToggle.value = null;
  }
}

async function toggleProfileMode(p: QualityProfileResponse): Promise<boolean> {
  togglingModeId.value = String(p.id);
  error.value = '';
  feedback.value = '';
  const nextMode = p.mode === 'simple' ? 'advanced' : 'simple';
  try {
    await updateQualityProfile(String(p.id), {
      name: p.name,
      media_type: p.media_type,
      mode: nextMode,
      upgrade_allowed: p.upgrade_allowed,
      cutoff_quality: p.cutoff_quality,
      min_format_score: p.min_format_score,
      cutoff_format_score: p.cutoff_format_score,
      min_upgrade_increment: p.min_upgrade_increment,
      qualities: p.qualities,
      format_scores: p.format_scores,
      simple_config:
        nextMode === 'simple'
          ? {
              enabled: true,
              codec: p.simple_config?.codec ?? 'any',
              language: p.simple_config?.language ?? 'english_prefer',
              prefer_hdr: p.simple_config?.prefer_hdr ?? true,
              avoid_incompatible: p.simple_config?.avoid_incompatible ?? true,
              prefer_surround: p.simple_config?.prefer_surround ?? false,
              block_junk: p.simple_config?.block_junk ?? true,
              block_known_bad_groups: p.simple_config?.block_known_bad_groups ?? true,
              avoid_groups: p.simple_config?.avoid_groups ?? [],
              prefer_groups: p.simple_config?.prefer_groups ?? [],
              anime_preset: p.simple_config?.anime_preset ?? null,
              prefer_seadex: p.simple_config?.prefer_seadex ?? false,
            }
          : null,
    });
    showNotice(`Switched "${p.name}" to ${nextMode === 'simple' ? 'Simple Mode' : 'Advanced (TRaSH / Profilarr)'}.`);
    await loadAll();
    return true;
  } catch (err) {
    modeToggleError.value =
      err instanceof ApiClientError ? err.message : 'Failed to switch profile mode.';
    return false;
  } finally {
    togglingModeId.value = null;
  }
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
  savingCf.value = true;
  cfModalError.value = '';
  error.value = '';
  const cleanedConditions = cfForm.conditions
    .filter((c) => c.pattern.trim().length > 0)
    .map((c, idx) => ({
      name: c.name.trim() || `${cfForm.name.trim()} #${idx + 1}`,
      condition_type: c.condition_type,
      pattern: c.pattern.trim(),
      negate: Boolean(c.negate),
      required: c.required ?? true,
    }));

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
    showNotice(`Saved custom format "${body.name}".`);
    await loadAll();
  } catch (err) {
    cfModalError.value = err instanceof ApiClientError ? err.message : 'Failed to save custom format.';
  } finally {
    savingCf.value = false;
  }
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    const { kind, id, label } = deleteTarget.value;
    if (kind === 'profile') await deleteQualityProfile(id);
    else await deleteCustomFormat(id);
    closeDeleteModal();
    showNotice(`Deleted "${label}".`);
    await loadAll();
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Delete failed.';
  } finally {
    deleting.value = false;
  }
}

onMounted(() => void loadAll());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-sm text-muted">
        Choose Plain-English Simple Lifecycle profiles or full TRaSH Guides / Profilarr Custom Format scoring.
      </p>
      <button type="button" class="btn btn-sm" :disabled="loading" @click="loadAll">
        <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loading }" />
        <span>Refresh</span>
      </button>
    </div>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Quality sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading && profiles.length === 0" class="py-10 text-center text-xs font-mono text-muted">
      Loading quality configuration…
    </div>

    <!-- Simple Lifecycle Mode -->
    <QualityProfileEditor
      v-else-if="activeTab === 'simple'"
      mode="simple"
      :profiles="profiles"
      :formats="formats"
      :definitions="definitions"
      :initial-profile-id="focusProfileId"
      @reload="loadAll"
      @open-sync="activeTab = 'sync'"
      @open-size-limits="activeTab = 'definitions'"
      @definitions-updated="(defs) => { definitions = defs }"
      @notify="showNotice"
      @error="showError"
    />

    <!-- Advanced (TRaSH / Profilarr) Mode -->
    <QualityProfileEditor
      v-else-if="activeTab === 'advanced'"
      mode="advanced"
      :profiles="profiles"
      :formats="formats"
      :definitions="definitions"
      :initial-profile-id="focusProfileId"
      @reload="loadAll"
      @open-sync="activeTab = 'sync'"
      @notify="showNotice"
      @error="showError"
    />

    <!-- Saved Profiles Unified List -->
    <section v-else-if="activeTab === 'saved'" class="space-y-3">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-1.5">
          <button
            v-for="pill in ([
              { key: 'all', label: `All (${profiles.length})` },
              { key: 'simple', label: `Simple (${simpleCount})` },
              { key: 'advanced', label: `Advanced (${advancedCount})` },
            ] as const)"
            :key="pill.key"
            type="button"
            class="px-2.5 py-1 rounded-ui border text-xs font-medium cursor-pointer"
            :class="savedModeFilter === pill.key ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-card text-muted'"
            @click="savedModeFilter = pill.key"
          >
            {{ pill.label }}
          </button>
        </div>
        <input
          v-model="savedSearch"
          type="text"
          aria-label="Search saved profiles"
          placeholder="Search saved profiles…"
          class="field w-full sm:w-64 text-base sm:text-xs"
        />
      </div>

      <div v-if="!filteredSavedProfiles.length" class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted">
        No quality profiles match this filter.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
        <div
          v-for="p in filteredSavedProfiles"
          :key="String(p.id)"
          class="flex flex-wrap items-center justify-between gap-3 px-4 py-3 text-xs"
        >
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="text-sm font-semibold text-fg">{{ p.name }}</span>
              <span class="chip" :class="p.mode === 'simple' ? 'text-ok' : 'text-info'">
                {{ p.mode === 'simple' ? 'SIMPLE' : 'TRASH / ADVANCED' }}
              </span>
              <span class="chip uppercase">{{ p.media_type }}</span>
              <span class="chip uppercase">{{ p.source }}</span>
            </div>
            <div class="font-mono text-[11px] text-muted">
              {{ targetSummary(p) }} · {{ p.upgrade_allowed ? 'Upgrades on' : 'No upgrades' }}
            </div>
          </div>

          <div class="flex flex-wrap items-center gap-1.5 shrink-0">
            <button type="button" class="btn btn-sm" @click="openProfileInTab(p)">
              <Pencil class="h-3.5 w-3.5" />
              <span>Edit</span>
            </button>
            <button
              v-if="p.mode === 'simple'"
              type="button"
              class="btn btn-sm"
              :disabled="cloningProfileId === String(p.id)"
              @click="handleCloneToAdvanced(p)"
            >
              <Copy class="h-3.5 w-3.5" />
              <span>Clone to Advanced</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="togglingModeId === String(p.id)"
              @click="requestToggleProfileMode(p)"
            >
              <ArrowRightLeft class="h-3.5 w-3.5" />
              <span>{{ p.mode === 'simple' ? 'To Advanced' : 'To Simple' }}</span>
            </button>
            <button
              type="button"
              class="btn btn-sm btn-danger"
              :aria-label="`Delete profile ${p.name}`"
              @click="requestDelete({ kind: 'profile', id: String(p.id), label: p.name })"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- Custom Formats -->
    <section v-else-if="activeTab === 'formats'" class="space-y-3">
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
              @click="requestDelete({ kind: 'format', id: String(cf.id), label: cf.name })"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- File Size Limits (Full Interactive Sliders, Live Inspector & Storage Estimator) -->
    <FileSizeLimitsTab
      v-else-if="activeTab === 'definitions'"
      :definitions="definitions"
      @updated="definitions = $event"
      @notify="showNotice"
      @error="showError"
    />

    <!-- Community Sync (TRaSH Guides, Profilarr, Scoped API Keys, Direct Paste & Bad Groups Feed) -->
    <CommunitySyncTab
      v-else
      :sync-sources="syncSources"
      @reload="loadAll"
      @notify="showNotice"
      @error="showError"
    />

    <!-- Multi-Condition Custom Format Modal -->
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
                <select v-model="cond.condition_type" class="field text-base sm:text-xs">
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

    <ConfirmModal
      :open="Boolean(pendingModeToggle)"
      :title="pendingModeToggle?.mode === 'simple' ? 'Convert Profile to Advanced Mode?' : 'Convert Profile to Simple Mode?'"
      :message="
        pendingModeToggle?.mode === 'simple'
          ? `Convert '${pendingModeToggle?.name ?? ''}' from Simple Lifecycle Mode to Advanced (TRaSH / Profilarr) Mode? Simple mode preferences will be cleared. Tip: use 'Clone to Advanced' to keep the original Simple profile and translate its rules into Custom Formats.`
          : `Switch '${pendingModeToggle?.name ?? ''}' to Simple Lifecycle Mode? Custom Format scores on this profile will remain dormant while Simple Mode rules drive scoring.`
      "
      :confirm-label="pendingModeToggle?.mode === 'simple' ? 'Convert to Advanced' : 'Convert to Simple'"
      :danger="pendingModeToggle?.mode === 'simple'"
      :busy="togglingModeId !== null"
      :error="modeToggleError"
      @close="pendingModeToggle = null; modeToggleError = null"
      @confirm="confirmToggleProfileMode"
    />

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Confirm Delete"
      :message="`Delete '${deleteTarget?.label ?? ''}'?`"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>

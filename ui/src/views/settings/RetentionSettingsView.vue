<script setup lang="ts">
/**
 * Lifecycle & Storage Retention settings view (`/settings/retention`).
 *
 * Renders the 4 one-click Smart Presets, retention rule CRUD table, dry-run preview modal
 * showing all 5 fail-closed safety gates, watch-sync health cursors, and execution history.
 * RBAC: reading requires `system.settings` + `library.view`; rule mutations and manual
 * evaluate/execute triggers are gated on `system.settings` + `library.delete` + `canWrite`.
 */
import { computed, onMounted, ref } from 'vue';
import {
  AlertTriangle,
  CheckCircle2,
  Eye,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  ShieldAlert,
  Trash2,
} from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import {
  createRetentionRule,
  deleteRetentionRule,
  getWatchSyncStatus,
  listRetentionHistory,
  listRetentionPresets,
  listRetentionRules,
  previewRetentionRule,
  triggerRetentionEvaluate,
  triggerRetentionExecute,
  updateRetentionRule,
  type RetentionActionKind,
  type RetentionHistoryResponse,
  type RetentionPresetSpec,
  type RetentionPreviewResponse,
  type RetentionRuleResponse,
  type RetentionRuleSpec,
  type RetentionTriggerMode,
  type SaveRetentionRuleBody,
  type WatchSyncCursorResponse,
} from '@/api/retention';
import { errorMessage } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useToastStore } from '@/stores/toasts';

const { t } = useI18n();
const auth = useAuthStore();
const toasts = useToastStore();

const activeTab = ref<'rules' | 'watchSync' | 'history'>('rules');
const loading = ref(false);
const presets = ref<RetentionPresetSpec[]>([]);
const rules = ref<RetentionRuleResponse[]>([]);
const cursors = ref<WatchSyncCursorResponse[]>([]);
const history = ref<RetentionHistoryResponse[]>([]);

const previewOpen = ref(false);
const previewLoading = ref(false);
const previewReport = ref<RetentionPreviewResponse | null>(null);

const editorOpen = ref(false);
const editingId = ref<number | null>(null);
const saving = ref(false);
const runningJob = ref<'evaluate' | 'execute' | null>(null);
const confirmDeleteRule = ref<RetentionRuleResponse | null>(null);
const confirmExecuteOpen = ref(false);

const formName = ref('');
const formEnabled = ref(true);
const formDryRun = ref(true);
const formPriority = ref(10);
const formTriggerMode = ref<RetentionTriggerMode>('scheduled');
const formTriggerFreeGb = ref<number | null>(null);
const formTargetFreeGb = ref<number | null>(null);
const formGraceDays = ref(14);
const formActionKind = ref<RetentionActionKind>('prune_target');
const formKeepUnmonitored = ref(false);
const formKeepNewestEpisodes = ref<number | null>(null);
const formExcludeWatchlist = ref(true);
const formRespectSeeding = ref(true);
const formAddExclusion = ref(true);
const formBaseRule = ref<RetentionRuleSpec | null>(null);

const canMutateRules = computed(
  () =>
    auth.canWrite &&
    auth.hasPermission('system.settings') &&
    auth.hasPermission('library.delete'),
);

const canViewRetention = computed(
  () => auth.hasPermission('system.settings') && auth.hasPermission('library.view'),
);

async function loadAll(): Promise<void> {
  if (!canViewRetention.value) return;
  loading.value = true;
  try {
    const [p, r, c, h] = await Promise.all([
      listRetentionPresets(),
      listRetentionRules(),
      getWatchSyncStatus(),
      listRetentionHistory({ limit: 100 }),
    ]);
    presets.value = p;
    rules.value = r;
    cursors.value = c;
    history.value = h;
  } catch (err) {
    toasts.error('Load failed', errorMessage(err, 'Could not load retention settings.'));
  } finally {
    loading.value = false;
  }
}

function hydrateEditor(name: string, enabled: boolean, dryRun: boolean, priority: number, rule: RetentionRuleSpec): void {
  formName.value = name;
  formEnabled.value = enabled;
  formDryRun.value = dryRun;
  formPriority.value = priority;
  formTriggerMode.value = rule.trigger_mode;
  formTriggerFreeGb.value = rule.trigger_free_gb ?? null;
  formTargetFreeGb.value = rule.target_free_gb ?? null;
  formGraceDays.value = rule.grace_days;
  formActionKind.value = rule.action_kind;
  formKeepUnmonitored.value = rule.keep_unmonitored_target;
  formKeepNewestEpisodes.value = rule.action_config?.keep_newest_episodes ?? null;
  formExcludeWatchlist.value = rule.conditions?.exclude_on_watchlist ?? true;
  formRespectSeeding.value = rule.respect_active_seeding;
  formAddExclusion.value = rule.add_import_exclusion;
  formBaseRule.value = rule;
}

function openCreateFromPreset(preset?: RetentionPresetSpec): void {
  editingId.value = null;
  if (preset) {
    hydrateEditor(preset.name, true, true, 10, preset.rule);
  } else {
    hydrateEditor('', true, true, 10, {
      trigger_mode: 'scheduled',
      trigger_free_gb: null,
      target_free_gb: null,
      grace_days: 14,
      scope: {
        library_ids: [],
        media_types: [],
        quality_profile_ids: [],
        include_tag_ids: [],
        exclude_tag_ids: [],
      },
      conditions: {
        unwatched_only: false,
        exclude_on_watchlist: true,
        series_ended_only: false,
      },
      action_kind: 'prune_target',
      keep_unmonitored_target: false,
      action_config: {},
      add_import_exclusion: true,
      respect_active_seeding: true,
    });
  }
  editorOpen.value = true;
}

function openEdit(rule: RetentionRuleResponse): void {
  editingId.value = rule.id;
  hydrateEditor(rule.name, rule.enabled, rule.dry_run, rule.priority, rule.rule);
  editorOpen.value = true;
}

async function handleSave(): Promise<void> {
  if (!formBaseRule.value) return;
  saving.value = true;
  const body: SaveRetentionRuleBody = {
    name: formName.value.trim(),
    enabled: formEnabled.value,
    dry_run: formDryRun.value,
    priority: Number(formPriority.value) || 0,
    rule: {
      ...formBaseRule.value,
      trigger_mode: formTriggerMode.value,
      trigger_free_gb: formTriggerMode.value === 'disk_watermark' ? formTriggerFreeGb.value : null,
      target_free_gb: formTriggerMode.value === 'disk_watermark' ? formTargetFreeGb.value : null,
      grace_days: Number(formGraceDays.value) || 0,
      action_kind: formActionKind.value,
      keep_unmonitored_target: formKeepUnmonitored.value,
      action_config: {
        ...formBaseRule.value.action_config,
        keep_newest_episodes:
          formActionKind.value === 'rolling_series_window'
            ? formKeepNewestEpisodes.value
            : null,
      },
      conditions: {
        ...formBaseRule.value.conditions,
        exclude_on_watchlist: formExcludeWatchlist.value,
      },
      add_import_exclusion: formAddExclusion.value,
      respect_active_seeding: formRespectSeeding.value,
    },
  };
  try {
    if (editingId.value !== null) {
      await updateRetentionRule(editingId.value, body);
      toasts.success('Retention rule updated');
    } else {
      await createRetentionRule(body);
      toasts.success('Retention rule created');
    }
    editorOpen.value = false;
    await loadAll();
  } catch (err) {
    toasts.error('Save failed', errorMessage(err, 'Could not save retention rule.'));
  } finally {
    saving.value = false;
  }
}

async function handleDelete(rule: RetentionRuleResponse): Promise<void> {
  confirmDeleteRule.value = null;
  try {
    await deleteRetentionRule(rule.id);
    rules.value = rules.value.filter((r) => r.id !== rule.id);
    toasts.success('Retention rule deleted');
  } catch (err) {
    toasts.error('Delete failed', errorMessage(err, 'Could not delete retention rule.'));
  }
}

async function handlePreview(rule: RetentionRuleResponse): Promise<void> {
  previewOpen.value = true;
  previewLoading.value = true;
  previewReport.value = null;
  try {
    previewReport.value = await previewRetentionRule(rule.id);
  } catch (err) {
    previewOpen.value = false;
    toasts.error('Preview failed', errorMessage(err, 'Could not run dry-run preview.'));
  } finally {
    previewLoading.value = false;
  }
}

async function handleRunJob(kind: 'evaluate' | 'execute'): Promise<void> {
  runningJob.value = kind;
  try {
    if (kind === 'evaluate') {
      await triggerRetentionEvaluate();
      toasts.success('Retention evaluation job enqueued');
    } else {
      await triggerRetentionExecute();
      toasts.success('Retention execution job enqueued');
    }
  } catch (err) {
    toasts.error('Trigger failed', errorMessage(err, `Could not enqueue ${kind} job.`));
  } finally {
    runningJob.value = null;
  }
}

function actionLabel(kind: string): string {
  if (kind === 'downgrade_to_sibling') return t('retention.actions.downgrade_to_sibling');
  if (kind === 'rolling_series_window') return t('retention.actions.rolling_series_window');
  return t('retention.actions.prune_target');
}

onMounted(() => {
  void loadAll();
});
</script>

<template>
  <div class="space-y-5 min-w-0">
    <header class="flex flex-col sm:flex-row sm:items-center justify-between gap-3 border-b border-border pb-4">
      <div class="space-y-1 min-w-0">
        <h1 class="text-lg font-semibold text-fg">{{ t('retention.title') }}</h1>
        <p class="text-xs text-muted">{{ t('retention.subtitle') }}</p>
      </div>
      <div class="flex flex-wrap items-center gap-2 shrink-0">
        <button
          type="button"
          aria-label="Refresh retention settings"
          class="inline-flex h-9 sm:h-8 items-center gap-1.5 rounded-ui border border-border bg-card px-2.5 text-xs font-medium text-fg hover:border-border-strong cursor-pointer"
          @click="loadAll"
        >
          <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loading }" />
        </button>
        <button
          v-if="canMutateRules"
          type="button"
          data-run-evaluate
          class="inline-flex h-9 sm:h-8 items-center gap-1.5 rounded-ui border border-border bg-card px-2.5 text-xs font-medium text-fg hover:border-border-strong cursor-pointer disabled:opacity-50"
          :disabled="runningJob !== null"
          @click="handleRunJob('evaluate')"
        >
          <Play class="h-3.5 w-3.5" />
          <span>{{ t('retention.evaluateNow') }}</span>
        </button>
        <button
          v-if="canMutateRules"
          type="button"
          data-run-execute
          class="inline-flex h-9 sm:h-8 items-center gap-1.5 rounded-ui border border-warn/50 bg-warn-soft px-2.5 text-xs font-medium text-warn cursor-pointer disabled:opacity-50"
          :disabled="runningJob !== null"
          @click="confirmExecuteOpen = true"
        >
          <ShieldAlert class="h-3.5 w-3.5" />
          <span>{{ t('retention.executeNow') }}</span>
        </button>
        <button
          v-if="canMutateRules"
          type="button"
          data-new-rule
          class="inline-flex h-9 sm:h-8 items-center gap-1.5 rounded-ui bg-accent px-3 text-xs font-semibold text-accent-fg cursor-pointer"
          @click="openCreateFromPreset()"
        >
          <Plus class="h-3.5 w-3.5" />
          <span>{{ t('retention.newRule') }}</span>
        </button>
      </div>
    </header>

    <div
      v-if="!canMutateRules"
      class="flex items-start gap-2 rounded-ui border border-warn/40 bg-warn-soft px-3 py-2.5 text-xs text-warn"
    >
      <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
      <span>{{ t('retention.permissionHint') }}</span>
    </div>

    <!-- One-Click Smart Presets -->
    <section v-if="presets.length > 0" class="space-y-2">
      <h2 class="micro-label text-muted">{{ t('retention.presetsTitle') }}</h2>
      <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
        <button
          v-for="preset in presets"
          :key="preset.id"
          type="button"
          data-retention-preset
          class="text-left rounded-ui border border-border bg-card p-3.5 space-y-1.5 hover:border-border-strong transition-colors cursor-pointer disabled:opacity-60 disabled:cursor-not-allowed"
          :disabled="!canMutateRules"
          @click="openCreateFromPreset(preset)"
        >
          <div class="text-xs font-semibold text-fg">{{ preset.name }}</div>
          <p class="text-[11px] text-muted line-clamp-2">{{ preset.description }}</p>
        </button>
      </div>
    </section>

    <!-- Tabs -->
    <nav class="flex items-center gap-1 border-b border-border overflow-x-auto">
      <button
        v-for="tab in (['rules', 'watchSync', 'history'] as const)"
        :key="tab"
        type="button"
        class="shrink-0 px-3 py-2 text-xs font-medium border-b-2 transition-colors cursor-pointer"
        :class="
          activeTab === tab
            ? 'border-accent text-fg'
            : 'border-transparent text-muted hover:text-fg'
        "
        @click="activeTab = tab"
      >
        {{ t(`retention.tabs.${tab}`) }}
      </button>
    </nav>

    <!-- Rules Tab -->
    <section v-if="activeTab === 'rules'" class="space-y-3">
      <div
        v-if="rules.length === 0"
        class="rounded-ui border border-dashed border-border bg-card p-8 text-center text-xs text-muted"
      >
        {{ t('retention.emptyRules') }}
      </div>
      <div
        v-for="rule in rules"
        :key="rule.id"
        data-retention-rule-row
        class="rounded-ui border border-border bg-card p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3"
      >
        <div class="space-y-1.5 min-w-0">
          <div class="flex flex-wrap items-center gap-2">
            <span class="text-sm font-semibold text-fg">{{ rule.name }}</span>
            <span
              class="rounded-chip px-2 py-0.5 font-mono text-[10px] font-medium"
              :class="rule.dry_run ? 'bg-info/15 text-info' : 'bg-warn-soft text-warn'"
            >
              {{ rule.dry_run ? t('retention.badges.dryRun') : t('retention.badges.live') }}
            </span>
            <span
              class="rounded-chip px-2 py-0.5 font-mono text-[10px] font-medium"
              :class="rule.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
            >
              {{ rule.enabled ? t('retention.badges.enabled') : t('retention.badges.disabled') }}
            </span>
          </div>
          <p class="font-mono text-[11px] text-muted">
            {{
              rule.rule.trigger_mode === 'disk_watermark'
                ? t('retention.badges.diskWatermark')
                : t('retention.badges.scheduled')
            }}
            · {{ actionLabel(rule.rule.action_kind) }}
            · {{ rule.rule.grace_days }}d grace
          </p>
        </div>

        <div class="flex flex-wrap items-center gap-1.5 shrink-0">
          <button
            type="button"
            data-preview-rule
            class="inline-flex h-9 sm:h-8 items-center gap-1 rounded-ui border border-border bg-bg px-2.5 text-xs font-medium text-fg hover:border-border-strong cursor-pointer"
            @click="handlePreview(rule)"
          >
            <Eye class="h-3.5 w-3.5" />
            <span>{{ t('retention.previewTitle') }}</span>
          </button>
          <button
            v-if="canMutateRules"
            type="button"
            aria-label="Edit retention rule"
            class="inline-flex h-9 sm:h-8 items-center gap-1 rounded-ui border border-border bg-bg px-2.5 text-xs font-medium text-fg hover:border-border-strong cursor-pointer"
            @click="openEdit(rule)"
          >
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button
            v-if="canMutateRules"
            type="button"
            aria-label="Delete retention rule"
            class="inline-flex h-9 sm:h-8 items-center gap-1 rounded-ui border border-border bg-bg px-2.5 text-xs font-medium text-err hover:border-err/60 cursor-pointer"
            @click="confirmDeleteRule = rule"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </section>

    <!-- Watch Sync Tab -->
    <section v-else-if="activeTab === 'watchSync'" class="space-y-2">
      <div
        v-if="cursors.length === 0"
        class="rounded-ui border border-dashed border-border bg-card p-8 text-center text-xs text-muted"
      >
        {{ t('retention.emptyWatchSync') }}
      </div>
      <div
        v-for="cursor in cursors"
        :key="cursor.source_key"
        class="rounded-ui border border-border bg-card p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2"
      >
        <div class="space-y-0.5">
          <div class="font-mono text-xs font-semibold text-fg">{{ cursor.source_key }}</div>
          <p v-if="cursor.last_error" class="text-[11px] text-err">{{ cursor.last_error }}</p>
          <p v-else class="text-[11px] text-muted">
            Last sync: {{ cursor.last_sync_at ? new Date(cursor.last_sync_at).toLocaleString() : 'Never' }}
          </p>
        </div>
        <span
          class="inline-flex items-center gap-1 rounded-chip px-2 py-0.5 font-mono text-[10px] font-medium self-start sm:self-center"
          :class="cursor.last_sync_ok ? 'bg-ok-soft text-ok' : 'bg-err-soft text-err'"
        >
          <CheckCircle2 v-if="cursor.last_sync_ok" class="h-3 w-3" />
          <AlertTriangle v-else class="h-3 w-3" />
          {{ cursor.last_sync_ok ? 'Healthy' : 'Stale / Error' }}
        </span>
      </div>
    </section>

    <!-- History Tab -->
    <section v-else class="space-y-2">
      <div
        v-if="history.length === 0"
        class="rounded-ui border border-dashed border-border bg-card p-8 text-center text-xs text-muted"
      >
        {{ t('retention.emptyHistory') }}
      </div>
      <div
        v-for="row in history"
        :key="row.id"
        class="rounded-ui border border-border bg-card p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2"
      >
        <div class="min-w-0 space-y-0.5">
          <div class="text-xs font-semibold text-fg truncate">{{ row.title }}</div>
          <p class="font-mono text-[11px] text-muted">
            {{ row.rule_name }} · {{ actionLabel(row.action_kind) }} · {{ row.files_recycled }} file(s)
          </p>
        </div>
        <div class="font-mono text-xs text-fg tabular-nums shrink-0">
          {{ formatBytes(row.freed_bytes) }}
        </div>
      </div>
    </section>

    <!-- Dry-Run Preview Modal -->
    <ArchitecturalModal
      :open="previewOpen"
      :title="previewReport ? `${t('retention.previewTitle')}: ${previewReport.rule_name}` : t('retention.previewTitle')"
      size="lg"
      @close="previewOpen = false"
    >
      <div v-if="previewLoading" class="py-10 text-center text-xs text-muted">Loading preview…</div>
      <div v-else-if="previewReport" class="space-y-4">
        <div
          v-if="previewReport.halted_reason"
          class="flex items-start gap-2 rounded-ui border border-err/40 bg-err-soft px-3 py-2.5 text-xs text-err"
        >
          <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
          <span>{{ previewReport.halted_reason }}</span>
        </div>

        <div class="space-y-2">
          <h3 class="micro-label text-muted">{{ t('retention.gatesTitle') }}</h3>
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
            <div
              v-for="gate in previewReport.gates"
              :key="gate.gate"
              data-safety-gate
              class="rounded-ui border px-3 py-2 text-xs space-y-0.5"
              :class="
                gate.passed
                  ? 'border-ok/30 bg-ok-soft/40 text-fg'
                  : 'border-err/40 bg-err-soft text-err'
              "
            >
              <div class="flex items-center justify-between gap-2 font-mono text-[11px] font-semibold">
                <span>{{ gate.gate }}</span>
                <span>{{ gate.passed ? 'PASS' : 'HALT' }}</span>
              </div>
              <p v-if="gate.detail" class="text-[11px] opacity-90">{{ gate.detail }}</p>
            </div>
          </div>
        </div>

        <div class="grid grid-cols-2 sm:grid-cols-4 gap-2 font-mono text-[11px]">
          <div class="rounded-ui border border-border bg-bg p-2">
            <div class="text-muted">{{ t('retention.skippedStreaming') }}</div>
            <div class="text-fg font-semibold tabular-nums">{{ previewReport.skipped_active_stream }}</div>
          </div>
          <div class="rounded-ui border border-border bg-bg p-2">
            <div class="text-muted">{{ t('retention.skippedInProgress') }}</div>
            <div class="text-fg font-semibold tabular-nums">{{ previewReport.skipped_in_progress }}</div>
          </div>
          <div class="rounded-ui border border-border bg-bg p-2">
            <div class="text-muted">{{ t('retention.skippedSeeding') }}</div>
            <div class="text-fg font-semibold tabular-nums">{{ previewReport.skipped_seeding_protected }}</div>
          </div>
          <div class="rounded-ui border border-border bg-bg p-2">
            <div class="text-muted">{{ t('retention.skippedHardlink') }}</div>
            <div class="text-fg font-semibold tabular-nums">{{ previewReport.skipped_hardlink_zero_reclaim }}</div>
          </div>
        </div>

        <div class="space-y-2">
          <div class="flex items-center justify-between">
            <h3 class="micro-label text-muted">{{ t('retention.candidatesTitle') }}</h3>
            <span class="font-mono text-xs font-semibold text-fg tabular-nums">
              {{ formatBytes(previewReport.total_reclaimable_bytes) }}
            </span>
          </div>
          <p v-if="previewReport.candidates.length === 0" class="text-xs text-muted py-4 text-center">
            {{ t('retention.noCandidates') }}
          </p>
          <div v-else class="divide-y divide-border rounded-ui border border-border">
            <div
              v-for="cand in previewReport.candidates"
              :key="cand.version_target_id"
              class="px-3 py-2 flex items-center justify-between gap-2 text-xs"
            >
              <div class="min-w-0">
                <div class="font-medium text-fg truncate">{{ cand.title }}</div>
                <div class="text-[11px] text-muted truncate">{{ cand.reasons.join(' · ') }}</div>
              </div>
              <span class="font-mono tabular-nums text-muted shrink-0">
                {{ formatBytes(cand.reclaimable_bytes) }}
              </span>
            </div>
          </div>
        </div>
      </div>
    </ArchitecturalModal>

    <!-- Rule Editor Modal -->
    <ArchitecturalModal
      :open="editorOpen"
      :title="editingId !== null ? t('retention.editor.editTitle') : t('retention.editor.createTitle')"
      size="lg"
      :busy="saving"
      @close="editorOpen = false"
    >
      <form class="space-y-4" @submit.prevent="handleSave">
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.name') }}</span>
            <input
              v-model="formName"
              required
              type="text"
              class="w-full rounded-ui border border-border bg-bg px-3 py-2 text-base sm:text-sm text-fg"
            />
          </label>
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.graceDays') }}</span>
            <input
              v-model.number="formGraceDays"
              min="0"
              max="90"
              type="number"
              class="w-full rounded-ui border border-border bg-bg px-3 py-2 text-base sm:text-sm text-fg"
            />
          </label>
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.triggerMode') }}</span>
            <select
              v-model="formTriggerMode"
              class="w-full rounded-ui border border-border bg-bg px-3 py-2 text-base sm:text-sm text-fg"
            >
              <option value="scheduled">{{ t('retention.badges.scheduled') }}</option>
              <option value="disk_watermark">{{ t('retention.badges.diskWatermark') }}</option>
            </select>
          </label>
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.actionKind') }}</span>
            <select
              v-model="formActionKind"
              class="w-full rounded-ui border border-border bg-bg px-3 py-2 text-base sm:text-sm text-fg"
            >
              <option value="prune_target">{{ t('retention.actions.prune_target') }}</option>
              <option value="downgrade_to_sibling">{{ t('retention.actions.downgrade_to_sibling') }}</option>
              <option value="rolling_series_window">{{ t('retention.actions.rolling_series_window') }}</option>
            </select>
          </label>
        </div>

        <div v-if="formTriggerMode === 'disk_watermark'" class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.triggerFreeGb') }}</span>
            <input
              v-model.number="formTriggerFreeGb"
              min="1"
              type="number"
              class="w-full rounded-ui border border-border bg-bg px-3 py-2 text-base sm:text-sm text-fg"
            />
          </label>
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.targetFreeGb') }}</span>
            <input
              v-model.number="formTargetFreeGb"
              min="2"
              type="number"
              class="w-full rounded-ui border border-border bg-bg px-3 py-2 text-base sm:text-sm text-fg"
            />
          </label>
        </div>

        <label v-if="formActionKind === 'rolling_series_window'" class="block space-y-1 text-xs">
          <span class="text-muted">{{ t('retention.editor.keepNewestEpisodes') }}</span>
          <input
            v-model.number="formKeepNewestEpisodes"
            min="1"
            type="number"
            class="w-full rounded-ui border border-border bg-bg px-3 py-2 text-base sm:text-sm text-fg"
          />
        </label>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2 text-xs">
          <label class="flex items-center gap-2"><input v-model="formEnabled" type="checkbox" /> {{ t('retention.editor.enabled') }}</label>
          <label class="flex items-center gap-2"><input v-model="formDryRun" type="checkbox" /> {{ t('retention.editor.dryRun') }}</label>
          <label class="flex items-center gap-2"><input v-model="formExcludeWatchlist" type="checkbox" /> {{ t('retention.editor.excludeWatchlist') }}</label>
          <label class="flex items-center gap-2"><input v-model="formRespectSeeding" type="checkbox" /> {{ t('retention.editor.respectSeeding') }}</label>
          <label class="flex items-center gap-2"><input v-model="formAddExclusion" type="checkbox" /> {{ t('retention.editor.addExclusion') }}</label>
          <label class="flex items-center gap-2"><input v-model="formKeepUnmonitored" type="checkbox" /> {{ t('retention.editor.keepUnmonitored') }}</label>
        </div>

        <div class="flex items-center justify-end gap-2 pt-2 border-t border-border">
          <button
            type="button"
            class="rounded-ui border border-border bg-card px-3 py-1.5 text-xs font-medium text-fg cursor-pointer"
            @click="editorOpen = false"
          >
            {{ t('retention.editor.cancel') }}
          </button>
          <button
            type="submit"
            :disabled="saving"
            class="rounded-ui bg-accent px-3 py-1.5 text-xs font-semibold text-accent-fg cursor-pointer disabled:opacity-50"
          >
            {{ t('retention.editor.save') }}
          </button>
        </div>
      </form>
    </ArchitecturalModal>

    <ConfirmModal
      :open="confirmDeleteRule !== null"
      title="Delete Retention Rule"
      :message="confirmDeleteRule ? `Delete '${confirmDeleteRule.name}'? Staged candidates for this rule will be removed.` : ''"
      confirm-label="Delete"
      danger
      @close="confirmDeleteRule = null"
      @confirm="confirmDeleteRule && handleDelete(confirmDeleteRule)"
    />

    <ConfirmModal
      :open="confirmExecuteOpen"
      title="Run Retention Execution"
      message="Execute due Leaving Soon actions now? Active streams, recent in-progress playback, and protected seeding hardlinks are skipped automatically."
      confirm-label="Run Execution"
      danger
      :busy="runningJob === 'execute'"
      @close="confirmExecuteOpen = false"
      @confirm="confirmExecuteOpen = false; handleRunJob('execute')"
    />
  </div>
</template>

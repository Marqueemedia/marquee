<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { AlertTriangle, ArrowRight, Loader2, RefreshCw } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import type { LibraryResponse } from '@/api/libraries';
import type { MediaType } from '@/api/media';
import {
  applyRoutingReconcile,
  previewRoutingReconcile,
  type MoveCollisionActionBody,
  type ReconcileApplyItemBody,
  type ReconcileItemPreviewResponse,
} from '@/api/routing';
import { updateTarget } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';

interface ReconcileRowState {
  selected: boolean;
  resolution: 'keep_both' | 'replace_existing' | 'pin';
  replaceTargetId: string;
  customLabel: string;
  moveFiles: boolean;
}

const props = defineProps<{
  libraries: LibraryResponse[];
  canManage: boolean;
  canDelete: boolean;
}>();

const emit = defineEmits<{
  countChange: [count: number];
  feedback: [message: string];
  error: [message: string];
}>();

const auth = useAuthStore();
const jobsStore = useJobsStore();

const filterMediaType = ref<'' | MediaType>('');
const filterLibraryId = ref('');
const includePinned = ref(false);
const loading = ref(false);
const items = ref<ReconcileItemPreviewResponse[]>([]);
const rows = ref<Record<string, ReconcileRowState>>({});
const applying = ref(false);
const moveFilesOnDisk = ref(!auth.readOnlyMode);
const confirmApplyOpen = ref(false);
const confirmApplyError = ref<string | null>(null);

watch(
  () => auth.readOnlyMode,
  (isRo) => {
    if (isRo) moveFilesOnDisk.value = false;
  },
);

const effectiveMoveFiles = computed(() => !auth.readOnlyMode && moveFilesOnDisk.value);

const selectedItems = computed(() =>
  items.value.filter((item) => rows.value[String(item.version_target_id)]?.selected),
);

const reconcileSummary = computed(() => {
  let moves = 0;
  let replacements = 0;
  let pins = 0;
  for (const item of selectedItems.value) {
    const row = rows.value[String(item.version_target_id)];
    if (!row) continue;
    if (row.resolution === 'pin') {
      pins += 1;
    } else {
      moves += 1;
      if (item.collision.level !== 'none' && row.resolution === 'replace_existing' && row.replaceTargetId) {
        replacements += 1;
      }
    }
  }
  return { moves, replacements, pins };
});

const confirmApplyMessage = computed(() => {
  const { moves, replacements, pins } = reconcileSummary.value;
  const parts: string[] = [];
  if (moves > 0) {
    parts.push(
      `move ${moves} target(s) (${effectiveMoveFiles.value ? 'moving files on disk' : 'database-only, leaving files in place'})`,
    );
  }
  if (replacements > 0) {
    parts.push(`replace and remove ${replacements} existing sibling target(s)`);
  }
  if (pins > 0) {
    parts.push(`pin ${pins} target(s) in their current library`);
  }
  return `Apply batch reconciliation to ${parts.join(', ')}?`;
});

function openConfirmApply(): void {
  if (selectedItems.value.length === 0) return;
  confirmApplyError.value = null;
  confirmApplyOpen.value = true;
}

function closeConfirmApply(): void {
  confirmApplyOpen.value = false;
  confirmApplyError.value = null;
}

async function loadPreview(): Promise<void> {
  if (!props.canManage) return;
  loading.value = true;
  emit('error', '');
  try {
    const res = await previewRoutingReconcile({
      library_id: filterLibraryId.value || undefined,
      media_type: filterMediaType.value || undefined,
      include_pinned: includePinned.value || undefined,
    });
    items.value = res;
    emit('countChange', res.length);
    const nextRows: Record<string, ReconcileRowState> = {};
    for (const item of res) {
      const id = String(item.version_target_id);
      nextRows[id] = {
        selected: item.collision.level === 'none',
        resolution: 'keep_both',
        replaceTargetId: item.existing_siblings[0]
          ? String(item.existing_siblings[0].version_target_id)
          : '',
        customLabel: item.suggested_label ?? item.dest_library_name,
        moveFiles: true,
      };
    }
    rows.value = nextRows;
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to preview reconciliation.');
  } finally {
    loading.value = false;
  }
}

async function applySelected(): Promise<void> {
  if (selectedItems.value.length === 0) return;
  applying.value = true;
  emit('error', '');
  emit('feedback', '');
  try {
    const movePayload: ReconcileApplyItemBody[] = [];
    let pinnedCount = 0;

    for (const item of selectedItems.value) {
      const row = rows.value[String(item.version_target_id)];
      if (!row) continue;

      if (row.resolution === 'pin') {
        await updateTarget(String(item.version_target_id), { routing_mode: 'pinned' });
        pinnedCount += 1;
        continue;
      }

      let collision_action: MoveCollisionActionBody = { action: 'fail' };
      if (item.collision.level !== 'none') {
        if (row.resolution === 'replace_existing' && row.replaceTargetId) {
          collision_action = {
            action: 'replace_existing',
            replace_target_id: row.replaceTargetId,
          };
        } else {
          collision_action = { action: 'keep_both' };
        }
      }

      movePayload.push({
        version_target_id: String(item.version_target_id),
        dest_library_id: String(item.dest_library_id),
        dest_root_folder_id: String(item.dest_root_folder_id),
        dest_folder_path: item.suggested_folder_path ?? null,
        new_label: row.customLabel.trim() || item.suggested_label || null,
        routed_by_rule_id: String(item.matched_rule_id),
        collision_action,
        move_files: effectiveMoveFiles.value,
      });
    }

    if (movePayload.length > 0) {
      const job = await applyRoutingReconcile({ items: movePayload });
      jobsStore.track(String(job.job_id), job.kind);
    }

    const parts: string[] = [];
    if (movePayload.length > 0) parts.push(`Queued reconciliation for ${movePayload.length} target(s).`);
    if (pinnedCount > 0) parts.push(`Pinned ${pinnedCount} target(s) in place.`);
    closeConfirmApply();
    emit('feedback', parts.join(' '));
    await loadPreview();
  } catch (err) {
    confirmApplyError.value =
      err instanceof ApiClientError ? err.message : 'Failed to apply reconciliation.';
  } finally {
    applying.value = false;
  }
}

onMounted(() => {
  void loadPreview();
});
</script>

<template>
  <section class="space-y-4">
    <div class="flex flex-wrap items-end justify-between gap-3 border border-border bg-card rounded-ui p-3.5">
      <div class="flex flex-wrap items-end gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Media Type</span>
          <select v-model="filterMediaType" class="field text-base sm:text-sm">
            <option value="">All</option>
            <option value="movie">Movies</option>
            <option value="series">TV Series</option>
            <option value="anime">Anime</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Current Library</span>
          <select v-model="filterLibraryId" class="field text-base sm:text-sm">
            <option value="">All Libraries</option>
            <option v-for="lib in libraries" :key="String(lib.id)" :value="String(lib.id)">
              {{ lib.name }}
            </option>
          </select>
        </label>
        <button type="button" class="btn" :disabled="loading || !canManage" @click="loadPreview">
          <Loader2 v-if="loading" class="h-4 w-4 animate-spin" />
          <RefreshCw v-else class="h-4 w-4" />
          <span>Scan Diff</span>
        </button>
        <label class="inline-flex items-center gap-2 text-xs text-fg pb-2 cursor-pointer">
          <input
            v-model="includePinned"
            type="checkbox"
            class="accent-[var(--accent)]"
            :disabled="loading || !canManage"
            @change="loadPreview"
          />
          <span>Include pinned</span>
        </label>
      </div>

      <div v-if="canManage" class="flex flex-wrap items-center gap-3">
        <label
          class="inline-flex items-center gap-2 text-xs text-fg"
          :class="auth.readOnlyMode ? 'opacity-60 cursor-not-allowed' : 'cursor-pointer'"
        >
          <input
            v-model="moveFilesOnDisk"
            type="checkbox"
            class="accent-[var(--accent)]"
            :disabled="auth.readOnlyMode"
          />
          <span>
            Move files on disk
            <span v-if="auth.readOnlyMode" class="text-warn font-mono">(Safe Mode: DB-only)</span>
          </span>
        </label>
        <button
          type="button"
          class="btn btn-primary"
          :disabled="selectedItems.length === 0 || applying"
          @click="openConfirmApply"
        >
          <Loader2 v-if="applying" class="h-4 w-4 animate-spin" />
          <span>Apply Selected ({{ selectedItems.length }})</span>
        </button>
      </div>
      <span v-else class="text-xs font-mono text-muted">
        Requires library.manage permission to preview or apply routing reconciliation.
      </span>
    </div>

    <div
      v-if="!canManage"
      class="border border-border bg-card rounded-ui p-8 text-center text-sm text-muted"
    >
      Routing reconciliation preview requires the <code class="font-mono">library.manage</code> permission.
    </div>

    <div v-else-if="loading" class="py-10 text-center text-sm text-muted">
      <Loader2 class="h-5 w-5 animate-spin inline-block mr-2" />
      Evaluating non-pinned targets against routing rules…
    </div>

    <div
      v-else-if="items.length === 0"
      class="border border-border bg-card rounded-ui p-8 text-center text-sm text-muted space-y-1.5"
    >
      <p>
        {{
          includePinned
            ? 'All version targets already match their winning library routing rules.'
            : 'All auto-routed version targets already match their winning library routing rules.'
        }}
      </p>
      <p v-if="!includePinned" class="text-xs text-subtle">
        Targets with manual (Pinned) routing are skipped by default — enable <strong class="text-fg">Include pinned</strong> above to inspect them too.
      </p>
    </div>

    <div v-else class="space-y-2.5">
      <article
        v-for="item in items"
        :key="String(item.version_target_id)"
        class="border border-border bg-card rounded-ui p-3.5 space-y-2.5"
      >
        <div class="flex flex-wrap items-start justify-between gap-3">
          <label class="flex items-start gap-2.5 cursor-pointer min-w-0 flex-1">
            <input
              v-if="rows[String(item.version_target_id)]"
              v-model="rows[String(item.version_target_id)]!.selected"
              type="checkbox"
              class="mt-1 accent-[var(--accent)]"
            />
            <div class="min-w-0">
              <div class="flex flex-wrap items-center gap-2">
                <span class="text-sm font-semibold text-fg">
                  {{ item.title }}
                  <span v-if="item.year" class="text-muted font-normal">({{ item.year }})</span>
                </span>
                <span class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg rounded-chip">
                  {{ item.current_label }}
                </span>
                <span
                  v-if="item.routing_mode === 'pinned'"
                  class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip"
                >
                  Pinned
                </span>
                <span v-if="item.total_size_bytes > 0" class="font-mono text-[11px] text-muted">
                  {{ formatBytes(item.total_size_bytes) }}
                </span>
                <span
                  v-if="item.collision.level !== 'none'"
                  class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip"
                >
                  <AlertTriangle class="h-3 w-3" />
                  <span>Sibling Exists</span>
                </span>
              </div>
              <div class="flex flex-wrap items-center gap-1.5 text-xs text-muted mt-1">
                <span>{{ item.current_library_name }}</span>
                <ArrowRight class="h-3 w-3 text-accent" />
                <span class="text-accent font-medium">{{ item.dest_library_name }}</span>
                <span class="text-subtle">· Rule: {{ item.matched_rule_name }}</span>
              </div>
            </div>
          </label>

          <div v-if="rows[String(item.version_target_id)]" class="flex flex-wrap items-center gap-2 min-w-0">
            <select
              v-model="rows[String(item.version_target_id)]!.resolution" aria-label="Collision resolution"
              class="field !w-auto max-w-full min-w-0 text-base sm:text-xs py-1"
            >
              <option value="keep_both">
                {{ item.collision.level === 'none' ? 'Move to Destination' : 'Keep Both (Disambiguate)' }}
              </option>
              <option
                v-if="item.collision.level !== 'none' && canDelete && !auth.readOnlyMode && item.existing_siblings.length > 0"
                value="replace_existing"
              >
                Replace Existing Sibling
              </option>
              <option value="pin">Skip &amp; Pin in Current Library</option>
            </select>

            <input
              v-if="rows[String(item.version_target_id)]!.resolution === 'keep_both'" aria-label="New version label for kept copy"
              v-model="rows[String(item.version_target_id)]!.customLabel"
              type="text"
              class="field !w-36 text-base sm:text-xs py-1"
              placeholder="Version label"
            />
          </div>
        </div>
      </article>
    </div>

    <ConfirmModal
      :open="confirmApplyOpen"
      title="Confirm Batch Routing Reconciliation"
      :message="confirmApplyMessage"
      confirm-label="Apply Reconciliation"
      :danger="reconcileSummary.replacements > 0 || effectiveMoveFiles"
      :busy="applying"
      :error="confirmApplyError"
      @close="closeConfirmApply"
      @confirm="applySelected"
    />
  </section>
</template>

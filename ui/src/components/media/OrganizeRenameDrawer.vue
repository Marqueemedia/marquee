<script setup lang="ts">
/**
 * Preview-and-apply drawer for renaming/organizing a target's files on disk.
 */
import { computed, ref, watch } from 'vue';
import { ArrowRight, CheckCircle2, FolderSync, Loader2, ShieldAlert } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import SlideOverInspector from '@/components/primitives/SlideOverInspector.vue';
import {
  applyOrganize,
  previewOrganize,
  type OrganizePreviewItemResponse,
} from '@/api/mediaManagement';
import { ApiClientError } from '@/lib/api';
import { useSseEvent } from '@/composables/useSseEvent';
import { useJobsStore } from '@/stores/jobs';

export interface OrganizeTargetScope {
  id: string;
  label: string;
}

interface ScopedPreviewItem extends OrganizePreviewItemResponse {
  targetId: string;
  targetLabel: string;
}

const props = withDefaults(
  defineProps<{
    open: boolean;
    targets: OrganizeTargetScope[];
    mediaItemId?: string | null;
    subtitle?: string | null;
    readOnlyMode?: boolean;
  }>(),
  {
    mediaItemId: null,
    subtitle: null,
    readOnlyMode: false,
  },
);

const emit = defineEmits<{
  close: [];
  applied: [jobIds: string[]];
}>();

const jobsStore = useJobsStore();
const loading = ref(false);
const applying = ref(false);
const queued = ref(false);
const pendingJobIds = ref<string[]>([]);
const queuedTargetIds = ref<Set<string>>(new Set());
const error = ref('');
const feedback = ref('');
const confirmApplyOpen = ref(false);
const confirmApplyError = ref<string | null>(null);
const items = ref<ScopedPreviewItem[]>([]);
let previewSeq = 0;

const multiTarget = computed(() => props.targets.length > 1);
const changedItems = computed(() => items.value.filter((i) => i.changed));
const unchangedCount = computed(() => items.value.length - changedItems.value.length);
const changedTargetIds = computed(() => [...new Set(changedItems.value.map((i) => i.targetId))]);

const resolvedSubtitle = computed(() => {
  if (props.subtitle) return props.subtitle;
  if (multiTarget.value) return `${props.targets.length} Version Targets`;
  return props.targets[0]?.label || 'Version Target';
});

async function loadPreview(postCompleteMessage?: string): Promise<void> {
  if (!props.open || props.targets.length === 0) return;
  const seq = ++previewSeq;
  loading.value = true;
  error.value = '';
  queued.value = false;
  queuedTargetIds.value = new Set();
  feedback.value = postCompleteMessage ?? '';
  try {
    const groups = await Promise.all(
      props.targets.map(async (target) => {
        const list = await previewOrganize(target.id);
        return list.map((item) => ({
          ...item,
          targetId: target.id,
          targetLabel: target.label,
        }));
      }),
    );
    if (seq !== previewSeq || !props.open) return;
    items.value = groups.flat();
  } catch (err) {
    if (seq !== previewSeq || !props.open) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to preview rename plan.';
  } finally {
    if (seq === previewSeq) {
      loading.value = false;
    }
  }
}

watch(
  () => (props.open ? props.targets.map((t) => t.id).join(',') : ''),
  (openKey) => {
    if (openKey) {
      pendingJobIds.value = [];
      void loadPreview();
    } else {
      queued.value = false;
      pendingJobIds.value = [];
      feedback.value = '';
      confirmApplyOpen.value = false;
      confirmApplyError.value = null;
    }
  },
  { immediate: true },
);

useSseEvent('media.updated', (ev) => {
  if (!props.open || ev.reason !== 'media.organized') return;
  if (props.mediaItemId && ev.media_item_id && String(ev.media_item_id) !== String(props.mediaItemId)) {
    return;
  }
  pendingJobIds.value = [];
  void loadPreview('Rename complete. Preview updated.');
});

useSseEvent('job.completed', (ev) => {
  if (!props.open || !pendingJobIds.value.includes(String(ev.job_id))) return;
  pendingJobIds.value = pendingJobIds.value.filter((id) => id !== String(ev.job_id));
  if (pendingJobIds.value.length === 0) {
    void loadPreview('Rename job completed. Preview updated.');
  }
});

useSseEvent('job.failed', (ev) => {
  if (!props.open || !pendingJobIds.value.includes(String(ev.job_id))) return;
  pendingJobIds.value = pendingJobIds.value.filter((id) => id !== String(ev.job_id));
  if (pendingJobIds.value.length === 0) {
    queued.value = false;
  }
  feedback.value = '';
  error.value = ev.error ? `Rename job failed: ${ev.error}` : 'Rename job failed.';
});

function requestApply(): void {
  if (props.readOnlyMode || queued.value || applying.value || changedTargetIds.value.length === 0) return;
  confirmApplyError.value = null;
  confirmApplyOpen.value = true;
}

async function handleApply(): Promise<void> {
  if (props.readOnlyMode || queued.value || applying.value || changedTargetIds.value.length === 0) return;
  const remainingTargetIds = changedTargetIds.value.filter((id) => !queuedTargetIds.value.has(id));
  if (remainingTargetIds.length === 0) {
    confirmApplyOpen.value = false;
    queued.value = true;
    return;
  }
  applying.value = true;
  confirmApplyError.value = null;
  error.value = '';
  feedback.value = '';
  const newlyQueuedJobIds: string[] = [];
  let failedErr: unknown = null;
  try {
    for (const id of remainingTargetIds) {
      try {
        const res = await applyOrganize(id);
        const jid = String(res.job_id);
        jobsStore.track(jid, 'media.organize');
        newlyQueuedJobIds.push(jid);
        queuedTargetIds.value.add(id);
      } catch (err) {
        failedErr = err;
        break;
      }
    }
    if (newlyQueuedJobIds.length > 0) {
      pendingJobIds.value = [...pendingJobIds.value, ...newlyQueuedJobIds];
      emit('applied', newlyQueuedJobIds);
    }
    if (failedErr) {
      const msg = failedErr instanceof ApiClientError ? failedErr.message : 'Failed to queue organize job.';
      const fullMsg =
        newlyQueuedJobIds.length > 0
          ? `Queued ${newlyQueuedJobIds.length} rename job(s), then failed: ${msg}`
          : msg;
      confirmApplyError.value = fullMsg;
      error.value = fullMsg;
    } else {
      confirmApplyOpen.value = false;
      queued.value = true;
      if (pendingJobIds.value.length === 1) {
        feedback.value = `Rename job queued (#${pendingJobIds.value[0]}). Files will update automatically on completion.`;
      } else {
        const ids = pendingJobIds.value.map((jid) => `#${jid}`).join(', ');
        feedback.value = `${pendingJobIds.value.length} rename jobs queued (${ids}). Files will update automatically on completion.`;
      }
    }
  } finally {
    applying.value = false;
  }
}
</script>

<template>
  <SlideOverInspector
    :open="open"
    title="Organize & Rename Preview"
    :subtitle="resolvedSubtitle"
    mode="overlay"
    :busy="applying"
    width-class="sm:w-[540px]"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <div
        v-if="readOnlyMode"
        class="flex items-start gap-2 border border-warn/40 bg-warn-soft text-warn p-3 rounded-ui text-xs"
      >
        <ShieldAlert class="h-4 w-4 shrink-0 mt-0.5" />
        <span>
          Read-Only Safe Mode is active. You can inspect the proposed paths below, but applying renames is disabled.
        </span>
      </div>

      <div v-if="loading" class="py-10 flex flex-col items-center justify-center gap-2 text-muted">
        <Loader2 class="h-5 w-5 animate-spin text-accent" />
        <span class="font-mono text-xs">Computing rename diff…</span>
      </div>

      <p v-else-if="error" class="alert alert-err" role="alert">{{ error }}</p>

      <template v-else>
        <div
          v-if="feedback"
          class="flex items-start gap-2 border border-ok/40 bg-ok-soft text-ok p-3 rounded-ui text-xs"
        >
          <CheckCircle2 class="h-4 w-4 shrink-0 mt-0.5" />
          <span>{{ feedback }}</span>
        </div>

        <div class="border border-border bg-obi px-3 py-2 rounded-ui font-mono text-xs text-muted tabular-nums">
          <strong class="text-fg">{{ changedItems.length }}</strong> to rename ·
          <strong class="text-fg">{{ unchangedCount }}</strong> already compliant
        </div>

        <div
          v-if="items.length === 0"
          class="border border-dashed border-border rounded-ui py-8 text-center text-xs text-muted"
        >
          No owned files found for {{ multiTarget ? 'these version targets' : 'this target' }}.
        </div>

        <div
          v-else-if="changedItems.length === 0"
          class="border border-border bg-bg rounded-ui p-4 text-center text-xs text-ok font-mono"
        >
          All {{ items.length }} file(s) already match the configured naming scheme.
        </div>

        <div v-else class="space-y-2.5">
          <div
            v-for="item in changedItems"
            :key="`${item.targetId}-${String(item.media_file_id)}`"
            class="border border-border bg-bg rounded-ui p-3 space-y-1.5 font-mono text-xs min-w-0"
          >
            <div v-if="multiTarget" class="flex items-center">
              <span class="px-1.5 py-0.5 text-[10px] border border-border bg-obi text-fg rounded-chip">
                {{ item.targetLabel }}
              </span>
            </div>
            <div class="text-muted break-all line-through decoration-err/60">
              {{ item.current_relative_path }}
            </div>
            <div class="flex items-start gap-1.5 text-ok break-all">
              <ArrowRight class="h-3.5 w-3.5 shrink-0 mt-0.5" />
              <span>{{ item.proposed_relative_path }}</span>
            </div>
          </div>
        </div>
      </template>
    </div>

    <template #footer>
      <div class="flex items-center justify-end gap-2">
        <button type="button" class="btn" :disabled="applying" @click="emit('close')">
          Close
        </button>
        <button
          type="button"
          class="btn btn-primary"
          :disabled="applying || loading || queued || readOnlyMode || changedItems.length === 0"
          @click="requestApply"
        >
          <Loader2 v-if="applying || queued" class="h-3.5 w-3.5 animate-spin" />
          <FolderSync v-else class="h-3.5 w-3.5" />
          <span>{{ queued ? 'Rename Queued…' : `Apply Rename (${changedItems.length})` }}</span>
        </button>
      </div>
    </template>
  </SlideOverInspector>

  <ConfirmModal
    :open="confirmApplyOpen"
    title="Apply File Renames?"
    :message="`Rename and move ${changedItems.length} file(s) on disk for ${resolvedSubtitle} according to the previewed paths?`"
    :confirm-label="`Apply Rename (${changedItems.length})`"
    :busy="applying"
    :error="confirmApplyError"
    @close="confirmApplyOpen = false; confirmApplyError = null"
    @confirm="handleApply"
  />
</template>

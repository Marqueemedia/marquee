<script setup lang="ts">
/**
 * Confirmation modal to stop/terminate an active playback stream via Tracearr or Tautulli.
 *
 * Requires `queue.manage`. Sends an optional message displayed to the viewer's player client.
 */
import { ref, watch } from 'vue';
import { Loader2, StopCircle } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { terminateActivityStream, type MonitorStreamEntry } from '@/api/activity';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  open: boolean;
  target: MonitorStreamEntry | null;
}>();

const emit = defineEmits<{
  close: [];
  terminated: [message: string];
}>();

const reason = ref('');
const busy = ref(false);
const error = ref('');

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      reason.value = '';
      error.value = '';
    }
  },
);

async function submit(): Promise<void> {
  if (!props.target) return;
  busy.value = true;
  error.value = '';
  try {
    const res = await terminateActivityStream({
      monitor_id: String(props.target.monitor_id),
      stream_id: props.target.stream_id,
      reason: reason.value.trim() || null,
    });
    if (!res.success) {
      error.value = res.message || 'Upstream monitor reported stream stop failed.';
      return;
    }
    emit(
      'terminated',
      res.message || `Stopped ${props.target.full_title} for ${props.target.username}.`,
    );
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to stop stream.';
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Stop Active Stream"
    subtitle="Disconnect this viewer session on the connected media server."
    size="sm"
    :busy="busy"
    @close="emit('close')"
  >
    <div v-if="target" class="space-y-4">
      <div class="rounded-ui border border-border bg-bg p-3 text-xs space-y-1">
        <div class="font-semibold text-fg">{{ target.full_title }}</div>
        <div class="text-muted">
          {{ target.username }}
          <span v-if="target.player"> · {{ target.player }}</span>
          <span> · {{ target.monitor_name }}</span>
        </div>
      </div>

      <label class="block space-y-1">
        <span class="micro-label">Message to Viewer (Optional)</span>
        <input
          v-model="reason"
          type="text"
          maxlength="250"
          class="field text-base sm:text-sm"
          placeholder="Server maintenance starting shortly."
        />
      </label>

      <p v-if="error" role="alert" class="alert alert-err">{{ error }}</p>
    </div>

    <template #footer>
      <div class="flex justify-end gap-2">
        <button type="button" class="btn btn-sm" :disabled="busy" @click="emit('close')">
          Cancel
        </button>
        <button
          type="button"
          class="btn btn-sm bg-err text-white border-err hover:opacity-90"
          :disabled="busy"
          @click="submit"
        >
          <Loader2 v-if="busy" class="h-3.5 w-3.5 animate-spin" />
          <StopCircle v-else class="h-3.5 w-3.5" />
          <span>Stop Stream</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>

<script setup lang="ts">
/**
 * Grab/delayed/status action cell for evaluated releases in the picker.
 */
import { AlertTriangle, Check, Clock, Download, Loader2 } from 'lucide-vue-next';
import type { EvaluatedReleaseResponse } from '@/api/acquisition';
import { releaseKey, type GrabStatusEntry } from './useInteractiveSearch';

const props = defineProps<{
  release: EvaluatedReleaseResponse;
  status?: GrabStatusEntry;
  grabbingKey: string | null;
  canGrab: boolean;
  disabledReason?: string;
  compact?: boolean;
}>();

const emit = defineEmits<{
  grab: [rel: EvaluatedReleaseResponse, bypassDelay: boolean];
}>();

const key = () => releaseKey(props.release);
</script>

<template>
  <template v-if="compact">
    <span
      v-if="status"
      class="font-mono text-xs"
      :class="
        status.outcome === 'error'
          ? 'text-err'
          : status.outcome === 'delayed'
            ? 'text-warn'
            : 'text-ok'
      "
    >
      {{ status.message }}
    </span>
    <button
      v-if="!status || status.outcome === 'error'"
      type="button"
      class="btn btn-sm"
      :class="release.accepted ? 'btn-primary' : ''"
      :disabled="Boolean(grabbingKey) || !canGrab"
      :title="!canGrab ? (disabledReason || 'Requires queue.manage permission') : undefined"
      @click="emit('grab', release, true)"
    >
      <Loader2 v-if="grabbingKey === key()" class="h-3.5 w-3.5 animate-spin" />
      <Download v-else class="h-3.5 w-3.5" />
      <span>
        {{ status?.outcome === 'error' ? 'Retry' : release.accepted ? 'Grab' : 'Override' }}
      </span>
    </button>
  </template>

  <template v-else>
    <div
      v-if="status && status.outcome !== 'error'"
      class="inline-flex items-center gap-1 font-mono text-[11px]"
    >
      <Check v-if="status.outcome === 'grabbed'" class="h-3.5 w-3.5 text-ok" />
      <Clock v-else class="h-3.5 w-3.5 text-warn" />
      <span :class="status.outcome === 'grabbed' ? 'text-ok' : 'text-warn'">
        {{ status.message }}
      </span>
    </div>
    <div v-else class="inline-flex flex-col items-end gap-1">
      <div
        v-if="status?.outcome === 'error'"
        class="inline-flex items-center gap-1 font-mono text-[11px] text-err max-w-[16rem] whitespace-normal text-right"
      >
        <AlertTriangle class="h-3.5 w-3.5 shrink-0" />
        <span>{{ status.message }}</span>
      </div>
      <button
        type="button"
        class="btn btn-sm"
        :class="release.accepted ? 'btn-primary' : ''"
        :disabled="Boolean(grabbingKey) || !canGrab"
        :title="!canGrab ? (disabledReason || 'Requires queue.manage permission') : undefined"
        @click="emit('grab', release, true)"
      >
        <Loader2 v-if="grabbingKey === key()" class="h-3.5 w-3.5 animate-spin" />
        <Download v-else class="h-3.5 w-3.5" />
        <span>
          {{ status?.outcome === 'error' ? 'Retry' : release.accepted ? 'Grab' : 'Override' }}
        </span>
      </button>
    </div>
  </template>
</template>

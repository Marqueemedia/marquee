<script setup lang="ts">
import { Clock, Download, X, Zap } from 'lucide-vue-next';
import type { PendingDelayedGrabResponse, QueueEntryResponse } from '@/api/acquisition';

defineProps<{
  queueEntries: QueueEntryResponse[];
  delayedGrabs: PendingDelayedGrabResponse[];
  canGrab: boolean;
}>();

const emit = defineEmits<{
  grabDelayedNow: [delayedGrabId: string];
  cancelDelayedGrab: [delayedGrabId: string];
  removeQueueEntry: [payload: { clientId: string; externalId: string; blocklist: boolean }];
}>();
</script>

<template>
  <div
    v-if="queueEntries.length > 0 || delayedGrabs.length > 0"
    class="space-y-1.5 border border-border bg-card rounded-ui p-2.5 text-xs"
  >
    <div
      v-for="entry in queueEntries"
      :key="`${entry.item.client_id}-${entry.item.external_id}`"
      class="flex flex-wrap items-center justify-between gap-2"
    >
      <div class="flex items-center gap-2 min-w-0">
        <Download class="h-3.5 w-3.5 shrink-0 text-accent" />
        <span class="font-medium text-fg truncate">{{ entry.item.title }}</span>
        <span class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip shrink-0">
          {{
            entry.tracked_download?.state === 'needs_manual_import'
              ? 'Manual Import'
              : entry.item.is_stalled
                ? 'Stalled'
                : `${Math.round(entry.item.progress_pct ?? 0)}%`
          }}
        </span>
      </div>
      <div v-if="canGrab" class="flex items-center gap-1 shrink-0">
        <button
          type="button"
          class="btn btn-sm text-muted hover:text-err"
          title="Remove from download queue"
          @click="
            emit('removeQueueEntry', {
              clientId: entry.item.client_id,
              externalId: entry.item.external_id,
              blocklist: false,
            })
          "
        >
          <X class="h-3 w-3" />
          <span>Cancel</span>
        </button>
        <button
          type="button"
          class="btn btn-sm text-err hover:bg-err-soft"
          title="Remove and blocklist release"
          @click="
            emit('removeQueueEntry', {
              clientId: entry.item.client_id,
              externalId: entry.item.external_id,
              blocklist: true,
            })
          "
        >
          <span>Blocklist</span>
        </button>
      </div>
    </div>

    <div
      v-for="dg in delayedGrabs"
      :key="String(dg.id)"
      class="flex flex-wrap items-center justify-between gap-2"
    >
      <div class="flex items-center gap-2 min-w-0">
        <Clock class="h-3.5 w-3.5 shrink-0 text-warn" />
        <span class="font-medium text-fg truncate">{{ dg.release_title }}</span>
        <span class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip shrink-0">
          Delayed
        </span>
      </div>
      <div v-if="canGrab" class="flex items-center gap-1 shrink-0">
        <button
          type="button"
          class="btn btn-sm btn-primary"
          @click="emit('grabDelayedNow', String(dg.id))"
        >
          <Zap class="h-3 w-3" />
          <span>Grab Now</span>
        </button>
        <button
          type="button"
          class="btn btn-sm text-muted hover:text-err"
          @click="emit('cancelDelayedGrab', String(dg.id))"
        >
          <X class="h-3 w-3" />
          <span>Cancel</span>
        </button>
      </div>
    </div>
  </div>
</template>

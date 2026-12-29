<script setup lang="ts">
/**
 * Pending delayed grabs tab with Grab Now and Cancel actions.
 */
import { Clock, Trash2, Zap } from 'lucide-vue-next';
import type { PendingDelayedGrabResponse } from '@/api/acquisition';
import { formatRelative } from '@/lib/format';

defineProps<{
  items: PendingDelayedGrabResponse[];
  loading: boolean;
  canManage: boolean;
  canManageQueue: boolean;
  busyId: string | null;
  page: number;
  totalPages: number;
}>();

const emit = defineEmits<{
  grab: [id: string];
  cancel: [id: string];
  'update:page': [page: number];
}>();
</script>

<template>
  <section class="space-y-2.5">
    <div
      v-if="!loading && items.length === 0"
      class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
    >
      No pending delayed grabs.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="item in items"
        :key="String(item.id)"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 min-w-0"
      >
        <div class="min-w-0 flex-1 space-y-1">
          <div class="font-mono text-xs text-fg break-all">{{ item.release_title }}</div>
          <div class="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-muted tabular-nums">
            <span class="inline-flex items-center gap-1 text-warn">
              <Clock class="h-3 w-3" />
              Grab {{ formatRelative(item.grab_after_at) }}
            </span>
            <span v-if="item.quality">{{ item.quality }}</span>
            <span v-if="item.custom_format_score != null">CF {{ item.custom_format_score }}</span>
            <span>{{ item.reason }}</span>
          </div>
        </div>
        <div v-if="canManageQueue" class="flex items-center gap-1.5 shrink-0">
          <button
            v-if="canManage"
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="busyId === String(item.id)"
            @click="emit('grab', String(item.id))"
          >
            <Zap class="h-3.5 w-3.5" />
            <span>Grab Now</span>
          </button>
          <button
            type="button"
            class="btn btn-sm text-err"
            aria-label="Cancel delayed grab"
            title="Cancel delayed grab"
            :disabled="busyId === String(item.id)"
            @click="emit('cancel', String(item.id))"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
    <div v-if="totalPages > 1" class="mt-3 flex items-center justify-between text-xs font-mono text-muted">
      <button type="button" class="btn btn-sm" :disabled="page <= 1 || loading" @click="emit('update:page', page - 1)">
        Previous
      </button>
      <span class="tabular-nums">Page {{ page }} / {{ totalPages }}</span>
      <button
        type="button"
        class="btn btn-sm"
        :disabled="page >= totalPages || loading"
        @click="emit('update:page', page + 1)"
      >
        Next
      </button>
    </div>
  </section>
</template>

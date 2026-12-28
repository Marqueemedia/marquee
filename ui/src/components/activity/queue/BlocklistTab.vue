<script setup lang="ts">
/**
 * Blocklisted releases management tab inside QueueView.
 */
import { Trash2 } from 'lucide-vue-next';
import type { BlocklistEntryResponse } from '@/api/acquisition';
import { formatRelative } from '@/lib/format';

defineProps<{
  items: BlocklistEntryResponse[];
  loading: boolean;
  canManageQueue: boolean;
  busyId: string | null;
  page: number;
  totalPages: number;
}>();

const emit = defineEmits<{
  clearAll: [];
  remove: [id: string];
  'update:page': [page: number];
}>();
</script>

<template>
  <section class="space-y-3">
    <div v-if="canManageQueue && items.length > 0" class="flex justify-end">
      <button
        type="button"
        class="btn btn-sm text-err"
        @click="emit('clearAll')"
      >
        <Trash2 class="h-3.5 w-3.5" />
        <span>Clear Blocklist</span>
      </button>
    </div>

    <div
      v-if="!loading && items.length === 0"
      class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
    >
      Blocklist is empty.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="b in items"
        :key="String(b.id)"
        class="p-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-xs min-w-0"
      >
        <div class="min-w-0 flex-1 space-y-1">
          <div class="font-mono text-xs text-fg break-all">{{ b.release_title }}</div>
          <div class="flex flex-wrap items-center gap-x-3 font-mono text-[11px] text-muted">
            <span class="uppercase">{{ b.protocol }}</span>
            <span v-if="b.indexer_name">{{ b.indexer_name }}</span>
            <span class="break-words">{{ b.reason }}</span>
            <span>{{ formatRelative(b.created_at) }}</span>
          </div>
        </div>
        <button
          v-if="canManageQueue"
          type="button"
          class="btn btn-sm text-err shrink-0"
          :disabled="busyId === String(b.id)"
          @click="emit('remove', String(b.id))"
        >
          <Trash2 class="h-3.5 w-3.5" />
          <span>Remove</span>
        </button>
      </div>
    </div>
    <div v-if="totalPages > 1" class="flex items-center justify-between text-xs font-mono text-muted">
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

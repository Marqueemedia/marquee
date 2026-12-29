<script setup lang="ts">
/**
 * Paginated download/import/grab activity history tab inside QueueView.
 */
import { RouterLink } from 'vue-router';
import type { ActivityHistoryResponse } from '@/api/acquisition';
import { formatRelative } from '@/lib/format';

defineProps<{
  items: ActivityHistoryResponse[];
  loading: boolean;
  page: number;
  totalPages: number;
}>();

const emit = defineEmits<{
  'update:page': [page: number];
}>();
</script>

<template>
  <section>
    <div
      v-if="!loading && items.length === 0"
      class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
    >
      No activity history recorded yet.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="ev in items"
        :key="String(ev.id)"
        class="p-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-xs min-w-0"
      >
        <div class="min-w-0 flex-1 space-y-1">
          <div class="flex items-center gap-2 min-w-0">
            <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-fg rounded-chip shrink-0">
              {{ ev.event_type }}
            </span>
            <RouterLink
              v-if="ev.media_item_id"
              :to="`/media/${ev.media_item_id}`"
              class="font-mono text-xs text-fg hover:text-accent break-all"
            >
              {{ ev.source_title }}
            </RouterLink>
            <span v-else class="font-mono text-xs text-fg break-all">{{ ev.source_title }}</span>
          </div>
          <div class="flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-[11px] text-muted tabular-nums">
            <span v-if="ev.quality">{{ ev.quality }}</span>
            <span v-if="ev.custom_format_score != null">CF {{ ev.custom_format_score }}</span>
            <span v-if="ev.indexer_name">{{ ev.indexer_name }}</span>
            <span v-if="ev.download_client_name">{{ ev.download_client_name }}</span>
          </div>
        </div>
        <span class="font-mono text-[11px] tabular-nums text-subtle shrink-0">
          {{ formatRelative(ev.created_at) }}
        </span>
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

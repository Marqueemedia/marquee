<script setup lang="ts">
import { History, Loader2 } from 'lucide-vue-next';
import type { ActivityHistoryResponse } from '@/api/acquisition';
import { formatDateTime } from '@/lib/format';

defineProps<{
  items: ActivityHistoryResponse[];
  total: number;
  hasMore: boolean;
  loadingMore: boolean;
}>();

const emit = defineEmits<{
  loadMore: [];
}>();
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2">
      <div class="flex items-center gap-2">
        <History class="h-3.5 w-3.5 text-accent" />
        <span class="micro-label">
          ACTIVITY HISTORY ({{ total > items.length ? `${items.length} / ${total}` : items.length }})
        </span>
      </div>
    </header>
    <div v-if="items.length === 0" class="px-4 py-6 text-center text-xs font-mono text-muted">
      No grabs, imports, or upgrades recorded for this title yet.
    </div>
    <template v-else>
      <ul class="divide-y divide-border">
        <li
          v-for="ev in items"
          :key="String(ev.id)"
          class="px-4 py-2.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-xs"
        >
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-2">
              <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-fg rounded-chip">
                {{ ev.event_type }}
              </span>
              <span v-if="ev.quality" class="font-mono text-[11px] text-accent">{{ ev.quality }}</span>
              <span v-if="ev.indexer_name" class="font-mono text-[11px] text-muted">{{ ev.indexer_name }}</span>
            </div>
            <div class="font-mono text-[11px] text-fg break-all">{{ ev.source_title }}</div>
          </div>
          <span class="font-mono text-[11px] tabular-nums text-muted shrink-0">
            {{ formatDateTime(ev.created_at) }}
          </span>
        </li>
      </ul>
      <div
        v-if="hasMore"
        class="border-t border-border bg-obi/50 px-4 py-2 text-center"
      >
        <button
          type="button"
          class="btn btn-sm"
          :disabled="loadingMore"
          @click="emit('loadMore')"
        >
          <Loader2 v-if="loadingMore" class="h-3.5 w-3.5 animate-spin" />
          <span>Load more</span>
        </button>
      </div>
    </template>
  </section>
</template>

<script setup lang="ts">
/**
 * Per-title grab, import, and upgrade history panel for MediaDetailView.
 */
import { computed, ref } from 'vue';
import { ChevronDown, ChevronLeft, ChevronRight, History, Loader2 } from 'lucide-vue-next';
import type { ActivityHistoryResponse } from '@/api/acquisition';
import { formatDateTime } from '@/lib/format';

const props = withDefaults(
  defineProps<{
    items: ActivityHistoryResponse[];
    total: number;
    page?: number;
    pageSize?: number;
    hasMore?: boolean;
    loadingMore?: boolean;
  }>(),
  {
    page: 1,
    pageSize: 10,
    hasMore: false,
    loadingMore: false,
  },
);

const emit = defineEmits<{
  changePage: [page: number];
}>();

const expanded = ref(false);

const totalPages = computed(() => Math.max(1, Math.ceil(props.total / Math.max(1, props.pageSize))));
const canGoPrev = computed(() => props.page > 1 && !props.loadingMore);
const canGoNext = computed(() => (props.page < totalPages.value || props.hasMore) && !props.loadingMore);
</script>

<template>
  <section
    data-media-activity-history
    class="border border-border bg-card rounded-ui overflow-hidden"
  >
    <button
      type="button"
      class="w-full flex items-center justify-between gap-2 bg-obi px-4 py-2.5 text-left hover:bg-obi/80 transition-colors cursor-pointer"
      :class="expanded ? 'border-b border-border' : ''"
      :aria-expanded="expanded"
      @click="expanded = !expanded"
    >
      <div class="flex items-center gap-2 min-w-0">
        <History class="h-3.5 w-3.5 text-accent shrink-0" />
        <span class="micro-label">ACTIVITY HISTORY</span>
        <span class="px-1.5 py-0.5 font-mono text-[10px] tabular-nums border border-border bg-card text-muted rounded-chip">
          {{ total }}
        </span>
      </div>
      <div class="flex items-center gap-1.5 text-muted shrink-0">
        <span class="font-mono text-[11px]">{{ expanded ? 'Hide' : 'Show' }}</span>
        <ChevronDown v-if="expanded" class="h-3.5 w-3.5" />
        <ChevronRight v-else class="h-3.5 w-3.5" />
      </div>
    </button>

    <template v-if="expanded">
      <div
        v-if="loadingMore && items.length === 0"
        class="px-4 py-6 flex items-center justify-center gap-2 text-xs font-mono text-muted"
      >
        <Loader2 class="h-3.5 w-3.5 animate-spin" />
        <span>Loading activity…</span>
      </div>

      <div
        v-else-if="items.length === 0"
        class="px-4 py-6 text-center text-xs font-mono text-muted"
      >
        No grabs, imports, or upgrades recorded for this title yet.
      </div>

      <template v-else>
        <ul class="divide-y divide-border" :class="loadingMore ? 'opacity-60' : ''">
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
          v-if="totalPages > 1"
          class="flex items-center justify-between gap-2 border-t border-border bg-obi/50 px-4 py-2"
        >
          <button
            type="button"
            class="btn btn-sm"
            :disabled="!canGoPrev"
            @click="emit('changePage', page - 1)"
          >
            <ChevronLeft class="h-3.5 w-3.5" />
            <span>Previous</span>
          </button>

          <span class="inline-flex items-center gap-1.5 font-mono text-[11px] tabular-nums text-muted">
            <Loader2 v-if="loadingMore" class="h-3 w-3 animate-spin" />
            <span>Page {{ page }} / {{ totalPages }}</span>
          </span>

          <button
            type="button"
            class="btn btn-sm"
            :disabled="!canGoNext"
            @click="emit('changePage', page + 1)"
          >
            <span>Next</span>
            <ChevronRight class="h-3.5 w-3.5" />
          </button>
        </div>
      </template>
    </template>
  </section>
</template>

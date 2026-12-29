<script setup lang="ts">
/**
 * Active downloads queue tab with per-item progress and removal controls.
 */
import { computed, ref } from 'vue';
import { AlertTriangle, FolderInput, Search, Trash2 } from 'lucide-vue-next';
import type { QueueEntryResponse } from '@/api/acquisition';
import { formatBytes, formatDuration, formatSpeed } from '@/lib/format';

const props = defineProps<{
  queueEntries: QueueEntryResponse[];
  loading: boolean;
  canManage: boolean;
  canManageQueue: boolean;
  canManualImport: boolean;
}>();

const emit = defineEmits<{
  manualImport: [entry: QueueEntryResponse];
  remove: [entry: QueueEntryResponse];
}>();

const searchQuery = ref('');
const clientFilter = ref('all');

const clients = computed(() => {
  const map = new Map<string, { id: string; name: string; count: number; speed: number; errors: number }>();
  for (const e of props.queueEntries) {
    const id = e.item.client_id;
    const prev = map.get(id) ?? { id, name: e.item.client_name, count: 0, speed: 0, errors: 0 };
    prev.count += 1;
    prev.speed += e.item.download_speed_bps || 0;
    if (e.item.error_message || e.tracked_download?.state === 'failed') prev.errors += 1;
    map.set(id, prev);
  }
  return Array.from(map.values());
});

const filteredQueue = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  return props.queueEntries.filter((e) => {
    if (clientFilter.value !== 'all' && e.item.client_id !== clientFilter.value) return false;
    if (q && !e.item.title.toLowerCase().includes(q) && !e.item.client_name.toLowerCase().includes(q)) {
      return false;
    }
    return true;
  });
});

function rowBarColor(entry: QueueEntryResponse): string {
  const st = entry.tracked_download?.state;
  if (st === 'failed' || entry.item.status === 'failed' || entry.item.error_message) return 'var(--err)';
  if (st === 'needs_manual_import' || entry.item.is_stalled) return 'var(--warn)';
  if (st === 'imported' || entry.item.status === 'completed' || entry.item.status === 'seeding') return 'var(--ok)';
  return 'var(--accent)';
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2.5">
      <div class="flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          class="px-2.5 py-1 text-xs font-mono border rounded-ui cursor-pointer"
          :class="clientFilter === 'all' ? 'border-border-strong bg-obi text-fg font-semibold' : 'border-border bg-card text-muted'"
          @click="clientFilter = 'all'"
        >
          All Clients ({{ queueEntries.length }})
        </button>
        <button
          v-for="c in clients"
          :key="c.id"
          type="button"
          class="inline-flex items-center gap-1.5 px-2.5 py-1 text-xs font-mono border rounded-ui cursor-pointer tabular-nums"
          :class="clientFilter === c.id ? 'border-border-strong bg-obi text-fg font-semibold' : 'border-border bg-card text-muted'"
          @click="clientFilter = c.id"
        >
          <span class="h-1.5 w-1.5 rounded-full" :class="c.errors > 0 ? 'bg-err' : 'bg-ok'" />
          <span>{{ c.name }} ({{ c.count }})</span>
          <span v-if="c.speed > 0" class="text-subtle">{{ formatSpeed(c.speed) }}</span>
        </button>
      </div>

      <div class="relative w-full sm:w-56">
        <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-subtle" />
        <input
          v-model="searchQuery"
          type="search"
          aria-label="Filter active queue"
          class="field pl-8 text-base sm:text-sm"
          placeholder="Filter queue…"
        />
      </div>
    </div>

    <div
      v-if="!loading && filteredQueue.length === 0"
      class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
    >
      No active downloads in the queue.
    </div>

    <div v-else class="space-y-2.5">
      <article
        v-for="entry in filteredQueue"
        :key="`${entry.item.client_id}-${entry.item.external_id}`"
        class="relative border border-border bg-card rounded-ui p-3.5 pl-4 space-y-2 min-w-0"
      >
        <span
          class="absolute inset-y-0 left-0 w-[3px]"
          :style="{ backgroundColor: rowBarColor(entry) }"
          aria-hidden="true"
        />

        <div class="flex flex-col sm:flex-row sm:items-start justify-between gap-2 min-w-0">
          <div class="min-w-0 flex-1 space-y-1">
            <div class="font-mono text-xs font-medium text-fg break-all leading-snug">
              {{ entry.item.title }}
            </div>
            <div class="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-muted tabular-nums">
              <span>{{ entry.item.client_name }} ({{ entry.item.protocol }})</span>
              <span class="uppercase">{{ entry.tracked_download?.state || entry.item.status }}</span>
              <span v-if="entry.tracked_download?.quality">{{ entry.tracked_download.quality }}</span>
              <span>{{ formatBytes(entry.item.size_bytes) }}</span>
              <span v-if="entry.item.download_speed_bps > 0">{{ formatSpeed(entry.item.download_speed_bps) }}</span>
              <span v-if="entry.item.eta_seconds != null">ETA {{ formatDuration(entry.item.eta_seconds) }}</span>
            </div>
            <div
              v-if="entry.item.error_message || entry.tracked_download?.status_message"
              class="flex items-start gap-1.5 text-xs text-warn font-mono break-words"
            >
              <AlertTriangle class="h-3.5 w-3.5 shrink-0 mt-0.5" />
              <span>{{ entry.tracked_download?.status_message || entry.item.error_message }}</span>
            </div>
          </div>

          <div class="flex items-center gap-1.5 shrink-0">
            <button
              v-if="canManualImport && entry.tracked_download"
              type="button"
              class="btn btn-sm"
              title="Manual Import"
              @click="emit('manualImport', entry)"
            >
              <FolderInput class="h-3.5 w-3.5" />
              <span>Manual Import</span>
            </button>
            <button
              v-if="canManageQueue"
              type="button"
              class="btn btn-sm text-err hover:bg-err-soft"
              aria-label="Remove from queue"
              title="Remove from queue"
              @click="emit('remove', entry)"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        <div class="space-y-1">
          <div class="h-1.5 w-full bg-chip rounded-[1px] overflow-hidden">
            <div
              class="h-full transition-all"
              :style="{
                width: `${Math.min(100, Math.max(0, entry.item.progress_pct))}%`,
                backgroundColor: rowBarColor(entry),
              }"
            />
          </div>
          <div class="flex items-center justify-between font-mono text-[10px] tabular-nums text-muted">
            <span class="truncate">{{ entry.item.mapped_output_path || entry.item.status_detail || '' }}</span>
            <span class="shrink-0">{{ entry.item.progress_pct.toFixed(1) }}%</span>
          </div>
        </div>
      </article>
    </div>
  </section>
</template>

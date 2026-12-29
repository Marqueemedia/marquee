<script setup lang="ts">
/**
 * Inline active queue and delayed-grab strip for the selected version target.
 */
import { computed, ref } from 'vue';
import { RouterLink } from 'vue-router';
import { Ban, ChevronDown, ChevronUp, Clock, Download, X, Zap } from 'lucide-vue-next';
import type { PendingDelayedGrabResponse, QueueEntryResponse } from '@/api/acquisition';

const COLLAPSE_THRESHOLD = 2;

const props = defineProps<{
  queueEntries: QueueEntryResponse[];
  delayedGrabs: PendingDelayedGrabResponse[];
  canGrab: boolean;
}>();

const emit = defineEmits<{
  grabDelayedNow: [delayedGrabId: string];
  cancelDelayedGrab: [delayedGrabId: string];
  removeQueueEntry: [payload: { clientId: string; externalId: string; blocklist: boolean }];
}>();

const expanded = ref(false);

const totalCount = computed(() => props.queueEntries.length + props.delayedGrabs.length);
const isCollapsible = computed(() => totalCount.value > COLLAPSE_THRESHOLD);
const showList = computed(() => !isCollapsible.value || expanded.value);

const summaryStats = computed(() => {
  let stalled = 0;
  let manualImport = 0;
  let completed = 0;
  let pctSum = 0;

  for (const entry of props.queueEntries) {
    if (entry.tracked_download?.state === 'needs_manual_import') {
      manualImport += 1;
    } else if (entry.item.is_stalled) {
      stalled += 1;
    }
    const pct = Math.max(0, Math.min(100, Math.round(entry.item.progress_pct ?? 0)));
    pctSum += pct;
    if (pct >= 100) completed += 1;
  }

  const avgPct =
    props.queueEntries.length > 0 ? Math.round(pctSum / props.queueEntries.length) : 0;

  return { stalled, manualImport, completed, avgPct };
});

const summaryLabel = computed(() => {
  const parts: string[] = [];
  if (props.queueEntries.length > 0) {
    parts.push(
      `${props.queueEntries.length} ${props.queueEntries.length === 1 ? 'Active Download' : 'Active Downloads'}`,
    );
  }
  if (props.delayedGrabs.length > 0) {
    parts.push(`${props.delayedGrabs.length} Delayed`);
  }
  return parts.join(' · ');
});

function entryStatusLabel(entry: QueueEntryResponse): string {
  if (entry.tracked_download?.state === 'needs_manual_import') return 'Manual Import';
  if (entry.item.is_stalled) return 'Stalled';
  return `${Math.round(entry.item.progress_pct ?? 0)}%`;
}

function entryStatusTone(entry: QueueEntryResponse): string {
  if (entry.tracked_download?.state === 'needs_manual_import' || entry.item.is_stalled) {
    return 'border-warn/40 bg-warn-soft text-warn';
  }
  if (Math.round(entry.item.progress_pct ?? 0) >= 100) {
    return 'border-ok/40 bg-ok-soft text-ok';
  }
  return 'border-border bg-obi text-muted';
}
</script>

<template>
  <div
    v-if="totalCount > 0"
    data-target-queue-strip
    class="border border-border bg-card rounded-ui overflow-hidden text-xs"
  >
    <!-- Collapsible summary bar when 3+ items are queued/delayed -->
    <div
      v-if="isCollapsible"
      class="flex flex-wrap items-center justify-between gap-2 bg-obi px-3 py-2"
      :class="showList ? 'border-b border-border' : ''"
    >
      <button
        type="button"
        class="flex flex-1 min-w-0 items-center gap-2 text-left cursor-pointer"
        :aria-expanded="expanded"
        @click="expanded = !expanded"
      >
        <Download class="h-3.5 w-3.5 shrink-0 text-accent" />
        <span class="font-semibold text-fg truncate">{{ summaryLabel }}</span>
        <span
          v-if="queueEntries.length > 0"
          class="px-1.5 py-0.5 font-mono text-[10px] tabular-nums border border-border bg-card text-muted rounded-chip shrink-0"
        >
          {{ summaryStats.avgPct }}% avg
        </span>
        <span
          v-if="summaryStats.completed > 0"
          class="hidden sm:inline-flex px-1.5 py-0.5 font-mono text-[10px] tabular-nums border border-ok/40 bg-ok-soft text-ok rounded-chip shrink-0"
        >
          {{ summaryStats.completed }} ready
        </span>
        <span
          v-if="summaryStats.manualImport > 0"
          class="px-1.5 py-0.5 font-mono text-[10px] tabular-nums border border-warn/40 bg-warn-soft text-warn rounded-chip shrink-0"
        >
          {{ summaryStats.manualImport }} manual
        </span>
        <span
          v-if="summaryStats.stalled > 0"
          class="px-1.5 py-0.5 font-mono text-[10px] tabular-nums border border-warn/40 bg-warn-soft text-warn rounded-chip shrink-0"
        >
          {{ summaryStats.stalled }} stalled
        </span>
      </button>

      <div class="flex items-center gap-2 shrink-0">
        <RouterLink
          to="/queue"
          class="font-mono text-[11px] text-accent hover:underline"
        >
          Queue →
        </RouterLink>
        <button
          type="button"
          class="inline-flex items-center gap-1 rounded-ui border border-border bg-card px-2 py-1 font-mono text-[11px] text-fg hover:border-border-strong cursor-pointer"
          :aria-expanded="expanded"
          @click="expanded = !expanded"
        >
          <span>{{ expanded ? 'Hide' : 'Show' }}</span>
          <ChevronUp v-if="expanded" class="h-3 w-3" />
          <ChevronDown v-else class="h-3 w-3" />
        </button>
      </div>
    </div>

    <!-- Compact single-row item list (bounded scroll height when expanded with many items) -->
    <div
      v-if="showList"
      class="divide-y divide-border"
      :class="isCollapsible ? 'max-h-64 overflow-y-auto' : ''"
    >
      <div
        v-for="entry in queueEntries"
        :key="`${entry.item.client_id}-${entry.item.external_id}`"
        class="flex items-center justify-between gap-2 px-3 py-2"
      >
        <div class="flex items-center gap-2 min-w-0 flex-1">
          <Download class="h-3.5 w-3.5 shrink-0 text-accent" />
          <span class="font-medium text-fg truncate" :title="entry.item.title">
            {{ entry.item.title }}
          </span>
          <span
            class="px-1.5 py-0.5 font-mono text-[10px] tabular-nums border rounded-chip shrink-0"
            :class="entryStatusTone(entry)"
          >
            {{ entryStatusLabel(entry) }}
          </span>
        </div>

        <div v-if="canGrab" class="flex items-center gap-1 shrink-0">
          <button
            type="button"
            class="inline-flex h-7 items-center gap-1 rounded-ui border border-border bg-bg px-2 text-[11px] text-muted hover:border-err/50 hover:text-err transition-colors cursor-pointer"
            title="Remove from download queue"
            aria-label="Cancel download"
            @click="
              emit('removeQueueEntry', {
                clientId: entry.item.client_id,
                externalId: entry.item.external_id,
                blocklist: false,
              })
            "
          >
            <X class="h-3 w-3" />
            <span class="hidden sm:inline">Cancel</span>
          </button>
          <button
            type="button"
            class="inline-flex h-7 items-center gap-1 rounded-ui border border-border bg-bg px-2 text-[11px] text-err hover:border-err/50 hover:bg-err-soft transition-colors cursor-pointer"
            title="Remove and blocklist release"
            aria-label="Blocklist release"
            @click="
              emit('removeQueueEntry', {
                clientId: entry.item.client_id,
                externalId: entry.item.external_id,
                blocklist: true,
              })
            "
          >
            <Ban class="h-3 w-3 sm:hidden" />
            <span class="hidden sm:inline">Blocklist</span>
          </button>
        </div>
      </div>

      <div
        v-for="dg in delayedGrabs"
        :key="String(dg.id)"
        class="flex items-center justify-between gap-2 px-3 py-2"
      >
        <div class="flex items-center gap-2 min-w-0 flex-1">
          <Clock class="h-3.5 w-3.5 shrink-0 text-warn" />
          <span class="font-medium text-fg truncate" :title="dg.release_title">
            {{ dg.release_title }}
          </span>
          <span class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip shrink-0">
            Delayed
          </span>
        </div>

        <div v-if="canGrab" class="flex items-center gap-1 shrink-0">
          <button
            type="button"
            class="inline-flex h-7 items-center gap-1 rounded-ui bg-accent px-2 text-[11px] font-medium text-accent-fg hover:opacity-90 transition-opacity cursor-pointer"
            title="Grab release immediately"
            aria-label="Grab Now"
            @click="emit('grabDelayedNow', String(dg.id))"
          >
            <Zap class="h-3 w-3" />
            <span class="hidden sm:inline">Grab Now</span>
          </button>
          <button
            type="button"
            class="inline-flex h-7 items-center gap-1 rounded-ui border border-border bg-bg px-2 text-[11px] text-muted hover:border-err/50 hover:text-err transition-colors cursor-pointer"
            title="Cancel delayed grab"
            aria-label="Cancel delayed grab"
            @click="emit('cancelDelayedGrab', String(dg.id))"
          >
            <X class="h-3 w-3" />
            <span class="hidden sm:inline">Cancel</span>
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

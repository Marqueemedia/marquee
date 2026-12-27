<script setup lang="ts">
/**
 * Summary strip showing indexer query counts, rejections, and errors in the release picker.
 */
import { Loader2, RefreshCw } from 'lucide-vue-next';
import type { TargetSearchResponse } from '@/api/acquisition';

defineProps<{
  response: TargetSearchResponse;
  acceptedCount: number;
  totalCount: number;
  hasQualityProfile: boolean;
  customQuery: string;
  loading: boolean;
}>();

const emit = defineEmits<{
  'update:customQuery': [value: string];
  search: [];
}>();
</script>

<template>
  <div class="border border-border bg-obi px-3 py-2.5 rounded-ui font-mono text-xs space-y-2">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-muted">
        <span>
          Query: <strong class="text-fg">{{ response.query_used || '—' }}</strong>
        </span>
        <span class="tabular-nums">
          Indexers: <strong class="text-fg">{{ response.indexers_queried }}</strong>
        </span>
        <span class="tabular-nums">
          Matches: <strong class="text-ok">{{ acceptedCount }}</strong> accepted /
          <strong class="text-fg">{{ totalCount }}</strong> total
        </span>
        <span
          v-if="!hasQualityProfile"
          class="px-1.5 py-0.5 border border-warn/40 bg-warn-soft text-warn rounded-chip text-[10px]"
        >
          No quality profile · unscored
        </span>
      </div>

      <form class="flex items-center gap-1.5 w-full sm:w-auto" @submit.prevent="emit('search')">
        <input
          :value="customQuery"
          type="text"
          class="field h-8 text-base sm:text-xs flex-1 sm:w-56"
          placeholder="Custom query override…"
          aria-label="Custom indexer search query"
          @input="emit('update:customQuery', ($event.target as HTMLInputElement).value)"
        />
        <button
          type="submit"
          class="btn btn-sm shrink-0"
          :disabled="loading"
        >
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>{{ customQuery.trim() ? 'Search' : 'Re-search' }}</span>
        </button>
      </form>
    </div>

    <div
      v-if="response.indexer_telemetry && response.indexer_telemetry.length > 0"
      class="flex flex-wrap items-center gap-1.5 pt-1 border-t border-border/60"
    >
      <span
        v-for="t in response.indexer_telemetry"
        :key="String(t.indexer_id)"
        class="inline-flex items-center gap-1.5 px-2 py-0.5 text-[10px] border rounded-chip tabular-nums"
        :class="
          t.status === 'ok'
            ? 'border-border bg-bg text-muted'
            : t.status === 'skipped'
              ? 'border-warn/40 bg-warn-soft/60 text-warn'
              : 'border-err/40 bg-err-soft text-err'
        "
        :title="t.error || `${t.indexer_name}: ${t.result_count} releases in ${t.latency_ms}ms`"
      >
        <span
          class="font-semibold text-fg"
          :class="
            t.status === 'skipped'
              ? '!text-warn'
              : t.status !== 'ok'
                ? '!text-err'
                : ''
          "
        >
          {{ t.indexer_name }}
        </span>
        <span v-if="t.status === 'ok'">{{ t.result_count }} · {{ t.latency_ms }}ms</span>
        <span v-else-if="t.status === 'skipped'">skipped · no client</span>
        <span v-else>error · {{ t.latency_ms }}ms</span>
      </span>
    </div>
  </div>
</template>

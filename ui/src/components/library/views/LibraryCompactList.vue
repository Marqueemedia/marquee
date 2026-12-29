<script setup lang="ts">
/**
 * Compact single-line library browse list layout with keyboard/selection support.
 */
import type { BrowseTargetCardResponse } from '@/api/libraries';
import { formatBytes } from '@/lib/format';
import { cardScore, cardStatusLabel, cardTone } from '@/lib/libraryCard';

defineProps<{
  items: BrowseTargetCardResponse[];
  selectMode: boolean;
  selectedIds: Set<string>;
  showScore?: boolean;
}>();

const emit = defineEmits<{
  openCard: [card: BrowseTargetCardResponse];
  toggleSelect: [targetId: string];
}>();
</script>

<template>
  <div class="border border-border bg-card rounded-ui divide-y divide-border">
    <div
      v-for="card in items"
      :key="String(card.version_target_id)"
      role="button"
      tabindex="0"
      :aria-pressed="selectMode ? selectedIds.has(String(card.version_target_id)) : undefined"
      class="flex min-h-11 sm:min-h-0 items-center justify-between gap-2.5 px-3 py-2 sm:py-1.5 text-xs cursor-pointer transition-colors hover:bg-obi focus-visible:outline-2 focus-visible:outline-accent"
      :class="selectedIds.has(String(card.version_target_id)) ? 'bg-accent-soft' : ''"
      @click="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('openCard', card)"
      @keydown.enter.prevent="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('openCard', card)"
      @keydown.space.prevent="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('openCard', card)"
    >
      <div class="flex min-w-0 flex-1 items-center gap-2">
        <span
          v-if="selectMode"
          aria-hidden="true"
          class="flex h-4 w-4 shrink-0 items-center justify-center rounded-[3px] border text-[10px] font-bold leading-none"
          :class="
            selectedIds.has(String(card.version_target_id))
              ? 'border-accent bg-accent text-accent-fg'
              : 'border-border-strong bg-bg text-transparent'
          "
        >
          ✓
        </span>
        <span
          class="inline-block h-2 w-2 shrink-0 rounded-full"
          :class="{
            'bg-ok': cardTone(card) === 'ok',
            'bg-warn': cardTone(card) === 'warn',
            'bg-err': cardTone(card) === 'err',
            'bg-muted': cardTone(card) === 'muted',
          }"
          :title="cardStatusLabel(card)"
        />
        <span class="truncate font-medium text-fg">{{ card.title }}</span>
        <span v-if="card.year" class="shrink-0 font-mono text-[11px] text-muted tabular-nums">
          {{ card.year }}
        </span>
        <span
          v-if="card.content_rating"
          class="shrink-0 border border-border bg-bg px-1 py-0.5 font-mono text-[10px] leading-none text-muted rounded-chip"
        >
          {{ card.content_rating }}
        </span>
      </div>
      <div class="flex shrink-0 items-center gap-2 font-mono text-[11px] tabular-nums">
        <span
          v-if="showScore && cardScore(card)"
          data-card-score
          :title="cardScore(card)!.title"
          class="px-1.5 py-0.5 border border-warn/40 bg-warn-soft text-warn font-semibold rounded-chip text-[10px]"
        >
          {{ cardScore(card)!.label }}
        </span>
        <span
          v-if="card.best_resolution"
          class="hidden sm:inline px-1.5 py-0.5 border border-border bg-bg text-fg rounded-chip text-[10px]"
        >
          {{ card.best_resolution }}{{ card.best_hdr ? ` ${card.best_hdr}` : '' }}
        </span>
        <span v-if="card.monitored_episode_count > 0" class="text-muted">
          {{ card.available_episode_count }}/{{ card.monitored_episode_count }}
        </span>
        <span class="w-16 text-right text-muted">
          {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : '—' }}
        </span>
      </div>
    </div>
  </div>
</template>

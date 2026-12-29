<script setup lang="ts">
/**
 * Split list-and-inspector studio layout for desktop library browsing.
 */
import LibraryQuickInspector from '@/components/library/LibraryQuickInspector.vue';
import type { BrowseTargetCardResponse } from '@/api/libraries';
import type { QualityProfileResponse } from '@/api/quality';
import { mediaPosterUrl } from '@/lib/artwork';
import { formatBytes } from '@/lib/format';
import { cardProgress, cardScore, cardStatusLabel, cardTone } from '@/lib/libraryCard';

defineProps<{
  items: BrowseTargetCardResponse[];
  inspectedCard: BrowseTargetCardResponse | null;
  isLgViewport: boolean;
  selectMode: boolean;
  selectedIds: Set<string>;
  profileNames: Record<string, string>;
  profiles: QualityProfileResponse[];
  showScore?: boolean;
}>();

const emit = defineEmits<{
  inspect: [card: BrowseTargetCardResponse | null];
  toggleSelect: [targetId: string];
  updated: [];
}>();
</script>

<template>
  <div class="grid gap-4 lg:grid-cols-12 items-start">
    <div class="lg:col-span-7 xl:col-span-7 divide-y divide-border border border-border bg-card rounded-ui">
      <div
        v-for="card in items"
        :key="String(card.version_target_id)"
        role="button"
        tabindex="0"
        :aria-pressed="
          selectMode
            ? selectedIds.has(String(card.version_target_id))
            : String(inspectedCard?.version_target_id) === String(card.version_target_id)
        "
        class="relative flex w-full items-center gap-3 px-3.5 py-2.5 pl-4 text-left transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-accent"
        :class="
          String(inspectedCard?.version_target_id) === String(card.version_target_id)
            ? 'bg-obi'
            : 'hover:bg-obi/60'
        "
        @click="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('inspect', card)"
        @keydown.enter.prevent="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('inspect', card)"
        @keydown.space.prevent="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('inspect', card)"
      >
        <span
          class="absolute inset-y-0 left-0 w-[2px]"
          :class="{
            'bg-ok': cardTone(card) === 'ok',
            'bg-warn': cardTone(card) === 'warn',
            'bg-err': cardTone(card) === 'err',
            'bg-muted': cardTone(card) === 'muted',
          }"
        />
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
        <img
          v-if="mediaPosterUrl(card, 250)"
          :src="mediaPosterUrl(card, 250)!"
          :alt="card.title"
          loading="lazy"
          decoding="async"
          referrerpolicy="no-referrer"
          class="h-12 w-8 shrink-0 border border-border object-cover rounded-ui"
        />
        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-2 min-w-0">
            <span class="truncate text-xs font-semibold text-fg">{{ card.title }}</span>
            <span v-if="card.year" class="shrink-0 font-mono text-[11px] text-muted tabular-nums">
              {{ card.year }}
            </span>
            <span
              v-if="card.content_rating"
              class="shrink-0 border border-border bg-bg px-1 py-0.5 font-mono text-[10px] leading-none text-muted rounded-chip"
            >
              {{ card.content_rating }}
            </span>
            <span
              v-if="showScore && cardScore(card)"
              data-card-score
              :title="cardScore(card)!.title"
              class="shrink-0 border border-warn/40 bg-warn-soft px-1 py-0.5 font-mono text-[10px] font-semibold leading-none tabular-nums text-warn rounded-chip"
            >
              {{ cardScore(card)!.label }}
            </span>
          </div>
          <div class="mt-0.5 flex flex-wrap items-center gap-1.5 font-mono text-[10px] text-muted">
            <span v-if="card.best_resolution" class="border border-border bg-chip px-1.5 py-0.2 text-fg rounded-ui">
              {{ card.best_hdr ? `${card.best_resolution} ${card.best_hdr}` : card.best_resolution }}
            </span>
            <span v-else>{{ cardStatusLabel(card) }}</span>
            <span v-if="cardProgress(card)" class="tabular-nums">{{ cardProgress(card) }} eps</span>
          </div>
        </div>
        <div class="shrink-0 text-right font-mono text-[11px] text-muted tabular-nums">
          {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : '—' }}
        </div>
      </div>
    </div>

    <div v-if="isLgViewport" class="hidden lg:block lg:col-span-5 sticky top-16">
      <LibraryQuickInspector
        :open="inspectedCard !== null"
        :card="inspectedCard"
        mode="docked"
        :profile-names="profileNames"
        :profiles="profiles"
        @close="emit('inspect', null)"
        @updated="emit('updated')"
      />
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * Detailed poster-and-metadata overview grid layout for library browsing.
 */
import type { BrowseTargetCardResponse } from '@/api/libraries';
import { mediaPosterUrl } from '@/lib/artwork';
import { formatBytes } from '@/lib/format';
import { cardScore, cardStatusLabel, cardTone } from '@/lib/libraryCard';

defineProps<{
  items: BrowseTargetCardResponse[];
  libraryId: string | null;
  libraryNames: Record<string, string>;
  profileNames: Record<string, string>;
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
  <div class="grid grid-cols-1 gap-3 xl:grid-cols-2 2xl:grid-cols-3">
    <article
      v-for="card in items"
      :key="String(card.version_target_id)"
      role="button"
      tabindex="0"
      :aria-pressed="selectMode ? selectedIds.has(String(card.version_target_id)) : undefined"
      class="cv-row flex gap-3.5 border border-border bg-card p-3 rounded-ui cursor-pointer transition-colors hover:border-border-strong focus-visible:outline-2 focus-visible:outline-accent"
      :class="selectedIds.has(String(card.version_target_id)) ? 'border-accent bg-accent-soft' : ''"
      @click="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('openCard', card)"
      @keydown.enter.prevent="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('openCard', card)"
      @keydown.space.prevent="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('openCard', card)"
    >
      <div class="relative aspect-[2/3] w-20 sm:w-24 shrink-0 overflow-hidden bg-obi border border-border rounded-ui">
        <img
          v-if="mediaPosterUrl(card, 250)"
          :src="mediaPosterUrl(card, 250)!"
          :alt="card.title"
          class="h-full w-full object-cover"
          loading="lazy"
          decoding="async"
          referrerpolicy="no-referrer"
        />
        <div v-else class="flex h-full items-center justify-center p-2 text-center text-[11px] font-mono text-muted">
          {{ card.title }}
        </div>
      </div>
      <div class="flex min-w-0 flex-1 flex-col justify-between gap-2">
        <div class="space-y-1">
          <div class="flex flex-wrap items-center justify-between gap-1.5">
            <div class="flex min-w-0 items-center gap-1.5">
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
              <h3 class="truncate text-sm font-semibold text-fg">{{ card.title }}</h3>
              <span v-if="card.year" class="shrink-0 font-mono text-xs text-muted">({{ card.year }})</span>
            </div>
            <span
              class="shrink-0 px-1.5 py-0.5 font-mono text-[10px] uppercase border rounded-chip"
              :class="{
                'border-ok/40 bg-ok-soft text-ok': cardTone(card) === 'ok',
                'border-warn/40 bg-warn-soft text-warn': cardTone(card) === 'warn',
                'border-err/40 bg-err-soft text-err': cardTone(card) === 'err',
                'border-border bg-chip text-muted': cardTone(card) === 'muted',
              }"
            >
              {{ cardStatusLabel(card) }}
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-1.5 font-mono text-[10px] text-muted">
            <span
              v-if="!libraryId && libraryNames[String(card.library_id)]"
              class="px-1.5 py-0.5 border border-accent/40 bg-accent-soft text-accent rounded-chip truncate max-w-[140px]"
            >
              {{ libraryNames[String(card.library_id)] }}
            </span>
            <span class="px-1.5 py-0.5 border border-border bg-bg rounded-chip uppercase">
              {{ card.media_type }}
            </span>
            <span
              v-if="card.content_rating"
              class="px-1.5 py-0.5 border border-border bg-bg rounded-chip"
            >
              {{ card.content_rating }}
            </span>
            <span
              v-if="showScore && cardScore(card)"
              data-card-score
              :title="cardScore(card)!.title"
              class="px-1.5 py-0.5 border border-warn/40 bg-warn-soft text-warn font-semibold tabular-nums rounded-chip"
            >
              {{ cardScore(card)!.label }}
            </span>
            <span v-if="card.label" class="px-1.5 py-0.5 border border-border bg-bg rounded-chip">
              {{ card.label }}
            </span>
            <span
              v-if="card.quality_profile_id && profileNames[String(card.quality_profile_id)]"
              class="px-1.5 py-0.5 border border-border bg-bg rounded-chip truncate max-w-[160px]"
            >
              {{ profileNames[String(card.quality_profile_id)] }}
            </span>
          </div>
        </div>

        <div class="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2 font-mono text-[11px]">
          <div class="flex flex-wrap items-center gap-1.5">
            <span
              v-if="card.best_resolution"
              class="px-1.5 py-0.5 border border-border bg-obi text-fg rounded-chip text-[10px]"
            >
              {{ card.best_resolution }}{{ card.best_hdr ? ` ${card.best_hdr}` : '' }}
            </span>
            <span v-if="card.monitored_episode_count > 0" class="text-muted tabular-nums">
              {{ card.available_episode_count }}/{{ card.monitored_episode_count }} eps
            </span>
          </div>
          <span class="text-muted tabular-nums">
            {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : 'Missing' }}
          </span>
        </div>
      </div>
    </article>
  </div>
</template>

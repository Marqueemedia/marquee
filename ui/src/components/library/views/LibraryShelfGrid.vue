<script setup lang="ts">
/**
 * Responsive poster shelf grid layout for library browsing.
 */
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import type { BrowseTargetCardResponse } from '@/api/libraries';
import { mediaPosterUrl } from '@/lib/artwork';
import { cardProgress, cardScore, cardTone, cardVersions } from '@/lib/libraryCard';

defineProps<{
  items: BrowseTargetCardResponse[];
  gridClass: string;
  libraryId: string | null;
  libraryNames: Record<string, string>;
  selectMode: boolean;
  selectedIds: Set<string>;
  inspectedTargetId: string | null;
  showScore?: boolean;
}>();

const emit = defineEmits<{
  openCard: [card: BrowseTargetCardResponse];
  toggleSelect: [targetId: string];
}>();
</script>

<template>
  <div class="grid" :class="gridClass">
    <ObiPosterPlate
      v-for="card in items"
      :key="String(card.version_target_id)"
      :title="card.title"
      :year="card.year"
      :content-rating="card.content_rating"
      :score="showScore ? cardScore(card)?.label ?? null : null"
      :score-title="showScore ? cardScore(card)?.title ?? null : null"
      :poster-url="mediaPosterUrl(card, 250)"
      :media-type="card.media_type"
      :status="cardTone(card)"
      :versions="cardVersions(card, libraryId, libraryNames)"
      :progress="cardProgress(card)"
      :monitored="card.monitored"
      :selectable="selectMode"
      :checked="selectedIds.has(String(card.version_target_id))"
      :selected="inspectedTargetId === String(card.version_target_id)"
      @select="emit('openCard', card)"
      @toggle-check="emit('toggleSelect', String(card.version_target_id))"
    />
  </div>
</template>

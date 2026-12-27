<script setup lang="ts">
/**
 * Tabular desktop ledger and stacked mobile cards layout for library browsing.
 */
import { RouterLink } from 'vue-router';
import type { BrowseTargetCardResponse } from '@/api/libraries';
import { mediaPosterUrl } from '@/lib/artwork';
import { formatBytes } from '@/lib/format';
import { cardProgress, cardScore, cardStatusLabel, cardTone } from '@/lib/libraryCard';

defineProps<{
  items: BrowseTargetCardResponse[];
  libraryId: string | null;
  libraryNames: Record<string, string>;
  selectMode: boolean;
  selectedIds: Set<string>;
  allLoadedSelected: boolean;
  showScore?: boolean;
}>();

const emit = defineEmits<{
  openCard: [card: BrowseTargetCardResponse];
  toggleSelect: [targetId: string];
  toggleSelectAll: [];
}>();
</script>

<template>
  <div class="border border-border bg-card rounded-ui overflow-hidden">
    <!-- Desktop Table -->
    <div class="hidden md:block overflow-x-auto">
      <table class="w-full border-collapse text-left text-xs">
        <thead class="border-b border-border bg-obi font-mono text-[10px] uppercase tracking-wider text-muted">
          <tr>
            <th v-if="selectMode" class="w-9 px-3 py-2.5">
              <input
                type="checkbox"
                :checked="allLoadedSelected"
                aria-label="Select all loaded titles"
                class="h-4 w-4 accent-accent cursor-pointer"
                @change="emit('toggleSelectAll')"
              />
            </th>
            <th class="px-3.5 py-2.5">Title</th>
            <th class="px-3 py-2.5">Quality</th>
            <th class="px-3 py-2.5">Progress</th>
            <th class="px-3 py-2.5 text-right">Size</th>
            <th class="px-3 py-2.5">Status</th>
            <th class="px-3.5 py-2.5 text-right">Action</th>
          </tr>
        </thead>
        <tbody class="divide-y divide-border">
          <tr
            v-for="card in items"
            :key="String(card.version_target_id)"
            class="hover:bg-obi/50"
          >
            <td v-if="selectMode" class="px-3 py-2">
              <input
                type="checkbox"
                :checked="selectedIds.has(String(card.version_target_id))"
                :aria-label="`Select ${card.title}`"
                class="h-4 w-4 accent-accent cursor-pointer"
                @change="emit('toggleSelect', String(card.version_target_id))"
              />
            </td>
            <td class="px-3.5 py-2 max-w-xs">
              <button
                type="button"
                class="flex w-full items-center gap-2.5 min-w-0 text-left cursor-pointer rounded-ui focus-visible:outline-2 focus-visible:outline-accent"
                @click="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('openCard', card)"
              >
                <img
                  v-if="mediaPosterUrl(card, 250)"
                  :src="mediaPosterUrl(card, 250)!"
                  :alt="card.title"
                  loading="lazy"
                  decoding="async"
                  referrerpolicy="no-referrer"
                  class="h-9 w-6 shrink-0 border border-border object-cover rounded-ui"
                />
                <div class="min-w-0">
                  <div class="flex items-center gap-1.5 min-w-0">
                    <span class="truncate font-semibold text-fg">{{ card.title }}</span>
                    <span
                      v-if="showScore && cardScore(card)"
                      data-card-score
                      :title="cardScore(card)!.title"
                      class="shrink-0 border border-warn/40 bg-warn-soft px-1 py-0.2 font-mono text-[10px] font-semibold tabular-nums text-warn rounded-chip"
                    >
                      {{ cardScore(card)!.label }}
                    </span>
                  </div>
                  <div class="font-mono text-[10px] text-muted tabular-nums">
                    {{ card.year || '—' }} · {{ card.media_type.toUpperCase() }}{{ card.content_rating ? ` · ${card.content_rating}` : '' }}
                  </div>
                </div>
              </button>
            </td>
            <td class="px-3 py-2 font-mono text-[11px] text-fg">
              {{ card.best_resolution ? [card.best_resolution, card.best_hdr].filter(Boolean).join(' ') : '—' }}
            </td>
            <td class="px-3 py-2 font-mono text-[11px] text-muted tabular-nums">
              {{ cardProgress(card) ?? `${card.file_count} file${card.file_count === 1 ? '' : 's'}` }}
            </td>
            <td class="px-3 py-2 text-right font-mono text-[11px] text-muted tabular-nums">
              {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : '—' }}
            </td>
            <td class="px-3 py-2">
              <span
                class="inline-block border px-1.5 py-0.5 font-mono text-[10px] rounded-ui"
                :class="{
                  'border-ok/40 bg-ok-soft text-ok': cardTone(card) === 'ok',
                  'border-warn/40 bg-warn-soft text-warn': cardTone(card) === 'warn',
                  'border-err/40 bg-err-soft text-err': cardTone(card) === 'err',
                  'border-border bg-chip text-muted': cardTone(card) === 'muted',
                }"
              >
                {{ cardStatusLabel(card) }}
              </span>
            </td>
            <td class="px-3.5 py-2 text-right" @click.stop>
              <RouterLink
                :to="`/media/${card.media_item_id}?target=${card.version_target_id}`"
                class="inline-flex h-7 items-center border border-border bg-bg px-2.5 text-[11px] font-medium text-fg hover:border-border-strong rounded-ui"
              >
                Details
              </RouterLink>
            </td>
          </tr>
        </tbody>
      </table>
    </div>

    <!-- Mobile Stacked Cards (< md) -->
    <div class="divide-y divide-border md:hidden">
      <div
        v-for="card in items"
        :key="String(card.version_target_id)"
        class="flex items-center justify-between gap-3 p-3"
        :class="selectedIds.has(String(card.version_target_id)) ? 'bg-accent-soft' : ''"
      >
        <input
          v-if="selectMode"
          type="checkbox"
          :checked="selectedIds.has(String(card.version_target_id))"
          :aria-label="`Select ${card.title}`"
          class="h-4 w-4 shrink-0 accent-accent cursor-pointer"
          @change="emit('toggleSelect', String(card.version_target_id))"
        />
        <button
          type="button"
          class="min-w-0 flex-1 space-y-0.5 text-left cursor-pointer focus-visible:outline-2 focus-visible:outline-accent rounded-ui"
          @click="selectMode ? emit('toggleSelect', String(card.version_target_id)) : emit('openCard', card)"
        >
          <div class="flex items-center gap-1.5 min-w-0">
            <span class="truncate text-xs font-semibold text-fg">{{ card.title }}</span>
            <span
              v-if="showScore && cardScore(card)"
              data-card-score
              :title="cardScore(card)!.title"
              class="shrink-0 border border-warn/40 bg-warn-soft px-1 py-0.2 font-mono text-[10px] font-semibold tabular-nums text-warn rounded-chip"
            >
              {{ cardScore(card)!.label }}
            </span>
          </div>
          <div class="font-mono text-[10px] text-muted tabular-nums">
            <template v-if="!libraryId && libraryNames[String(card.library_id)]">
              {{ libraryNames[String(card.library_id)] }} ·
            </template>
            {{ card.year || '—' }}{{ card.content_rating ? ` · ${card.content_rating}` : '' }} · {{ card.best_resolution || cardStatusLabel(card) }} ·
            {{ card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : '0 B' }}
          </div>
        </button>
        <button
          type="button"
          class="h-9 shrink-0 border border-border bg-bg px-3 text-xs font-medium text-fg rounded-ui cursor-pointer"
          @click="emit('openCard', card)"
        >
          Inspect
        </button>
      </div>
    </div>
  </div>
</template>

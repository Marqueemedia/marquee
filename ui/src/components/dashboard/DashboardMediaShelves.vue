<script setup lang="ts">
import { useRouter } from 'vue-router';
import ObiPosterPlate from '@/components/primitives/ObiPosterPlate.vue';
import type { DiscoverEntryResponse } from '@/api/dashboard';
import type { BrowseTargetCardResponse } from '@/api/libraries';
import { browseCardTone } from '@/api/search';

defineProps<{
  kind: 'recent' | 'discover';
  recentItems: BrowseTargetCardResponse[];
  discoverItems: DiscoverEntryResponse[];
  canManageLibrary: boolean;
}>();

const emit = defineEmits<{
  selectDiscover: [entry: DiscoverEntryResponse];
}>();

const router = useRouter();
</script>

<template>
  <div v-if="kind === 'recent'">
    <div v-if="recentItems.length === 0" class="py-6 text-center text-xs text-muted font-mono">
      No media items in your libraries yet.
    </div>
    <div v-else class="grid grid-cols-2 sm:grid-cols-4 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-6 gap-3">
      <ObiPosterPlate
        v-for="item in recentItems"
        :key="String(item.version_target_id)"
        :title="item.title"
        :year="item.year"
        :poster-url="item.poster_url"
        :media-type="item.media_type"
        :status="browseCardTone(item)"
        :monitored="item.monitored"
        :versions="[{ label: item.best_resolution || item.label, status: browseCardTone(item) }]"
        @select="router.push(`/media/${item.media_item_id}?target=${item.version_target_id}`)"
      />
    </div>
  </div>

  <div v-else>
    <div v-if="discoverItems.length === 0" class="py-6 text-center text-xs text-muted font-mono">
      Configure TMDB in Settings → Metadata to browse trending titles.
    </div>
    <div v-else class="grid grid-cols-2 sm:grid-cols-4 md:grid-cols-3 lg:grid-cols-4 xl:grid-cols-6 gap-3">
      <ObiPosterPlate
        v-for="entry in discoverItems.slice(0, 12)"
        :key="`${entry.media_type}-${entry.tmdb_id}`"
        :title="entry.title"
        :year="entry.release_date ? Number(entry.release_date.slice(0, 4)) : null"
        :poster-url="entry.poster_url"
        :media-type="entry.media_type === 'tv' ? 'series' : 'movie'"
        :status="entry.in_library ? 'ok' : 'accent'"
        :versions="[{ label: entry.in_library ? 'In Library' : canManageLibrary ? '+ Add' : 'TMDB', status: entry.in_library ? 'ok' : 'accent' }]"
        @select="emit('selectDiscover', entry)"
      />
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * Community quality profile sync tab orchestrating TRaSH, Profilarr, paste, and SeaDex cards.
 */
import { ref } from 'vue';
import type { SyncSourceWithPolicy } from '@/api/quality';
import BadGroupsFeedCard from '@/components/quality/BadGroupsFeedCard.vue';
import ExternalPushEndpointsCard from '@/components/quality/sync/ExternalPushEndpointsCard.vue';
import CommunityCatalogBrowserCard from '@/components/quality/sync/CommunityCatalogBrowserCard.vue';
import SyncSourcesCard from '@/components/quality/sync/SyncSourcesCard.vue';
import DirectPasteImportCard from '@/components/quality/sync/DirectPasteImportCard.vue';
import SeadexScoringCard from '@/components/quality/sync/SeadexScoringCard.vue';

defineProps<{
  syncSources: SyncSourceWithPolicy[];
}>();

const emit = defineEmits<{
  reload: [];
  notify: [message: string];
  error: [message: string];
}>();

const catalogKind = ref<'profilarr' | 'trash'>('profilarr');
const catalogRepoUrl = ref('https://github.com/Dictionarry-Hub/database');
const catalogBranch = ref('stable');
const catalogMediaType = ref('movie');
</script>

<template>
  <div class="space-y-5">
    <ExternalPushEndpointsCard
      @notify="(msg) => emit('notify', msg)"
      @error="(msg) => emit('error', msg)"
    />

    <CommunityCatalogBrowserCard
      v-model:kind="catalogKind"
      v-model:repo-url="catalogRepoUrl"
      v-model:branch="catalogBranch"
      v-model:media-type="catalogMediaType"
      @reload="emit('reload')"
      @notify="(msg) => emit('notify', msg)"
      @error="(msg) => emit('error', msg)"
    />

    <div class="grid gap-5 lg:grid-cols-2">
      <SyncSourcesCard
        :sync-sources="syncSources"
        :default-kind="catalogKind"
        :default-repo-url="catalogRepoUrl"
        :default-branch="catalogBranch"
        :default-media-type="catalogMediaType"
        @reload="emit('reload')"
        @notify="(msg) => emit('notify', msg)"
        @error="(msg) => emit('error', msg)"
      />

      <DirectPasteImportCard
        @reload="emit('reload')"
        @notify="(msg) => emit('notify', msg)"
        @error="(msg) => emit('error', msg)"
      />
    </div>

    <SeadexScoringCard
      @notify="(msg) => emit('notify', msg)"
      @error="(msg) => emit('error', msg)"
    />

    <BadGroupsFeedCard
      variant="card"
      @notify="(msg) => emit('notify', msg)"
      @error="(msg) => emit('error', msg)"
    />
  </div>
</template>

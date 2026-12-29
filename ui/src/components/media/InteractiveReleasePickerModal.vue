<script setup lang="ts">
/**
 * Interactive indexer release search, filtering, and grab modal.
 */
import { computed, nextTick, ref, toRef, watch } from 'vue';
import { AlertTriangle, Loader2, Search } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import type { EpisodeResponse, MediaType } from '@/api/media';
import { useAuthStore } from '@/stores/auth';
import OverrideEpisodePicker from './release-picker/OverrideEpisodePicker.vue';
import ReleaseCardList from './release-picker/ReleaseCardList.vue';
import ReleaseTable from './release-picker/ReleaseTable.vue';
import ReleaseTelemetryBar from './release-picker/ReleaseTelemetryBar.vue';
import { releaseKey, useInteractiveSearch } from './release-picker/useInteractiveSearch';

const props = withDefaults(
  defineProps<{
    open: boolean;
    targetId: string | null;
    title: string;
    mediaType?: MediaType;
    scopeLabel?: string | null;
    season?: number | null;
    episode?: number | null;
    scopeEpisodeIds?: string[];
    availableEpisodes?: EpisodeResponse[];
    canGrab?: boolean;
  }>(),
  {
    mediaType: 'movie',
    scopeLabel: null,
    season: null,
    episode: null,
    scopeEpisodeIds: () => [],
    availableEpisodes: () => [],
    canGrab: false,
  },
);

const emit = defineEmits<{
  close: [];
  grabbed: [];
}>();

const auth = useAuthStore();
const effectiveCanGrab = computed(() => props.canGrab && auth.canWrite);
const grabDisabledReason = computed(() =>
  !auth.canWrite ? 'Disabled in Read-Only Safe Mode' : 'Requires queue.manage permission',
);
const overridePickerRef = ref<HTMLElement | null>(null);
const confirmOverrideRef = ref<HTMLElement | null>(null);

const {
  loading,
  error,
  response,
  filterTab,
  protocolFilter,
  searchQuery,
  customQuery,
  sortBy,
  grabbingKey,
  grabStatus,
  overridePrompt,
  confirmRejectedOverride,
  visibleDownloadClients,
  selectedClientId,
  allReleases,
  hasQualityProfile,
  acceptedCount,
  rejectedCount,
  filteredReleases,
  emptyStateMessage,
  runSearch,
  toggleOverrideEpisode,
  submitGrab,
  handleGrab,
} = useInteractiveSearch({
  open: toRef(props, 'open'),
  targetId: toRef(props, 'targetId'),
  mediaType: toRef(props, 'mediaType'),
  season: toRef(props, 'season'),
  episode: toRef(props, 'episode'),
  scopeEpisodeIds: toRef(props, 'scopeEpisodeIds'),
  availableEpisodes: toRef(props, 'availableEpisodes'),
  canGrab: effectiveCanGrab,
  canListClients: computed(() => auth.hasPermission('system.settings')),
  onGrabbed: () => emit('grabbed'),
});

const overrideErrorMessage = computed(() => {
  if (!overridePrompt.value) return null;
  const st = grabStatus.value[releaseKey(overridePrompt.value.rel)];
  return st?.outcome === 'error' ? st.message : null;
});

watch(overridePrompt, async (val) => {
  if (!val) return;
  await nextTick();
  overridePickerRef.value?.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' });
});

watch(confirmRejectedOverride, async (val) => {
  if (!val) return;
  await nextTick();
  confirmOverrideRef.value?.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' });
});
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Interactive Release Search"
    :subtitle="scopeLabel ? `${title} · ${scopeLabel}` : title"
    size="full"
    :busy="Boolean(grabbingKey)"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <ReleaseTelemetryBar
        v-if="response"
        :response="response"
        :accepted-count="acceptedCount"
        :total-count="allReleases.length"
        :has-quality-profile="hasQualityProfile"
        :custom-query="customQuery"
        :loading="loading"
        @update:custom-query="customQuery = $event"
        @search="runSearch"
      />

      <div
        v-if="overridePrompt"
        ref="overridePickerRef"
        class="sticky top-0 z-10 shadow-sm bg-card rounded-ui"
      >
        <OverrideEpisodePicker
          :prompt="overridePrompt"
          :available-episodes="availableEpisodes"
          :grabbing-key="grabbingKey"
          :error-message="overrideErrorMessage"
          @cancel="overridePrompt = null"
          @toggle-episode="toggleOverrideEpisode"
          @confirm="submitGrab(overridePrompt.rel, overridePrompt.bypassDelay, overridePrompt.selectedIds)"
        />
      </div>

      <div
        v-if="response && response.indexer_errors.length > 0"
        class="border border-warn/40 bg-warn-soft text-warn px-3 py-2 rounded-ui text-xs space-y-1"
      >
        <div class="flex items-center gap-1.5 font-semibold">
          <AlertTriangle class="h-3.5 w-3.5 shrink-0" />
          <span>{{ response.indexer_errors.length }} indexer warning(s)</span>
        </div>
        <ul class="list-disc pl-5 font-mono text-[11px] space-y-0.5">
          <li v-for="(msg, i) in response.indexer_errors" :key="i" class="break-words">{{ msg }}</li>
        </ul>
      </div>

      <!-- Filter & Sort Bar -->
      <div class="flex flex-col md:flex-row md:items-center justify-between gap-2.5">
        <div class="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            class="px-2.5 py-1.5 text-xs font-mono border rounded-ui cursor-pointer transition-colors"
            :class="
              filterTab === 'all'
                ? 'border-border-strong bg-obi text-fg font-semibold'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="filterTab = 'all'"
          >
            ALL ({{ allReleases.length }})
          </button>
          <button
            type="button"
            class="px-2.5 py-1.5 text-xs font-mono border rounded-ui cursor-pointer transition-colors"
            :class="
              filterTab === 'accepted'
                ? 'border-ok/40 bg-ok-soft text-ok font-semibold'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="filterTab = 'accepted'"
          >
            ACCEPTED ({{ acceptedCount }})
          </button>
          <button
            type="button"
            class="px-2.5 py-1.5 text-xs font-mono border rounded-ui cursor-pointer transition-colors"
            :class="
              filterTab === 'rejected'
                ? 'border-err/40 bg-err-soft text-err font-semibold'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="filterTab = 'rejected'"
          >
            REJECTED ({{ rejectedCount }})
          </button>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <div class="relative flex-1 sm:flex-initial sm:w-52">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-subtle" />
            <input
              v-model="searchQuery"
              type="search"
              aria-label="Filter releases"
              class="field pl-8 text-base sm:text-sm"
              placeholder="Filter releases..."
            />
          </div>

          <select v-model="protocolFilter" class="field w-auto max-w-full text-base sm:text-sm" aria-label="Protocol filter">
            <option value="all">All Protocols</option>
            <option value="torrent">Torrent</option>
            <option value="usenet">Usenet</option>
          </select>

          <select
            v-if="effectiveCanGrab && visibleDownloadClients.length > 0"
            v-model="selectedClientId"
            data-testid="interactive-client-select"
            class="field w-auto max-w-full text-base sm:text-sm"
            aria-label="Download client override"
          >
            <option value="">Client: Auto</option>
            <option
              v-for="client in visibleDownloadClients"
              :key="String(client.id)"
              :value="String(client.id)"
            >
              {{ client.name }} ({{ client.protocol }})
            </option>
          </select>

          <select v-model="sortBy" class="field w-auto max-w-full text-base sm:text-sm" aria-label="Sort releases">
            <option value="recommended">Sort: Recommended</option>
            <option value="score">Sort: CF Score</option>
            <option value="quality">Sort: Quality</option>
            <option value="size">Sort: Size</option>
            <option value="seeders">Sort: Seeders</option>
            <option value="age">Sort: Age</option>
          </select>
        </div>
      </div>

      <!-- Rejected Release Override Confirmation -->
      <div
        v-if="confirmRejectedOverride"
        ref="confirmOverrideRef"
        class="sticky top-0 z-10 shadow-sm border border-warn/40 bg-warn-soft rounded-ui p-3 space-y-2 text-xs"
        role="alert"
      >
        <div class="font-semibold text-fg break-all">
          Override quality/rejection rules and grab "{{ confirmRejectedOverride.title }}"?
        </div>
        <div v-if="confirmRejectedOverride.rejection_reasons.length > 0" class="text-err">
          {{ confirmRejectedOverride.rejection_reasons.join(' · ') }}
        </div>
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="Boolean(grabbingKey)"
            @click="confirmRejectedOverride = null"
          >
            Cancel
          </button>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="Boolean(grabbingKey)"
            @click="handleGrab(confirmRejectedOverride, true, true)"
          >
            Confirm Override
          </button>
        </div>
      </div>

      <!-- Loading / Error / Empty -->
      <div v-if="loading" class="py-12 flex flex-col items-center justify-center gap-2 text-muted">
        <Loader2 class="h-6 w-6 animate-spin text-accent" />
        <p class="text-xs font-mono">Querying enabled indexers and scoring releases…</p>
      </div>

      <p v-else-if="error" class="alert alert-err" role="alert">{{ error }}</p>

      <div
        v-else-if="filteredReleases.length === 0"
        class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
      >
        {{ emptyStateMessage }}
      </div>

      <!-- Release Ledger (Desktop Table + Mobile Cards) -->
      <div v-else>
        <ReleaseTable
          :releases="filteredReleases"
          :has-quality-profile="hasQualityProfile"
          :grabbing-key="grabbingKey"
          :grab-status="grabStatus"
          :can-grab="effectiveCanGrab"
          :disabled-reason="grabDisabledReason"
          @grab="(rel, bypass) => handleGrab(rel, bypass)"
        />
        <ReleaseCardList
          :releases="filteredReleases"
          :has-quality-profile="hasQualityProfile"
          :grabbing-key="grabbingKey"
          :grab-status="grabStatus"
          :can-grab="effectiveCanGrab"
          :disabled-reason="grabDisabledReason"
          @grab="(rel, bypass) => handleGrab(rel, bypass)"
        />
      </div>
    </div>
  </ArchitecturalModal>
</template>

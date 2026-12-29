<script setup lang="ts">
/**
 * Local Artwork Cache (`media_cover/`) card for `/settings/metadata`.
 * Owns cache stats loading, `artwork_sync` SSE completion refresh, Sync Missing trigger, and
 * Admin + `canWrite`-gated Clear & Rebuild confirmation modal.
 */
import { computed, onMounted, ref } from 'vue';
import { Image, Loader2, RefreshCw, Save, Trash2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import {
  clearArtworkCache,
  getArtworkCacheStats,
  triggerArtworkSync,
  type ArtworkCacheStatsResponse,
} from '@/api/system';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatNumber } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

const enabled = defineModel<boolean>('enabled', { required: true });
const seasonPosters = defineModel<boolean>('seasonPosters', { required: true });
const maxMb = defineModel<number>('maxMb', { required: true });

const props = defineProps<{
  saving: boolean;
}>();

const emit = defineEmits<{
  save: [];
  feedback: [message: string];
  error: [message: string];
}>();

const auth = useAuthStore();
const artworkStats = ref<ArtworkCacheStatsResponse | null>(null);
const artworkBusy = ref<'sync' | 'clear' | null>(null);
const clearArtworkOpen = ref(false);
const clearArtworkError = ref<string | null>(null);

const canClearArtwork = computed(
  () => Boolean(auth.principal?.roles?.includes('Admin')) && auth.canWrite,
);

async function loadArtworkStats(): Promise<void> {
  try {
    artworkStats.value = await getArtworkCacheStats();
  } catch {
    // Non-blocking: stats card degrades cleanly if unavailable.
  }
}

async function handleSyncArtwork(): Promise<void> {
  if (artworkBusy.value) return;
  artworkBusy.value = 'sync';
  emit('error', '');
  emit('feedback', '');
  try {
    const res = await triggerArtworkSync();
    emit('feedback', `Artwork cache sync queued (job #${res.job_id}).`);
    await loadArtworkStats();
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Artwork cache sync failed.');
  } finally {
    artworkBusy.value = null;
  }
}

async function confirmClearArtwork(): Promise<void> {
  artworkBusy.value = 'clear';
  clearArtworkError.value = null;
  emit('error', '');
  emit('feedback', '');
  try {
    const res = await clearArtworkCache();
    clearArtworkOpen.value = false;
    emit('feedback', `Cleared ${res.cleared_rows} cached artwork entries and queued rebuild.`);
    await loadArtworkStats();
  } catch (err) {
    clearArtworkError.value =
      err instanceof ApiClientError ? err.message : 'Failed to clear artwork cache.';
  } finally {
    artworkBusy.value = null;
  }
}

useSseEvent('job.completed', (ev) => {
  if (ev.kind === 'artwork_sync') {
    void loadArtworkStats();
  }
});

onMounted(() => {
  void loadArtworkStats();
});

defineExpose({ loadArtworkStats });
</script>

<template>
  <form class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="emit('save')">
    <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <span class="micro-label inline-flex items-center gap-1.5">
        <Image class="h-3.5 w-3.5 shrink-0 text-accent" />
        <span>LOCAL ARTWORK CACHE</span>
      </span>
      <span
        class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
        :class="enabled ? 'bg-ok-soft text-ok' : 'bg-card text-muted border border-border'"
      >
        {{ enabled ? 'Enabled' : 'Disabled' }}
      </span>
    </header>

    <div class="p-4 space-y-4">
      <p class="text-xs text-muted">
        Caches posters, backdrops, banners, clearlogos, season posters, and collection artwork locally under <span class="font-mono text-fg">media_cover/</span> (JPEG &amp; alpha-preserving PNG) for fast offline UI loading and Radarr/Sonarr v3 <span class="font-mono text-fg">MediaCover</span> / <span class="font-mono text-fg">MediaCoverProxy</span> parity.
      </p>

      <div v-if="artworkStats" class="grid grid-cols-2 sm:grid-cols-4 gap-2.5">
        <div class="rounded-ui border border-border bg-bg p-3 min-w-0">
          <div class="micro-label">CACHED</div>
          <div class="mt-0.5 font-mono text-base font-semibold text-fg tabular-nums">
            {{ formatNumber(artworkStats.cached_items) }}
          </div>
        </div>
        <div class="rounded-ui border border-border bg-bg p-3 min-w-0">
          <div class="micro-label">PENDING</div>
          <div class="mt-0.5 font-mono text-base font-semibold text-fg tabular-nums">
            {{ formatNumber(artworkStats.pending_items) }}
          </div>
        </div>
        <div class="rounded-ui border border-border bg-bg p-3 min-w-0">
          <div class="micro-label">FAILED</div>
          <div
            class="mt-0.5 font-mono text-base font-semibold tabular-nums"
            :class="artworkStats.failed_items > 0 ? 'text-warn' : 'text-fg'"
          >
            {{ formatNumber(artworkStats.failed_items) }}
          </div>
        </div>
        <div class="rounded-ui border border-border bg-bg p-3 min-w-0">
          <div class="micro-label">DISK USAGE</div>
          <div class="mt-0.5 font-mono text-base font-semibold text-fg tabular-nums">
            {{ formatBytes(artworkStats.total_bytes) }}
          </div>
        </div>
      </div>

      <div class="flex flex-wrap gap-4 pt-1">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="enabled" type="checkbox" class="accent-[var(--accent)]" />
          <span>Enable Local Artwork Cache (MediaCover)</span>
        </label>
        <label
          class="inline-flex items-center gap-2 text-xs"
          :class="enabled ? 'text-fg cursor-pointer' : 'text-muted cursor-not-allowed'"
        >
          <input
            v-model="seasonPosters"
            type="checkbox"
            class="accent-[var(--accent)]"
            :disabled="!enabled"
          />
          <span>Cache TV Season Posters</span>
        </label>
      </div>

      <label class="block max-w-xs space-y-1">
        <span class="micro-label">Soft Cache Cap (MB, 0 = Unlimited)</span>
        <input
          v-model.number="maxMb"
          type="number"
          min="0"
          max="1048576"
          step="1"
          class="field font-mono text-base sm:text-sm"
        />
      </label>
    </div>

    <footer class="border-t border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="props.saving || Boolean(artworkBusy)"
          @click="handleSyncArtwork"
        >
          <Loader2 v-if="artworkBusy === 'sync'" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Sync Missing</span>
        </button>
        <button
          v-if="canClearArtwork"
          type="button"
          class="btn btn-sm text-err hover:border-err/60"
          :disabled="props.saving || Boolean(artworkBusy)"
          @click="clearArtworkError = null; clearArtworkOpen = true"
        >
          <Loader2 v-if="artworkBusy === 'clear'" class="h-3.5 w-3.5 animate-spin" />
          <Trash2 v-else class="h-3.5 w-3.5" />
          <span>Clear &amp; Rebuild Cache</span>
        </button>
      </div>
      <button type="submit" class="btn btn-primary" :disabled="props.saving || Boolean(artworkBusy)">
        <Loader2 v-if="props.saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>Save Artwork Settings</span>
      </button>
    </footer>

    <ConfirmModal
      :open="clearArtworkOpen"
      title="Clear & Rebuild Artwork Cache?"
      message="Delete all locally cached JPEG files under media_cover/ and reset every artwork entry to pending so the background worker re-downloads them from upstream?"
      confirm-label="Clear & Rebuild"
      danger
      :busy="artworkBusy === 'clear'"
      :error="clearArtworkError"
      @close="clearArtworkOpen = false; clearArtworkError = null"
      @confirm="confirmClearArtwork"
    />
  </form>
</template>

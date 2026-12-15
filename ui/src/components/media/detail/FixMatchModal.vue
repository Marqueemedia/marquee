<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import { Loader2, Search } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  lookupMedia,
  rematchMediaItem,
  type MediaItemDetailResponse,
  type MediaLookupResult,
} from '@/api/media';
import { ApiClientError } from '@/lib/api';
import { parseLookupInput } from '@/lib/formUtils';

const props = defineProps<{
  open: boolean;
  media: MediaItemDetailResponse;
  canManage: boolean;
}>();

const emit = defineEmits<{
  close: [];
  matched: [updated: MediaItemDetailResponse, tmdbId: number];
}>();

const query = ref('');
const searching = ref(false);
const applyingTmdbId = ref<number | null>(null);
const confirmHit = ref<MediaLookupResult | null>(null);
const results = ref<MediaLookupResult[]>([]);
const error = ref('');

let searchSeq = 0;

const currentTmdbId = computed<number | null>(() => {
  const provider = props.media.media_type === 'movie' ? 'tmdb_movie' : 'tmdb_tv';
  const raw = props.media.external_ids.find((e) => e.provider === provider)?.external_id;
  const n = raw ? Number(raw) : NaN;
  return Number.isInteger(n) && n > 0 ? n : null;
});

function isCurrentMatch(hit: MediaLookupResult): boolean {
  return Boolean(hit.tmdb_id && currentTmdbId.value && hit.tmdb_id === currentTmdbId.value);
}

function isOtherLibraryItem(hit: MediaLookupResult): boolean {
  return Boolean(
    hit.local_media_item_id && String(hit.local_media_item_id) !== String(props.media.id),
  );
}

async function runSearch(): Promise<void> {
  const raw = query.value.trim();
  if (!raw) return;
  const seq = ++searchSeq;
  const itemId = String(props.media.id);
  searching.value = true;
  error.value = '';
  confirmHit.value = null;
  try {
    const parsed = parseLookupInput(raw);
    const hits = await lookupMedia({
      media_type: props.media.media_type,
      ...parsed,
    });
    if (seq !== searchSeq || String(props.media.id) !== itemId) return;
    results.value = hits.filter((h) => Boolean(h.tmdb_id));
  } catch (err) {
    if (seq !== searchSeq || String(props.media.id) !== itemId) return;
    error.value = err instanceof ApiClientError ? err.message : 'TMDB lookup failed.';
  } finally {
    if (seq === searchSeq && String(props.media.id) === itemId) {
      searching.value = false;
    }
  }
}

function requestMatch(hit: MediaLookupResult): void {
  if (!props.canManage || !hit.tmdb_id || applyingTmdbId.value !== null || isCurrentMatch(hit)) {
    return;
  }
  confirmHit.value = hit;
}

async function applyMatch(hit: MediaLookupResult): Promise<void> {
  if (!props.canManage || !hit.tmdb_id || applyingTmdbId.value !== null || isCurrentMatch(hit)) {
    return;
  }
  const itemId = String(props.media.id);
  const mergeIfExists = isOtherLibraryItem(hit);
  applyingTmdbId.value = hit.tmdb_id;
  error.value = '';
  try {
    const updated = await rematchMediaItem(itemId, {
      tmdb_id: hit.tmdb_id,
      ...(mergeIfExists ? { merge_if_exists: true } : {}),
    });
    if (String(props.media.id) !== itemId) return;
    confirmHit.value = null;
    emit('matched', updated, hit.tmdb_id);
    emit('close');
  } catch (err) {
    if (String(props.media.id) !== itemId) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to re-match item.';
  } finally {
    if (String(props.media.id) === itemId) applyingTmdbId.value = null;
  }
}

watch(
  () => [props.open, props.media.id] as const,
  ([isOpen]) => {
    if (!isOpen) {
      searchSeq += 1;
      confirmHit.value = null;
      return;
    }
    query.value = props.media.title;
    results.value = [];
    confirmHit.value = null;
    error.value = '';
    void runSearch();
  },
);
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Fix Match (Identify via TMDB)"
    size="md"
    :busy="applyingTmdbId !== null"
    @close="emit('close')"
  >
    <div class="space-y-3">
      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
      <form class="flex gap-2" @submit.prevent="runSearch">
        <input
          v-model="query"
          type="search"
          aria-label="Search TMDB title or external ID"
          class="field text-base sm:text-sm flex-1"
          placeholder="Search TMDB title or paste tmdb:12345 / tt1234567…"
        />
        <button type="submit" class="btn btn-primary shrink-0" :disabled="searching">
          <Loader2 v-if="searching" class="h-3.5 w-3.5 animate-spin" />
          <Search v-else class="h-3.5 w-3.5" />
          <span>Search</span>
        </button>
      </form>

      <div
        v-if="confirmHit"
        class="border border-warn/40 bg-warn-soft rounded-ui p-3 space-y-2 text-xs"
        role="alert"
      >
        <div class="font-semibold text-fg">
          <template v-if="isOtherLibraryItem(confirmHit)">
            Merge "{{ media.title }}" into "{{ confirmHit.title }}"
            <span v-if="confirmHit.year" class="font-mono text-muted">({{ confirmHit.year }})</span>
            (TMDB #{{ confirmHit.tmdb_id }})?
          </template>
          <template v-else>
            Re-match "{{ media.title }}" to "{{ confirmHit.title }}"
            <span v-if="confirmHit.year" class="font-mono text-muted">({{ confirmHit.year }})</span>
            (TMDB #{{ confirmHit.tmdb_id }})?
          </template>
        </div>
        <p class="text-muted">
          <template v-if="isOtherLibraryItem(confirmHit)">
            Another media item in your library already uses this TMDB ID. Confirming will attach this item's
            folder(s) and files as a version on the existing title and remove this duplicate entry.
          </template>
          <template v-else>
            This will replace metadata, artwork, external IDs, and episode metadata for this item.
          </template>
        </p>
        <div class="flex flex-wrap items-center justify-end gap-2">
          <RouterLink
            v-if="isOtherLibraryItem(confirmHit) && confirmHit.local_media_item_id"
            :to="`/media/${confirmHit.local_media_item_id}`"
            class="btn btn-sm"
            @click="emit('close')"
          >
            View Existing
          </RouterLink>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="applyingTmdbId !== null"
            @click="confirmHit = null"
          >
            Cancel
          </button>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="applyingTmdbId !== null"
            @click="applyMatch(confirmHit)"
          >
            <Loader2 v-if="applyingTmdbId === confirmHit.tmdb_id" class="h-3.5 w-3.5 animate-spin" />
            <span>{{ isOtherLibraryItem(confirmHit) ? 'Confirm Merge' : 'Confirm Match' }}</span>
          </button>
        </div>
      </div>

      <div
        v-if="results.length === 0 && !searching"
        class="py-8 text-center text-xs font-mono text-muted"
      >
        No matching titles found on TMDB.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui bg-bg max-h-80 overflow-y-auto">
        <div
          v-for="hit in results"
          :key="`${hit.tmdb_id}-${hit.title}`"
          class="p-2.5 flex items-center justify-between gap-3 text-xs"
        >
          <div class="flex items-center gap-2.5 min-w-0">
            <img
              v-if="hit.poster_url"
              :src="hit.poster_url"
              :alt="hit.title"
              loading="lazy"
              decoding="async"
              referrerpolicy="no-referrer"
              class="h-12 w-8 object-cover rounded-[2px] border border-border shrink-0"
            />
            <div class="min-w-0">
              <div class="font-semibold text-fg truncate">
                {{ hit.title }} <span v-if="hit.year" class="font-mono text-muted">({{ hit.year }})</span>
              </div>
              <div v-if="hit.tmdb_id" class="font-mono text-[10px] text-muted">TMDB #{{ hit.tmdb_id }}</div>
              <div v-if="hit.overview" class="text-[11px] text-muted line-clamp-2">{{ hit.overview }}</div>
            </div>
          </div>
          <span
            v-if="isCurrentMatch(hit)"
            class="px-2 py-1 font-mono text-[10px] uppercase border border-ok/40 bg-ok-soft text-ok rounded-chip shrink-0"
          >
            Current
          </span>
          <div v-else-if="isOtherLibraryItem(hit)" class="flex items-center gap-1.5 shrink-0">
            <RouterLink
              v-if="hit.local_media_item_id"
              :to="`/media/${hit.local_media_item_id}`"
              class="px-2 py-1 font-mono text-[10px] uppercase border border-border bg-obi text-muted hover:text-fg rounded-chip shrink-0"
              title="View existing library item with this TMDB ID"
              @click="emit('close')"
            >
              In Library
            </RouterLink>
            <button
              v-if="canManage"
              type="button"
              class="btn btn-sm btn-primary shrink-0"
              :disabled="!hit.tmdb_id || applyingTmdbId !== null"
              title="Merge this item's files as a version on the existing library item"
              @click="requestMatch(hit)"
            >
              <Loader2 v-if="applyingTmdbId === hit.tmdb_id" class="h-3.5 w-3.5 animate-spin" />
              <span>Merge</span>
            </button>
          </div>
          <button
            v-else
            type="button"
            class="btn btn-sm btn-primary shrink-0"
            :disabled="!hit.tmdb_id || applyingTmdbId !== null"
            @click="requestMatch(hit)"
          >
            <Loader2 v-if="applyingTmdbId === hit.tmdb_id" class="h-3.5 w-3.5 animate-spin" />
            <span>Match</span>
          </button>
        </div>
      </div>
    </div>
  </ArchitecturalModal>
</template>

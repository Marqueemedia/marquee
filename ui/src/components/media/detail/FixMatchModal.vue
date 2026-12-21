<script setup lang="ts">
/**
 * Modal for manually re-matching or merging an existing movie, series, or anime item.
 *
 * Searches via `/api/v1/media/lookup` (TVDB-first for Series/Anime, TMDB for Movies) and submits
 * `{ tmdb_id, tvdb_id, merge_if_exists }` to `/api/v1/media/{id}/rematch`.
 */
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
  matched: [updated: MediaItemDetailResponse, matchLabel: string];
}>();

const query = ref('');
const searching = ref(false);
const applyingKey = ref<string | null>(null);
const confirmHit = ref<MediaLookupResult | null>(null);
const results = ref<MediaLookupResult[]>([]);
const error = ref('');

let searchSeq = 0;

const isSeries = computed(() => props.media.media_type !== 'movie');

const currentTmdbId = computed<number | null>(() => {
  const provider = props.media.media_type === 'movie' ? 'tmdb_movie' : 'tmdb_tv';
  const raw = props.media.external_ids.find((e) => e.provider === provider)?.external_id;
  const n = raw ? Number(raw) : NaN;
  return Number.isInteger(n) && n > 0 ? n : null;
});

const currentTvdbId = computed<number | null>(() => {
  if (!isSeries.value) return null;
  const raw = props.media.external_ids.find((e) => e.provider === 'tvdb')?.external_id;
  const n = raw ? Number(raw) : NaN;
  return Number.isInteger(n) && n > 0 ? n : null;
});

function canMatchHit(hit: MediaLookupResult): boolean {
  return isSeries.value ? Boolean(hit.tvdb_id || hit.tmdb_id) : Boolean(hit.tmdb_id);
}

function hitMatchKey(hit: MediaLookupResult): string {
  if (isSeries.value && hit.tvdb_id) return `tvdb:${hit.tvdb_id}`;
  if (hit.tmdb_id) return `tmdb:${hit.tmdb_id}`;
  return `title:${hit.title}`;
}

function hitIdLabel(hit: MediaLookupResult): string {
  const parts: string[] = [];
  if (isSeries.value && hit.tvdb_id) parts.push(`TVDB #${hit.tvdb_id}`);
  if (hit.tmdb_id) parts.push(`TMDB #${hit.tmdb_id}`);
  return parts.join(' · ') || 'External Match';
}

function isCurrentMatch(hit: MediaLookupResult): boolean {
  if (isSeries.value && hit.tvdb_id && currentTvdbId.value && hit.tvdb_id === currentTvdbId.value) {
    return true;
  }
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
    results.value = hits.filter(canMatchHit);
  } catch (err) {
    if (seq !== searchSeq || String(props.media.id) !== itemId) return;
    error.value = err instanceof ApiClientError ? err.message : 'Metadata lookup failed.';
  } finally {
    if (seq === searchSeq) {
      searching.value = false;
    }
  }
}

function requestMatch(hit: MediaLookupResult): void {
  if (!props.canManage || !canMatchHit(hit) || applyingKey.value !== null || isCurrentMatch(hit)) {
    return;
  }
  confirmHit.value = hit;
}

async function applyMatch(hit: MediaLookupResult): Promise<void> {
  if (!props.canManage || !canMatchHit(hit) || applyingKey.value !== null || isCurrentMatch(hit)) {
    return;
  }
  const itemId = String(props.media.id);
  const mergeIfExists = isOtherLibraryItem(hit);
  applyingKey.value = hitMatchKey(hit);
  error.value = '';
  try {
    const updated = await rematchMediaItem(itemId, {
      ...(hit.tmdb_id ? { tmdb_id: hit.tmdb_id } : {}),
      ...(isSeries.value && hit.tvdb_id ? { tvdb_id: hit.tvdb_id } : {}),
      ...(mergeIfExists ? { merge_if_exists: true } : {}),
    });
    if (String(props.media.id) !== itemId) return;
    confirmHit.value = null;
    emit('matched', updated, hitIdLabel(hit));
    emit('close');
  } catch (err) {
    if (String(props.media.id) !== itemId) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to re-match item.';
  } finally {
    applyingKey.value = null;
  }
}

watch(
  () => [props.open, props.media.id] as const,
  ([isOpen]) => {
    searching.value = false;
    applyingKey.value = null;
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
    :title="isSeries ? 'Fix Match (Identify via TVDB / TMDB)' : 'Fix Match (Identify via TMDB)'"
    size="md"
    :busy="applyingKey !== null"
    @close="emit('close')"
  >
    <div class="space-y-3">
      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
      <form class="flex gap-2" @submit.prevent="runSearch">
        <input
          v-model="query"
          type="search"
          aria-label="Search title or external ID"
          class="field text-base sm:text-sm flex-1"
          :placeholder="
            isSeries
              ? 'Search title or paste tvdb:81189 / tmdb:1396 / tt0903747…'
              : 'Search TMDB title or paste tmdb:12345 / tt1234567…'
          "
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
            ({{ hitIdLabel(confirmHit) }})?
          </template>
          <template v-else>
            Re-match "{{ media.title }}" to "{{ confirmHit.title }}"
            <span v-if="confirmHit.year" class="font-mono text-muted">({{ confirmHit.year }})</span>
            ({{ hitIdLabel(confirmHit) }})?
          </template>
        </div>
        <p class="text-muted">
          <template v-if="isOtherLibraryItem(confirmHit)">
            Another media item in your library already uses this ID. Confirming will attach this item's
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
            :disabled="applyingKey !== null"
            @click="confirmHit = null"
          >
            Cancel
          </button>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="applyingKey !== null"
            @click="applyMatch(confirmHit)"
          >
            <Loader2 v-if="applyingKey === hitMatchKey(confirmHit)" class="h-3.5 w-3.5 animate-spin" />
            <span>{{ isOtherLibraryItem(confirmHit) ? 'Confirm Merge' : 'Confirm Match' }}</span>
          </button>
        </div>
      </div>

      <div
        v-if="results.length === 0 && !searching"
        class="py-8 text-center text-xs font-mono text-muted"
      >
        No matching titles found.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui bg-bg max-h-80 overflow-y-auto">
        <div
          v-for="hit in results"
          :key="`${hit.tvdb_id ?? ''}-${hit.tmdb_id ?? ''}-${hit.title}`"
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
              <div class="font-mono text-[10px] text-muted">{{ hitIdLabel(hit) }}</div>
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
              title="View existing library item"
              @click="emit('close')"
            >
              In Library
            </RouterLink>
            <button
              v-if="canManage"
              type="button"
              class="btn btn-sm btn-primary shrink-0"
              :disabled="!canMatchHit(hit) || applyingKey !== null"
              title="Merge this item's files as a version on the existing library item"
              @click="requestMatch(hit)"
            >
              <Loader2 v-if="applyingKey === hitMatchKey(hit)" class="h-3.5 w-3.5 animate-spin" />
              <span>Merge</span>
            </button>
          </div>
          <button
            v-else
            type="button"
            class="btn btn-sm btn-primary shrink-0"
            :disabled="!canMatchHit(hit) || applyingKey !== null"
            @click="requestMatch(hit)"
          >
            <Loader2 v-if="applyingKey === hitMatchKey(hit)" class="h-3.5 w-3.5 animate-spin" />
            <span>Match</span>
          </button>
        </div>
      </div>
    </div>
  </ArchitecturalModal>
</template>

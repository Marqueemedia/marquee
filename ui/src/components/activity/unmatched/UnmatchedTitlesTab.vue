<script setup lang="ts">
/**
 * Activity tab for resolving unmatched scanned library titles via TVDB/TMDB lookup and rematch.
 *
 * Supports matching or merging Movies by TMDB ID and Series/Anime by TVDB ID or TMDB ID.
 */
import { ref } from 'vue';
import { RouterLink } from 'vue-router';
import { Film, Link2, Loader2, Search, Tv } from 'lucide-vue-next';
import {
  lookupMedia,
  rematchMediaItem,
  type MediaLookupResult,
  type UnmatchedItemResponse,
} from '@/api/media';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import { parseLookupInput } from '@/lib/formUtils';

defineProps<{
  items: UnmatchedItemResponse[];
  loading: boolean;
  canManage: boolean;
}>();

const emit = defineEmits<{
  matched: [message: string];
  error: [message: string];
}>();

const expandedItemId = ref<string | null>(null);
const searchQueries = ref<Record<string, string>>({});
const searchResults = ref<Record<string, MediaLookupResult[]>>({});
const searchingId = ref<string | null>(null);
const matchingId = ref<string | null>(null);
const confirmMerge = ref<{ itemId: string; hit: MediaLookupResult } | null>(null);
let searchSeq = 0;

function isOtherLibraryItem(item: UnmatchedItemResponse, hit: MediaLookupResult): boolean {
  return Boolean(
    hit.local_media_item_id && String(hit.local_media_item_id) !== String(item.id),
  );
}

function canMatchHit(item: UnmatchedItemResponse, hit: MediaLookupResult): boolean {
  return item.media_type !== 'movie' ? Boolean(hit.tvdb_id || hit.tmdb_id) : Boolean(hit.tmdb_id);
}

function hitMatchKey(item: UnmatchedItemResponse, hit: MediaLookupResult): string {
  if (item.media_type !== 'movie' && hit.tvdb_id) return `tvdb:${hit.tvdb_id}`;
  if (hit.tmdb_id) return `tmdb:${hit.tmdb_id}`;
  return `title:${hit.title}`;
}

function hitIdLabel(item: UnmatchedItemResponse, hit: MediaLookupResult): string {
  const parts: string[] = [];
  if (item.media_type !== 'movie' && hit.tvdb_id) parts.push(`TVDB #${hit.tvdb_id}`);
  if (hit.tmdb_id) parts.push(`TMDB #${hit.tmdb_id}`);
  return parts.join(' · ') || 'External Match';
}

function toggleExpandItem(item: UnmatchedItemResponse): void {
  const id = String(item.id);
  confirmMerge.value = null;
  if (expandedItemId.value === id) {
    expandedItemId.value = null;
    return;
  }
  expandedItemId.value = id;
  if (!searchQueries.value[id]) {
    searchQueries.value = { ...searchQueries.value, [id]: item.title };
  }
  if (!searchResults.value[id]) {
    void searchTmdbForItem(item);
  }
}

async function searchTmdbForItem(item: UnmatchedItemResponse): Promise<void> {
  const seq = ++searchSeq;
  const id = String(item.id);
  const query = (searchQueries.value[id] ?? item.title).trim();
  if (!query) return;
  searchingId.value = id;
  confirmMerge.value = null;
  emit('error', '');
  try {
    const parsed = parseLookupInput(query);
    const hits = await lookupMedia({ media_type: item.media_type, ...parsed });
    if (seq !== searchSeq) return;
    searchResults.value = {
      ...searchResults.value,
      [id]: hits.filter((h) => canMatchHit(item, h)),
    };
  } catch (err) {
    if (seq !== searchSeq) return;
    emit('error', err instanceof ApiClientError ? err.message : 'Metadata lookup failed.');
  } finally {
    if (seq === searchSeq) {
      searchingId.value = null;
    }
  }
}

function requestMatchOrMerge(item: UnmatchedItemResponse, hit: MediaLookupResult): void {
  if (!canMatchHit(item, hit)) return;
  if (isOtherLibraryItem(item, hit)) {
    confirmMerge.value = { itemId: String(item.id), hit };
    return;
  }
  void applyMatch(item, hit, false);
}

async function applyMatch(
  item: UnmatchedItemResponse,
  hit: MediaLookupResult,
  mergeIfExists: boolean,
): Promise<void> {
  if (!canMatchHit(item, hit)) return;
  const id = String(item.id);
  const key = hitMatchKey(item, hit);
  const label = hitIdLabel(item, hit);
  matchingId.value = `${id}:${key}`;
  emit('error', '');
  try {
    await rematchMediaItem(id, {
      ...(hit.tmdb_id ? { tmdb_id: hit.tmdb_id } : {}),
      ...(item.media_type !== 'movie' && hit.tvdb_id ? { tvdb_id: hit.tvdb_id } : {}),
      ...(mergeIfExists ? { merge_if_exists: true } : {}),
    });
    confirmMerge.value = null;
    expandedItemId.value = null;
    emit(
      'matched',
      mergeIfExists
        ? `Merged "${item.title}" into "${hit.title}" (${label}) as a new version.`
        : `Matched "${item.title}" to "${hit.title}" (${label}).`,
    );
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to match title.');
  } finally {
    matchingId.value = null;
  }
}
</script>

<template>
  <section class="space-y-2.5">
    <div
      v-if="!loading && items.length === 0"
      class="border border-dashed border-border rounded-ui py-12 text-center text-sm text-muted"
    >
      All scanned titles are matched.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
      <div v-for="item in items" :key="String(item.id)" class="p-3.5 space-y-3">
        <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2.5">
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-2">
              <component :is="item.media_type === 'movie' ? Film : Tv" class="h-3.5 w-3.5 text-accent shrink-0" />
              <RouterLink :to="`/media/${item.id}`" class="text-sm font-semibold text-fg hover:underline">
                {{ item.title }}
              </RouterLink>
              <span v-if="item.year" class="font-mono text-xs text-muted">({{ item.year }})</span>
              <span v-if="item.library_name" class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip">
                {{ item.library_name }}
              </span>
            </div>
            <div class="font-mono text-[11px] text-muted break-all">
              {{ item.folder_path || item.sample_file || 'No folder path' }} · {{ item.file_count }} file(s) · {{ formatBytes(item.total_size_bytes) }}
            </div>
          </div>
          <button
            v-if="canManage"
            type="button"
            class="btn btn-sm btn-primary shrink-0"
            @click="toggleExpandItem(item)"
          >
            <Link2 class="h-3.5 w-3.5" />
            <span>{{ expandedItemId === String(item.id) ? 'Close Match' : 'Match Title' }}</span>
          </button>
        </div>

        <div
          v-if="expandedItemId === String(item.id)"
          class="border border-border bg-bg rounded-ui p-3 space-y-3"
        >
          <form class="flex gap-2" @submit.prevent="searchTmdbForItem(item)">
            <input
              v-model="searchQueries[String(item.id)]"
              type="search"
              aria-label="Search title or external ID"
              class="field text-base sm:text-sm flex-1"
              :placeholder="
                item.media_type !== 'movie'
                  ? 'Search title or paste tvdb:81189 / tmdb:1396 / tt0903747…'
                  : 'Search TMDB title or paste tmdb:12345 / tt1234567…'
              "
            />
            <button type="submit" class="btn btn-sm" :disabled="searchingId === String(item.id)">
              <Loader2 v-if="searchingId === String(item.id)" class="h-3.5 w-3.5 animate-spin" />
              <Search v-else class="h-3.5 w-3.5" />
              <span>Search</span>
            </button>
          </form>

          <div
            v-if="confirmMerge && confirmMerge.itemId === String(item.id)"
            class="border border-warn/40 bg-warn-soft rounded-ui p-3 space-y-2 text-xs"
            role="alert"
          >
            <div class="font-semibold text-fg">
              Merge "{{ item.title }}" into "{{ confirmMerge.hit.title }}"
              <span v-if="confirmMerge.hit.year" class="font-mono text-muted">
                ({{ confirmMerge.hit.year }})
              </span>
              ({{ hitIdLabel(item, confirmMerge.hit) }})?
            </div>
            <p class="text-muted">
              Another media item in your library already uses this ID. Confirming will attach this
              item's folder(s) and files as a version on the existing title and remove this unmatched entry.
            </p>
            <div class="flex flex-wrap items-center justify-end gap-2">
              <RouterLink
                v-if="confirmMerge.hit.local_media_item_id"
                :to="`/media/${confirmMerge.hit.local_media_item_id}`"
                class="btn btn-sm"
              >
                View Existing
              </RouterLink>
              <button
                type="button"
                class="btn btn-sm"
                :disabled="matchingId !== null"
                @click="confirmMerge = null"
              >
                Cancel
              </button>
              <button
                type="button"
                class="btn btn-sm btn-primary"
                :disabled="matchingId !== null"
                @click="applyMatch(item, confirmMerge.hit, true)"
              >
                <Loader2
                  v-if="matchingId === `${item.id}:${hitMatchKey(item, confirmMerge.hit)}`"
                  class="h-3.5 w-3.5 animate-spin"
                />
                <span>Confirm Merge</span>
              </button>
            </div>
          </div>

          <div v-if="(searchResults[String(item.id)] ?? []).length === 0 && searchingId !== String(item.id)" class="text-xs font-mono text-muted">
            No matching results yet. Try refining the title.
          </div>
          <div v-else class="divide-y divide-border border border-border rounded-ui bg-card max-h-64 overflow-y-auto">
            <div
              v-for="hit in searchResults[String(item.id)] ?? []"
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
                  <div class="font-mono text-[10px] text-muted">{{ hitIdLabel(item, hit) }}</div>
                  <div v-if="hit.overview" class="text-[11px] text-muted line-clamp-2">{{ hit.overview }}</div>
                </div>
              </div>
              <div v-if="isOtherLibraryItem(item, hit)" class="flex items-center gap-1.5 shrink-0">
                <RouterLink
                  v-if="hit.local_media_item_id"
                  :to="`/media/${hit.local_media_item_id}`"
                  class="px-2 py-1 font-mono text-[10px] uppercase border border-border bg-obi text-muted hover:text-fg rounded-chip shrink-0"
                  title="View existing library item"
                >
                  In Library
                </RouterLink>
                <button
                  type="button"
                  class="btn btn-sm btn-primary shrink-0"
                  :disabled="!canMatchHit(item, hit) || matchingId !== null"
                  title="Merge this item's files as a version on the existing library item"
                  @click="requestMatchOrMerge(item, hit)"
                >
                  <Loader2 v-if="matchingId === `${item.id}:${hitMatchKey(item, hit)}`" class="h-3.5 w-3.5 animate-spin" />
                  <span>Merge</span>
                </button>
              </div>
              <button
                v-else
                type="button"
                class="btn btn-sm btn-primary shrink-0"
                :disabled="!canMatchHit(item, hit) || matchingId !== null"
                @click="requestMatchOrMerge(item, hit)"
              >
                <Loader2 v-if="matchingId === `${item.id}:${hitMatchKey(item, hit)}`" class="h-3.5 w-3.5 animate-spin" />
                <span>Select</span>
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>

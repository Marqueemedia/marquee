<script setup lang="ts">
/**
 * Movie Night Matchmaker view (`/discover/matchmaker` and `/matchmaker/:code`).
 *
 * Provides household Watchlist Venn overlap across 2–6 opted-in users and live SSE-synced
 * swipe rooms (`matchmaker.room_updated`, `matchmaker.matched`) with zero DB churn.
 * Requires `library.view` or `requests.create`; swipe room mutations require an interactive session.
 */
import { computed, onMounted, ref, watch } from 'vue';
import { RouterLink, useRoute } from 'vue-router';
import { useI18n } from 'vue-i18n';
import {
  Check,
  Copy,
  Film,
  Heart,
  Loader2,
  LogOut,
  Play,
  Sparkles,
  Star,
  Users,
} from 'lucide-vue-next';
import MatchmakerSwipeDeck from '@/components/discover/MatchmakerSwipeDeck.vue';
import {
  createMatchmakerRoom,
  getMatchmakerOverlap,
  getMatchmakerRoom,
  getMatchmakerUsers,
  joinMatchmakerRoom,
  leaveMatchmakerRoom,
  voteMatchmakerRoom,
  type MatchmakerHouseholdUserResponse,
  type MatchmakerOverlapItemResponse,
  type MatchmakerRoomResponse,
  type MatchmakerVoteChoiceDto,
} from '@/api/matchmaker';
import { useSseEvent } from '@/composables/useSseEvent';
import { errorMessage, isApiClientError, resolveBasePath } from '@/lib/api';
import { resolveMediaImageUrl } from '@/lib/artwork';

const { t } = useI18n();
const route = useRoute();

const activeTab = ref<'overlap' | 'room'>('overlap');
const loadingUsers = ref(true);
const users = ref<MatchmakerHouseholdUserResponse[]>([]);
const selectedPeerIds = ref<string[]>([]);

const mediaType = ref<'all' | 'movie' | 'tv'>('all');
const availableOnly = ref(false);
const maxRuntime = ref('');
const genreFilter = ref('');

const loadingOverlap = ref(false);
const overlapItems = ref<MatchmakerOverlapItemResponse[]>([]);
const overlapRan = ref(false);

const joinCodeInput = ref('');
const room = ref<MatchmakerRoomResponse | null>(null);
const roomBusy = ref(false);
const voting = ref(false);
const matchToast = ref<string | null>(null);
const feedbackMsg = ref('');
const errorMsg = ref('');
let roomFetchSeq = 0;

const selfUser = computed(() => users.value.find((u) => u.is_self) ?? null);
const peers = computed(() => users.value.filter((u) => !u.is_self));
const isHost = computed(
  () => room.value !== null && selfUser.value !== null && room.value.host_user_id === selfUser.value.user_id,
);

function togglePeer(userId: string): void {
  if (selectedPeerIds.value.includes(userId)) {
    selectedPeerIds.value = selectedPeerIds.value.filter((id) => id !== userId);
  } else if (selectedPeerIds.value.length < 5) {
    selectedPeerIds.value = [...selectedPeerIds.value, userId];
  }
}

function parsedMaxRuntime(): number | undefined {
  const n = Number(maxRuntime.value.trim());
  return Number.isInteger(n) && n > 0 && n <= 1000 ? n : undefined;
}

function itemRoute(item: MatchmakerOverlapItemResponse): string {
  if (item.is_available_now && item.media_item_id) {
    return `/media/${item.media_item_id}`;
  }
  const routeType = item.media_type === 'tv' ? 'series' : 'movie';
  return `/discover/${routeType}/${item.tmdb_id}`;
}

async function loadUsers(): Promise<void> {
  loadingUsers.value = true;
  errorMsg.value = '';
  try {
    users.value = await getMatchmakerUsers();
    if (selectedPeerIds.value.length === 0 && peers.value.length === 1) {
      selectedPeerIds.value = [peers.value[0].user_id];
    }
  } catch (err) {
    errorMsg.value = errorMessage(err, 'Unable to load household members.');
  } finally {
    loadingUsers.value = false;
  }
}

async function findOverlap(): Promise<void> {
  if (selectedPeerIds.value.length === 0) {
    errorMsg.value = t('discover.matchmaker.selectMoreUsers');
    return;
  }
  loadingOverlap.value = true;
  errorMsg.value = '';
  try {
    const res = await getMatchmakerOverlap({
      user_ids: selectedPeerIds.value.join(','),
      media_type: mediaType.value === 'all' ? undefined : mediaType.value,
      available_only: availableOnly.value,
      max_runtime_mins: parsedMaxRuntime(),
      genre: genreFilter.value.trim() || undefined,
      limit: 30,
    });
    overlapItems.value = res.items;
    overlapRan.value = true;
  } catch (err) {
    errorMsg.value = errorMessage(err, 'Failed to compute watchlist overlap.');
  } finally {
    loadingOverlap.value = false;
  }
}

async function startRoom(): Promise<void> {
  roomBusy.value = true;
  errorMsg.value = '';
  feedbackMsg.value = '';
  matchToast.value = null;
  roomFetchSeq += 1;
  try {
    room.value = await createMatchmakerRoom({
      seed_user_ids: selectedPeerIds.value,
      media_type: mediaType.value === 'all' ? null : mediaType.value,
      available_only: availableOnly.value,
      max_runtime_mins: parsedMaxRuntime() ?? null,
      genre: genreFilter.value.trim() || null,
      deck_size: 18,
    });
    activeTab.value = 'room';
  } catch (err) {
    errorMsg.value = errorMessage(err, 'Unable to create swipe room.');
  } finally {
    roomBusy.value = false;
  }
}

async function joinRoomByCode(rawCode?: string): Promise<void> {
  const code = (rawCode ?? joinCodeInput.value).trim().toUpperCase();
  if (!code) return;
  roomBusy.value = true;
  errorMsg.value = '';
  feedbackMsg.value = '';
  matchToast.value = null;
  roomFetchSeq += 1;
  try {
    room.value = await joinMatchmakerRoom(code);
    joinCodeInput.value = '';
    activeTab.value = 'room';
  } catch (err) {
    errorMsg.value = errorMessage(err, 'Unable to join room.');
  } finally {
    roomBusy.value = false;
  }
}

async function refreshActiveRoom(): Promise<void> {
  const targetCode = room.value?.code;
  if (!targetCode) return;
  const seq = ++roomFetchSeq;
  try {
    const fresh = await getMatchmakerRoom(targetCode);
    if (seq !== roomFetchSeq || room.value?.code !== targetCode) return;
    room.value = fresh;
  } catch (err) {
    if (seq !== roomFetchSeq || room.value?.code !== targetCode) return;
    if (isApiClientError(err, 404) || isApiClientError(err, 403)) {
      room.value = null;
      feedbackMsg.value = 'Matchmaker room has ended.';
    }
  }
}

async function castVote(payload: {
  media_type: string;
  tmdb_id: number;
  choice: MatchmakerVoteChoiceDto;
}): Promise<void> {
  if (!room.value || voting.value) return;
  voting.value = true;
  errorMsg.value = '';
  try {
    const prevCount = room.value.matches.length;
    const updated = await voteMatchmakerRoom(room.value.code, payload);
    room.value = updated;
    if (updated.matches.length > prevCount) {
      const latest = updated.matches[updated.matches.length - 1];
      matchToast.value = `It's a match: ${latest.title}!`;
    }
  } catch (err) {
    errorMsg.value = errorMessage(err, 'Failed to record vote.');
  } finally {
    voting.value = false;
  }
}

async function exitRoom(): Promise<void> {
  if (!room.value) return;
  roomBusy.value = true;
  errorMsg.value = '';
  roomFetchSeq += 1;
  try {
    await leaveMatchmakerRoom(room.value.code);
    room.value = null;
    matchToast.value = null;
  } catch (err) {
    errorMsg.value = errorMessage(err, 'Failed to leave room.');
  } finally {
    roomBusy.value = false;
  }
}

async function copyRoomLink(): Promise<void> {
  if (!room.value) return;
  const base = resolveBasePath();
  const link = new URL(
    `${base}/discover/matchmaker?code=${encodeURIComponent(room.value.code)}`,
    window.location.origin,
  ).toString();
  try {
    await navigator.clipboard.writeText(link);
    feedbackMsg.value = t('discover.matchmaker.copied');
  } catch {
    feedbackMsg.value = link;
  }
}

useSseEvent('matchmaker.room_updated', (ev) => {
  if (!room.value || ev.room_code !== room.value.code) return;
  if (ev.closed) {
    room.value = null;
    feedbackMsg.value = 'Matchmaker room has ended.';
    return;
  }
  void refreshActiveRoom();
});

useSseEvent('matchmaker.matched', (ev) => {
  if (!room.value || ev.room_code !== room.value.code) return;
  matchToast.value = `It's a match: ${ev.title}!`;
  void refreshActiveRoom();
});

useSseEvent('system.resync', () => {
  void refreshActiveRoom();
});

watch(
  () => route.query.code,
  (raw) => {
    const next = typeof raw === 'string' ? raw.trim().toUpperCase() : '';
    if (next && room.value?.code !== next) {
      activeTab.value = 'room';
      void joinRoomByCode(next);
    }
  },
);

onMounted(async () => {
  await loadUsers();
  const code = typeof route.query.code === 'string' ? route.query.code.trim() : '';
  if (code) {
    activeTab.value = 'room';
    await joinRoomByCode(code);
  }
});
</script>

<template>
  <div class="space-y-5 min-w-0">
    <!-- Header -->
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div class="space-y-1 min-w-0">
        <h1 class="text-lg font-semibold tracking-tight text-fg flex items-center gap-2">
          <Sparkles class="h-4.5 w-4.5 text-accent shrink-0" />
          <span>{{ t('discover.matchmaker.title') }}</span>
        </h1>
        <p class="text-xs text-muted">{{ t('discover.matchmaker.subtitle') }}</p>
      </div>
      <RouterLink to="/discover" class="btn">← Back to Discover</RouterLink>
    </div>

    <div
      v-if="selfUser && !selfUser.share_watch_profile_in_household"
      class="border border-warn/40 bg-warn-soft px-3.5 py-2.5 text-xs text-warn rounded-ui flex flex-wrap items-center justify-between gap-2"
    >
      <span>{{ t('discover.matchmaker.optOutHint') }}</span>
      <RouterLink to="/account/profile" class="underline font-medium shrink-0">Privacy Settings</RouterLink>
    </div>

    <div v-if="matchToast" role="status" class="border border-ok/40 bg-ok-soft px-3.5 py-2.5 text-xs font-mono text-ok rounded-ui flex items-center gap-2">
      <Heart class="h-4 w-4 shrink-0" />
      <span>{{ matchToast }}</span>
    </div>
    <div v-if="feedbackMsg" role="status" class="border border-ok/40 bg-ok-soft px-3.5 py-2.5 text-xs font-mono text-ok rounded-ui">
      {{ feedbackMsg }}
    </div>
    <div v-if="errorMsg" role="alert" class="border border-err/50 bg-err-soft px-3.5 py-2.5 text-xs text-err rounded-ui">
      {{ errorMsg }}
    </div>

    <!-- Mode Tabs -->
    <div role="tablist" aria-label="Matchmaker mode" class="flex items-center gap-1.5 border-b border-border pb-2 overflow-x-auto">
      <button
        role="tab"
        :aria-selected="activeTab === 'overlap'"
        type="button"
        class="px-3 py-1.5 text-xs font-medium rounded-ui cursor-pointer whitespace-nowrap"
        :class="activeTab === 'overlap' ? 'bg-accent text-accent-fg' : 'text-muted hover:text-fg hover:bg-obi'"
        @click="activeTab = 'overlap'"
      >
        {{ t('discover.matchmaker.tabs.overlap') }}
      </button>
      <button
        role="tab"
        :aria-selected="activeTab === 'room'"
        type="button"
        class="px-3 py-1.5 text-xs font-medium rounded-ui cursor-pointer whitespace-nowrap"
        :class="activeTab === 'room' ? 'bg-accent text-accent-fg' : 'text-muted hover:text-fg hover:bg-obi'"
        @click="activeTab = 'room'"
      >
        {{ t('discover.matchmaker.tabs.room') }}
        <span v-if="room" class="ml-1 font-mono text-[10px]">({{ room.code }})</span>
      </button>
    </div>

    <!-- Shared Household Picker & Filters -->
    <section v-if="!room || activeTab === 'overlap'" class="border border-border bg-card rounded-ui p-4 space-y-4">
      <div class="space-y-2">
        <div class="flex items-center gap-2 text-xs font-mono uppercase text-muted">
          <Users class="h-3.5 w-3.5" />
          <span>{{ t('discover.matchmaker.pickUsers') }}</span>
        </div>
        <div v-if="loadingUsers" class="flex items-center gap-2 text-xs text-muted">
          <Loader2 class="h-3.5 w-3.5 animate-spin" />
          Loading household…
        </div>
        <div v-else class="flex flex-wrap gap-2">
          <span
            v-if="selfUser"
            class="inline-flex items-center gap-1.5 rounded-chip border border-accent bg-accent-soft px-3 py-1 text-xs font-mono text-accent"
          >
            <Check class="h-3 w-3" />
            {{ selfUser.username }} (you · {{ selfUser.watchlist_count }})
          </span>
          <button
            v-for="peer in peers"
            :key="peer.user_id"
            type="button"
            class="inline-flex items-center gap-1.5 rounded-chip border px-3 py-1 text-xs font-mono cursor-pointer transition-colors"
            :class="
              selectedPeerIds.includes(peer.user_id)
                ? 'border-accent bg-accent text-accent-fg'
                : 'border-border bg-bg text-fg hover:border-border-strong'
            "
            @click="togglePeer(peer.user_id)"
          >
            <span>{{ peer.username }} ({{ peer.watchlist_count }})</span>
          </button>
        </div>
      </div>

      <div class="grid gap-3 sm:grid-cols-4 items-end">
        <label class="space-y-1">
          <span class="block text-[11px] font-mono uppercase text-muted">{{ t('discover.matchmaker.filters.mediaType') }}</span>
          <select v-model="mediaType" class="field w-full text-base sm:text-sm">
            <option value="all">All</option>
            <option value="movie">Movies</option>
            <option value="tv">TV Shows</option>
          </select>
        </label>
        <label class="space-y-1">
          <span class="block text-[11px] font-mono uppercase text-muted">{{ t('discover.matchmaker.filters.maxRuntime') }}</span>
          <input
            v-model="maxRuntime"
            type="number"
            min="1"
            max="1000"
            placeholder="e.g. 120"
            class="field w-full text-base sm:text-sm"
          />
        </label>
        <label class="space-y-1">
          <span class="block text-[11px] font-mono uppercase text-muted">{{ t('discover.matchmaker.filters.genre') }}</span>
          <input
            v-model="genreFilter"
            type="text"
            placeholder="e.g. Sci-Fi"
            class="field w-full text-base sm:text-sm"
          />
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg pb-2 cursor-pointer select-none">
          <input v-model="availableOnly" type="checkbox" class="accent-accent" />
          <span>{{ t('discover.matchmaker.filters.availableOnly') }}</span>
        </label>
      </div>

      <div class="flex flex-wrap items-center gap-2 pt-2 border-t border-border">
        <button type="button" class="btn btn-primary" :disabled="loadingOverlap" @click="findOverlap">
          <Loader2 v-if="loadingOverlap" class="h-3.5 w-3.5 animate-spin" />
          <span>{{ t('discover.matchmaker.findOverlap') }}</span>
        </button>
        <button type="button" class="btn" :disabled="roomBusy" @click="startRoom">
          <Loader2 v-if="roomBusy" class="h-3.5 w-3.5 animate-spin" />
          <Play v-else class="h-3.5 w-3.5" />
          <span>{{ t('discover.matchmaker.startRoom') }}</span>
        </button>
      </div>
    </section>

    <!-- Overlap Results Grid -->
    <template v-if="activeTab === 'overlap'">
      <div
        v-if="overlapRan && overlapItems.length === 0"
        class="border border-border bg-card rounded-ui p-8 text-center text-xs text-muted"
      >
        {{ t('discover.matchmaker.emptyOverlap') }}
      </div>
      <div
        v-else-if="overlapItems.length > 0"
        class="grid gap-3 grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5"
      >
        <RouterLink
          v-for="item in overlapItems"
          :key="`${item.media_type}:${item.tmdb_id}`"
          :to="itemRoute(item)"
          class="group border border-border bg-card rounded-ui overflow-hidden hover:border-border-strong transition-colors flex flex-col"
        >
          <div class="relative aspect-[2/3] bg-obi overflow-hidden">
            <img
              v-if="item.poster_url"
              :src="resolveMediaImageUrl(item.poster_url) ?? undefined"
              :alt="item.title"
              class="h-full w-full object-cover"
            />
            <div v-else class="flex h-full w-full items-center justify-center">
              <Film class="h-8 w-8 text-subtle" />
            </div>
            <span class="absolute top-1.5 right-1.5 rounded-chip border border-accent/40 bg-accent-soft px-1.5 py-0.5 font-mono text-[10px] font-medium text-accent">
              {{ item.shared_user_count }} match
            </span>
            <span
              v-if="item.is_available_now"
              class="absolute bottom-1.5 left-1.5 rounded-chip border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] font-medium text-ok"
            >
              On Server
            </span>
          </div>
          <div class="p-2.5 space-y-1 flex-1">
            <div class="text-xs font-semibold text-fg line-clamp-2">{{ item.title }}</div>
            <div class="flex items-center justify-between gap-1 font-mono text-[10px] text-muted">
              <span>{{ item.year ?? '—' }}</span>
              <span v-if="item.imdb_rating || item.tmdb_rating" class="inline-flex items-center gap-0.5 text-warn">
                <Star class="h-2.5 w-2.5 fill-current" />
                {{ (item.imdb_rating ?? item.tmdb_rating)?.toFixed(1) }}
              </span>
            </div>
          </div>
        </RouterLink>
      </div>
    </template>

    <!-- Live Swipe Room Tab -->
    <template v-else>
      <section v-if="!room" class="border border-border bg-card rounded-ui p-4 flex flex-col sm:flex-row sm:items-end justify-between gap-3">
        <form class="flex flex-wrap items-end gap-2" @submit.prevent="joinRoomByCode()">
          <label class="space-y-1">
            <span class="block text-[11px] font-mono uppercase text-muted">{{ t('discover.matchmaker.joinRoom') }}</span>
            <input
              v-model="joinCodeInput"
              type="text"
              maxlength="9"
              :placeholder="t('discover.matchmaker.joinPlaceholder')"
              class="field w-40 font-mono uppercase text-base sm:text-sm"
            />
          </label>
          <button type="submit" class="btn btn-primary" :disabled="roomBusy || !joinCodeInput.trim()">
            {{ t('discover.matchmaker.joinRoom') }}
          </button>
        </form>
      </section>

      <div v-else class="space-y-4">
        <section class="border border-border bg-card rounded-ui px-4 py-3 flex flex-wrap items-center justify-between gap-3">
          <div class="flex flex-wrap items-center gap-3 min-w-0">
            <span class="font-mono text-sm font-semibold text-accent border border-accent/40 bg-accent-soft px-2.5 py-1 rounded-ui">
              {{ room.code }}
            </span>
            <div class="flex flex-wrap gap-1.5">
              <span
                v-for="p in room.participants"
                :key="p.user_id"
                class="rounded-chip border border-border bg-bg px-2 py-0.5 font-mono text-[10px] text-fg"
              >
                {{ p.username }}{{ p.is_host ? ' ★' : '' }} · {{ p.votes_cast }}
              </span>
            </div>
          </div>
          <div class="flex items-center gap-2">
            <button type="button" class="btn btn-sm" @click="copyRoomLink">
              <Copy class="h-3.5 w-3.5" />
              <span>{{ t('discover.matchmaker.copyCode') }}</span>
            </button>
            <button type="button" class="btn btn-sm text-err border-err/40" :disabled="roomBusy" @click="exitRoom">
              <LogOut class="h-3.5 w-3.5" />
              <span>{{ isHost ? t('discover.matchmaker.endRoom') : t('discover.matchmaker.leaveRoom') }}</span>
            </button>
          </div>
        </section>

        <MatchmakerSwipeDeck
          :deck="room.deck"
          :my-votes="room.my_votes"
          :matches="room.matches"
          :voting="voting"
          @vote="castVote"
        />
      </div>
    </template>
  </div>
</template>

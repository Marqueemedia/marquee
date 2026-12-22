<script setup lang="ts">
/**
 * Trakt Import List configuration panel (Charts, Custom Lists, User Feeds + Device Code OAuth + Browse Picker).
 *
 * Extracted from `ImportListsSettingsView.vue` to keep Trakt-specific form fields, OAuth Device Flow
 * polling, and Trakt list browsing cohesive. Emits updates for the shared Trakt config state and
 * opaque server-side `oauthGrantId` (never handling plaintext OAuth tokens in the browser).
 */
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import {
  Check,
  CheckCircle2,
  Copy,
  ExternalLink,
  Link2,
  Loader2,
} from 'lucide-vue-next';
import {
  browseTraktLists,
  pollTraktImportListOAuth,
  startTraktImportListOAuth,
  type ImportListTraktOAuthStartResponse,
  type TraktListSummary,
} from '@/api/importLists';
import { errorMessage } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { isSafeHttpUrl } from '@/lib/navigation';

export interface TraktFormState {
  list_kind: 'chart' | 'custom_list' | 'user';
  chart: 'trending' | 'popular' | 'anticipated' | 'boxoffice' | 'watched' | 'collected' | 'favorited';
  period: 'weekly' | 'monthly' | 'yearly' | 'all';
  user_feed: 'watchlist' | 'watched' | 'collection' | 'recommendations';
  media_scope: 'all' | 'movie' | 'show';
  username: string;
  list_slug: string;
  url: string;
  genres: string;
  years: string;
  rating: string;
  languages: string;
  certifications: string;
  limit: number;
}

const trakt = defineModel<TraktFormState>('trakt', { required: true });

const props = defineProps<{
  savedListId: string | null;
  hasSavedOauth: boolean;
  oauthGrantId: string | null;
  oauthUsername: string | null;
}>();

const emit = defineEmits<{
  'update:oauthGrantId': [value: string | null];
  'update:oauthUsername': [value: string | null];
  'oauth-persisted': [];
  'pick-list': [summary: TraktListSummary];
  error: [message: string];
}>();

const browseLoading = ref(false);
const browseError = ref('');
const browseItems = ref<TraktListSummary[]>([]);
let browseSeq = 0;
let unmounted = false;

const deviceAuth = ref<ImportListTraktOAuthStartResponse | null>(null);
const polling = ref(false);
const copied = ref(false);
let pollTimer: ReturnType<typeof setTimeout> | null = null;
let copiedTimer: ReturnType<typeof setTimeout> | null = null;
let pollInFlight = false;
let pollDeadline = 0;
let pollSessionId = 0;

const isOAuthConnected = computed(() => Boolean(props.oauthGrantId || props.hasSavedOauth));
const showPeriod = computed(
  () =>
    trakt.value.list_kind === 'chart' &&
    (trakt.value.chart === 'watched' ||
      trakt.value.chart === 'collected' ||
      trakt.value.chart === 'favorited'),
);
const showOAuthSection = computed(
  () => trakt.value.list_kind === 'user' || trakt.value.list_kind === 'custom_list',
);

function stopPolling(): void {
  pollSessionId += 1;
  if (pollTimer) {
    clearTimeout(pollTimer);
    pollTimer = null;
  }
  polling.value = false;
  pollInFlight = false;
  deviceAuth.value = null;
}

watch(showOAuthSection, (visible) => {
  if (!visible) stopPolling();
});

onBeforeUnmount(() => {
  unmounted = true;
  browseSeq += 1;
  stopPolling();
  if (copiedTimer) {
    clearTimeout(copiedTimer);
    copiedTimer = null;
  }
});

async function copyCode(): Promise<void> {
  const code = deviceAuth.value?.user_code;
  if (!code) return;
  const ok = await copyToClipboard(code);
  if (!ok) return;
  copied.value = true;
  if (copiedTimer) clearTimeout(copiedTimer);
  copiedTimer = setTimeout(() => {
    copied.value = false;
    copiedTimer = null;
  }, 2000);
}

function scheduleNextPoll(sessionId: number, pollId: string, delayMs: number): void {
  if (sessionId !== pollSessionId || !polling.value) return;
  pollTimer = setTimeout(() => {
    void pollOnce(sessionId, pollId, delayMs);
  }, delayMs);
}

async function pollOnce(sessionId: number, pollId: string, intervalMs: number): Promise<void> {
  if (sessionId !== pollSessionId || !polling.value || pollInFlight) return;
  if (Date.now() >= pollDeadline) {
    stopPolling();
    emit('error', 'Trakt activation code expired. Please try again.');
    return;
  }
  pollInFlight = true;
  try {
    const res = await pollTraktImportListOAuth(pollId, props.savedListId);
    if (sessionId !== pollSessionId || !polling.value) return;
    if (res.status === 'authorized') {
      stopPolling();
      emit('update:oauthGrantId', res.grant_id ?? null);
      emit('update:oauthUsername', res.username ?? null);
      if (props.savedListId && !res.grant_id) {
        emit('oauth-persisted');
      }
      return;
    }
    if (res.status === 'expired') {
      stopPolling();
      emit('error', 'Trakt activation code expired. Please try again.');
      return;
    }
    if (res.status === 'denied') {
      stopPolling();
      emit('error', 'Trakt authorization was denied.');
      return;
    }
    const nextDelay = res.status === 'slow_down' ? Math.min(intervalMs + 3000, 15_000) : intervalMs;
    scheduleNextPoll(sessionId, pollId, nextDelay);
  } catch (err) {
    if (sessionId !== pollSessionId) return;
    stopPolling();
    emit('error', errorMessage(err, 'Trakt OAuth polling failed.'));
  } finally {
    if (sessionId === pollSessionId) {
      pollInFlight = false;
    }
  }
}

async function beginOAuth(): Promise<void> {
  stopPolling();
  const sessionId = pollSessionId;
  polling.value = true;
  try {
    const started = await startTraktImportListOAuth();
    if (sessionId !== pollSessionId || !polling.value) return;
    if (!isSafeHttpUrl(started.verification_url)) {
      throw new Error('Server returned an invalid Trakt verification URL.');
    }
    deviceAuth.value = started;
    pollDeadline = Date.now() + Math.min(started.expires_in, 600) * 1000;
    const intervalMs = Math.max(started.interval, 3) * 1000;
    scheduleNextPoll(sessionId, started.poll_id, intervalMs);
  } catch (err) {
    if (sessionId !== pollSessionId) return;
    stopPolling();
    emit('error', errorMessage(err, 'Failed to start Trakt OAuth. Configure Trakt Client ID & Secret in Settings → Metadata.'));
  }
}

async function loadBrowse(scope: 'user' | 'trending' | 'popular'): Promise<void> {
  const seq = ++browseSeq;
  browseLoading.value = true;
  browseError.value = '';
  try {
    const items = await browseTraktLists(scope, {
      grantId: props.oauthGrantId,
      savedListId: props.savedListId,
    });
    if (unmounted || seq !== browseSeq) return;
    browseItems.value = items;
  } catch (err) {
    if (unmounted || seq !== browseSeq) return;
    browseItems.value = [];
    browseError.value = errorMessage(err, 'Could not load Trakt lists.');
  } finally {
    if (!unmounted && seq === browseSeq) {
      browseLoading.value = false;
    }
  }
}
</script>

<template>
  <div class="space-y-3">
    <!-- Trakt List Mode Selector -->
    <div class="space-y-1">
      <span class="micro-label">Trakt Source Type</span>
      <div class="grid grid-cols-1 sm:grid-cols-3 gap-1.5">
        <button
          type="button"
          class="btn btn-sm justify-center"
          :class="trakt.list_kind === 'chart' ? 'btn-primary' : ''"
          @click="trakt.list_kind = 'chart'"
        >
          Global Charts
        </button>
        <button
          type="button"
          class="btn btn-sm justify-center"
          :class="trakt.list_kind === 'custom_list' ? 'btn-primary' : ''"
          @click="trakt.list_kind = 'custom_list'"
        >
          Custom List
        </button>
        <button
          type="button"
          class="btn btn-sm justify-center"
          :class="trakt.list_kind === 'user' ? 'btn-primary' : ''"
          @click="trakt.list_kind = 'user'"
        >
          User / Watchlist
        </button>
      </div>
    </div>

    <!-- Mode 1: Global Charts -->
    <template v-if="trakt.list_kind === 'chart'">
      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Chart</span>
          <select v-model="trakt.chart" class="field text-base sm:text-sm">
            <option value="trending">Trending</option>
            <option value="popular">Popular</option>
            <option value="anticipated">Anticipated</option>
            <option value="boxoffice">Box Office (Movies)</option>
            <option value="watched">Most Watched</option>
            <option value="collected">Most Collected</option>
            <option value="favorited">Most Favorited</option>
          </select>
        </label>
        <label v-if="showPeriod" class="block space-y-1">
          <span class="micro-label">Time Period</span>
          <select v-model="trakt.period" class="field text-base sm:text-sm">
            <option value="weekly">Weekly</option>
            <option value="monthly">Monthly</option>
            <option value="yearly">Yearly</option>
            <option value="all">All Time</option>
          </select>
        </label>
        <label v-if="trakt.chart !== 'boxoffice'" class="block space-y-1">
          <span class="micro-label">Trakt Media Scope</span>
          <select v-model="trakt.media_scope" class="field text-base sm:text-sm">
            <option value="all">Movies &amp; Shows</option>
            <option value="movie">Movies Only</option>
            <option value="show">Shows Only</option>
          </select>
        </label>
      </div>

      <!-- Optional Sonarr/Radarr Parity Filters -->
      <div class="rounded-ui border border-border bg-bg p-3 space-y-2.5">
        <span class="micro-label">TRAKT QUERY FILTERS (OPTIONAL)</span>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
          <label class="block space-y-1">
            <span class="text-[11px] text-muted">Genres (CSV)</span>
            <input
              v-model="trakt.genres"
              type="text"
              class="field text-base sm:text-sm font-mono"
              placeholder="action,sci-fi"
            />
          </label>
          <label class="block space-y-1">
            <span class="text-[11px] text-muted">Years / Range</span>
            <input
              v-model="trakt.years"
              type="text"
              class="field text-base sm:text-sm font-mono"
              placeholder="2020-2026"
            />
          </label>
          <label class="block space-y-1">
            <span class="text-[11px] text-muted">Min Rating (0–100)</span>
            <input
              v-model="trakt.rating"
              type="text"
              class="field text-base sm:text-sm font-mono"
              placeholder="70-100"
            />
          </label>
          <label class="block space-y-1">
            <span class="text-[11px] text-muted">Languages (ISO)</span>
            <input
              v-model="trakt.languages"
              type="text"
              class="field text-base sm:text-sm font-mono"
              placeholder="en"
            />
          </label>
          <label class="block space-y-1">
            <span class="text-[11px] text-muted">Certifications</span>
            <input
              v-model="trakt.certifications"
              type="text"
              class="field text-base sm:text-sm font-mono"
              placeholder="pg-13,r"
            />
          </label>
          <label class="block space-y-1">
            <span class="text-[11px] text-muted">Fetch Limit</span>
            <input
              v-model.number="trakt.limit"
              type="number"
              min="1"
              max="500"
              class="field text-base sm:text-sm font-mono"
            />
          </label>
        </div>
      </div>
    </template>

    <!-- Mode 2: Custom User List -->
    <template v-else-if="trakt.list_kind === 'custom_list'">
      <div class="rounded-ui border border-border bg-bg p-3 space-y-2">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="micro-label">BROWSE TRAKT LISTS (OPTIONAL)</span>
          <div class="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              class="btn btn-sm"
              :disabled="browseLoading"
              @click="loadBrowse('trending')"
            >
              Trending
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="browseLoading"
              @click="loadBrowse('popular')"
            >
              Popular
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="browseLoading || !isOAuthConnected"
              @click="loadBrowse('user')"
            >
              My Lists
            </button>
          </div>
        </div>
        <p v-if="!isOAuthConnected" class="text-[11px] text-muted">
          Connect Trakt OAuth below to browse your personal Trakt lists.
        </p>
        <p v-if="browseError" class="text-xs text-err">{{ browseError }}</p>
        <div v-if="browseLoading" class="text-xs font-mono text-muted py-2">Loading Trakt lists…</div>
        <div
          v-else-if="browseItems.length > 0"
          class="max-h-36 overflow-y-auto divide-y divide-border/50 border border-border/60 rounded-ui"
        >
          <button
            v-for="item in browseItems"
            :key="item.id"
            type="button"
            class="w-full text-left px-3 py-1.5 hover:bg-obi/70 flex items-center justify-between gap-2 text-xs"
            @click="emit('pick-list', item)"
          >
            <span class="truncate font-medium text-fg">
              {{ item.name }}
              <span class="text-muted font-normal">by @{{ item.username }}</span>
            </span>
            <span class="font-mono text-[11px] text-muted shrink-0">
              {{ item.item_count ?? '?' }} items
            </span>
          </button>
        </div>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1 sm:col-span-2">
          <span class="micro-label">Trakt List URL or username/slug</span>
          <input
            v-model="trakt.url"
            type="text"
            required
            class="field text-base sm:text-sm font-mono"
            placeholder="https://trakt.tv/users/alice/lists/sci-fi"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Trakt Media Scope</span>
          <select v-model="trakt.media_scope" class="field text-base sm:text-sm">
            <option value="all">Movies &amp; Shows</option>
            <option value="movie">Movies Only</option>
            <option value="show">Shows Only</option>
          </select>
        </label>
      </div>
    </template>

    <!-- Mode 3: User / Watchlist / Watched / Collection / Recommendations -->
    <template v-else>
      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">User Feed</span>
          <select v-model="trakt.user_feed" class="field text-base sm:text-sm">
            <option value="watchlist">Watchlist</option>
            <option value="watched">Watched History</option>
            <option value="collection">Collection</option>
            <option value="recommendations">Recommendations (OAuth)</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Trakt Media Scope</span>
          <select v-model="trakt.media_scope" class="field text-base sm:text-sm">
            <option value="all">Movies &amp; Shows</option>
            <option value="movie">Movies Only</option>
            <option value="show">Shows Only</option>
          </select>
        </label>
        <label v-if="trakt.user_feed !== 'recommendations'" class="block space-y-1">
          <span class="micro-label">Public Username (optional)</span>
          <input
            v-model="trakt.username"
            type="text"
            class="field text-base sm:text-sm font-mono"
            placeholder="Blank = OAuth account"
          />
        </label>
      </div>
    </template>

    <!-- OAuth Device Code Authorization (for User Feeds & Private Custom Lists) -->
    <div v-if="showOAuthSection" class="rounded-ui border border-border bg-bg p-3 space-y-2.5">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-1.5 text-xs">
          <CheckCircle2 v-if="isOAuthConnected" class="h-3.5 w-3.5 text-ok shrink-0" />
          <Link2 v-else class="h-3.5 w-3.5 text-muted shrink-0" />
          <span class="font-medium text-fg">
            {{
              oauthUsername
                ? `Trakt OAuth authorized (@${oauthUsername})`
                : isOAuthConnected
                  ? 'Trakt OAuth connected'
                  : 'Trakt OAuth (required for personal Watchlist, Recommendations & private lists)'
            }}
          </span>
        </div>
        <button
          v-if="!deviceAuth"
          type="button"
          class="btn btn-sm"
          :class="isOAuthConnected ? '' : 'btn-primary'"
          :disabled="polling"
          @click="beginOAuth"
        >
          <Loader2 v-if="polling" class="h-3.5 w-3.5 animate-spin" />
          <Link2 v-else class="h-3.5 w-3.5" />
          <span>{{ isOAuthConnected ? 'Re-authorize Trakt' : 'Authenticate with Trakt' }}</span>
        </button>
      </div>

      <div v-if="deviceAuth" class="flex flex-wrap items-center gap-2 pt-1">
        <code class="px-2.5 py-1 rounded-ui border border-border bg-card font-mono text-sm font-bold tracking-widest text-fg">
          {{ deviceAuth.user_code }}
        </code>
        <button type="button" class="btn btn-sm" @click="copyCode">
          <Check v-if="copied" class="h-3.5 w-3.5 text-ok" />
          <Copy v-else class="h-3.5 w-3.5" />
          <span>{{ copied ? 'Copied' : 'Copy' }}</span>
        </button>
        <a
          :href="deviceAuth.verification_url"
          target="_blank"
          rel="noopener noreferrer"
          class="btn btn-primary btn-sm"
        >
          <ExternalLink class="h-3.5 w-3.5" />
          <span>Open trakt.tv/activate</span>
        </a>
        <span class="inline-flex items-center gap-1 font-mono text-[11px] text-muted">
          <Loader2 class="h-3 w-3 animate-spin text-accent" />
          Waiting…
        </span>
        <button type="button" class="btn btn-sm" @click="stopPolling">Cancel</button>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * Trakt Import List configuration panel (Charts, Custom Lists, User Feeds + Device Code OAuth + Browse Picker).
 *
 * Keeps Trakt-specific form fields, OAuth Device Flow polling, and Trakt list browsing cohesive.
 * Emits updates for the shared Trakt config state and opaque server-side `oauthGrantId`
 * (never handling plaintext OAuth tokens in the browser).
 */
import { computed, onBeforeUnmount, ref } from 'vue';
import { browseAccountTraktLists } from '@/api/accountLists';
import {
  browseTraktLists,
  type TraktListSummary,
} from '@/api/importLists';
import OAuthConnectCard from '@/components/settings/import-lists/OAuthConnectCard.vue';
import type { OAuthAuthorizedPayload } from '@/composables/useImportListOAuth';
import { errorMessage } from '@/lib/api';
import type { TraktFormState } from '@/lib/importListProviders';

export type { TraktFormState };

const trakt = defineModel<TraktFormState>('trakt', { required: true });

const props = defineProps<{
  savedListId: string | null;
  hasSavedOauth: boolean;
  oauthAvailable?: boolean;
  oauthScope?: 'admin' | 'account';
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

function handleTraktAuthorized(payload: OAuthAuthorizedPayload): void {
  emit('update:oauthGrantId', payload.grantId);
  emit('update:oauthUsername', payload.username);
  if (payload.persisted) {
    emit('oauth-persisted');
  }
}

onBeforeUnmount(() => {
  unmounted = true;
  browseSeq += 1;
});

async function loadBrowse(scope: 'user' | 'trending' | 'popular'): Promise<void> {
  const seq = ++browseSeq;
  browseLoading.value = true;
  browseError.value = '';
  try {
    const items =
      props.oauthScope === 'account'
        ? await browseAccountTraktLists(scope, {
            grantId: props.oauthGrantId,
            savedListId: props.savedListId,
          })
        : await browseTraktLists(scope, {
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
function selectListKind(next: TraktFormState['list_kind']): void {
  if (trakt.value.list_kind === next) return;
  trakt.value.list_kind = next;
  trakt.value.username = '';
  trakt.value.list_slug = '';
}

function handleCustomUrlInput(): void {
  trakt.value.username = '';
  trakt.value.list_slug = '';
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
          :aria-pressed="trakt.list_kind === 'chart'"
          @click="selectListKind('chart')"
        >
          Global Charts
        </button>
        <button
          type="button"
          class="btn btn-sm justify-center"
          :class="trakt.list_kind === 'custom_list' ? 'btn-primary' : ''"
          :aria-pressed="trakt.list_kind === 'custom_list'"
          @click="selectListKind('custom_list')"
        >
          Custom List
        </button>
        <button
          type="button"
          class="btn btn-sm justify-center"
          :class="trakt.list_kind === 'user' ? 'btn-primary' : ''"
          :aria-pressed="trakt.list_kind === 'user'"
          @click="selectListKind('user')"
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
            @input="handleCustomUrlInput"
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

    <!-- Unified Trakt OAuth (PKCE via Metadata Relay or Device Code via BYO Client Secret) -->
    <OAuthConnectCard
      v-if="showOAuthSection"
      provider="trakt"
      provider-label="Trakt"
      :available="Boolean(oauthAvailable)"
      :oauth-scope="oauthScope"
      :saved-list-id="savedListId"
      :has-saved-secret="hasSavedOauth"
      :oauth-grant-id="oauthGrantId"
      :connected-label="oauthUsername ? `@${oauthUsername}` : null"
      hint="Required for personal Watchlist, Recommendations, and private custom lists. Uses 1-click PKCE via the Marquee Relay."
      unavailable-hint="Enable Use Marquee Relay in Settings → Metadata to sign in with Trakt."
      @authorized="handleTraktAuthorized"
      @error="emit('error', $event)"
    />
  </div>
</template>

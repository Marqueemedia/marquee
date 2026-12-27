<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import {
  AlertTriangle,
  BookmarkCheck,
  CheckCircle2,
  ExternalLink,
  Film,
  Link2,
  Loader2,
  RefreshCw,
  Tv,
  Unlink,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import {
  getAccountRequestPreferences,
  getMyRequestQuota,
  putAccountRequestPreferences,
  type UserQuotaStatusResponse,
  type UserRequestPreferencesResponse,
} from '@/api/requests';
import {
  getAccountPlexStatus,
  pollAccountPlexLink,
  startAccountPlexLink,
  syncPlexWatchlist,
  unlinkAccountPlex,
  type PlexAccountLinkStatusResponse,
} from '@/api/watchlist';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { isSafeHttpUrl } from '@/lib/navigation';
import { useAuthStore } from '@/stores/auth';

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
}>();

const auth = useAuthStore();

const loading = ref(true);
const plexStatus = ref<PlexAccountLinkStatusResponse | null>(null);
const prefs = ref<UserRequestPreferencesResponse>({
  plex_auto_request_movies: false,
  plex_auto_request_tv: false,
});
const quota = ref<UserQuotaStatusResponse | null>(null);

const plexPolling = ref(false);
const plexAuthUrl = ref<string | null>(null);
const syncing = ref(false);
const savingPrefs = ref(false);
const confirmUnlink = ref(false);
const unlinkBusy = ref(false);
const unlinkError = ref<string | null>(null);

let pollTimer: ReturnType<typeof setInterval> | null = null;
let pollInFlight = false;
let pollSeq = 0;
let isDisposed = false;

const canUseWatchlist = computed(
  () => auth.hasPermission('library.view') || auth.canCreateRequests || auth.canManageRequests,
);
const canWriteWatchlist = computed(
  () =>
    auth.hasAnyPermission(['requests.create', 'requests.manage', 'library.manage']) &&
    auth.canWrite,
);
const canCreateRequests = computed(() => auth.canCreateRequests);

const formattedLastSync = computed(() => {
  const raw = plexStatus.value?.last_synced_at;
  if (!raw) return 'Never synced yet';
  const dt = new Date(raw);
  if (Number.isNaN(dt.getTime())) return 'Never synced yet';
  return dt.toLocaleString();
});

function stopPolling(): void {
  pollSeq += 1;
  if (pollTimer) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
  plexPolling.value = false;
  pollInFlight = false;
  plexAuthUrl.value = null;
}

onBeforeUnmount(() => {
  isDisposed = true;
  stopPolling();
});

async function loadState(): Promise<void> {
  loading.value = true;
  try {
    const [plexRes, prefsRes, quotaRes] = await Promise.allSettled([
      getAccountPlexStatus(),
      canCreateRequests.value ? getAccountRequestPreferences() : Promise.resolve(null),
      canCreateRequests.value ? getMyRequestQuota() : Promise.resolve(null),
    ]);
    if (plexRes.status === 'fulfilled') {
      plexStatus.value = plexRes.value;
    }
    if (prefsRes.status === 'fulfilled' && prefsRes.value) {
      prefs.value = prefsRes.value;
    }
    if (quotaRes.status === 'fulfilled' && quotaRes.value) {
      quota.value = quotaRes.value;
    }
  } finally {
    loading.value = false;
  }
}

async function beginPlexLink(): Promise<void> {
  stopPolling();
  const seq = pollSeq;
  plexPolling.value = true;
  try {
    const pin = await startAccountPlexLink();
    if (isDisposed || seq !== pollSeq) return;
    if (!isSafeHttpUrl(pin.auth_url)) {
      throw new Error('Server returned an invalid Plex authorization URL.');
    }
    plexAuthUrl.value = pin.auth_url;
    window.open(pin.auth_url, '_blank', 'noopener,noreferrer');

    const startedAt = Date.now();
    let skipTicks = 0;
    pollTimer = setInterval(async () => {
      if (isDisposed || seq !== pollSeq) {
        stopPolling();
        return;
      }
      if (pollInFlight) return;
      if (skipTicks > 0) {
        skipTicks -= 1;
        return;
      }
      if (Date.now() - startedAt > 180_000) {
        stopPolling();
        emit('error', 'Plex account linking timed out. Please try again.');
        return;
      }
      pollInFlight = true;
      try {
        const res = await pollAccountPlexLink(pin.pin_id);
        if (isDisposed || seq !== pollSeq) return;
        if (res.authorized && res.status) {
          stopPolling();
          plexStatus.value = res.status;
          emit(
            'feedback',
            res.status.plex_username
              ? `Connected Plex account '${res.status.plex_username}' for Watchlist sync.`
              : 'Connected Plex account for Watchlist sync.',
          );
        }
      } catch (err) {
        if (isDisposed || seq !== pollSeq) return;
        if (err instanceof ApiClientError && err.status === 429) {
          skipTicks = 2;
          return;
        }
        stopPolling();
        emit('error', err instanceof ApiClientError ? err.message : 'Failed to link Plex account.');
      } finally {
        if (seq === pollSeq) pollInFlight = false;
      }
    }, 2000);
  } catch (err) {
    if (isDisposed || seq !== pollSeq) return;
    stopPolling();
    emit(
      'error',
      err instanceof ApiClientError ? err.message : 'Unable to start Plex account linking.',
    );
  }
}

async function handleSyncNow(): Promise<void> {
  if (syncing.value) return;
  syncing.value = true;
  try {
    await syncPlexWatchlist();
    emit('feedback', 'Plex Watchlist sync queued. Your watchlist will update shortly.');
  } catch (err) {
    emit(
      'error',
      err instanceof ApiClientError ? err.message : 'Failed to queue Plex Watchlist sync.',
    );
  } finally {
    syncing.value = false;
  }
}

async function handleUnlink(): Promise<void> {
  unlinkBusy.value = true;
  unlinkError.value = null;
  try {
    await unlinkAccountPlex();
    confirmUnlink.value = false;
    await loadState();
    emit('feedback', 'Plex Watchlist connection removed.');
  } catch (err) {
    unlinkError.value =
      err instanceof ApiClientError ? err.message : 'Failed to disconnect Plex account.';
  } finally {
    unlinkBusy.value = false;
  }
}

async function toggleAutoRequest(field: 'movies' | 'tv', value: boolean): Promise<void> {
  if (savingPrefs.value) return;
  const previous = { ...prefs.value };
  if (field === 'movies') {
    prefs.value.plex_auto_request_movies = value;
  } else {
    prefs.value.plex_auto_request_tv = value;
  }
  savingPrefs.value = true;
  try {
    prefs.value = await putAccountRequestPreferences({
      plex_auto_request_movies: prefs.value.plex_auto_request_movies,
      plex_auto_request_tv: prefs.value.plex_auto_request_tv,
    });
    emit('feedback', 'Plex Watchlist auto-request preferences saved.');
  } catch (err) {
    prefs.value = previous;
    emit(
      'error',
      err instanceof ApiClientError
        ? err.message
        : 'Failed to update Plex Watchlist auto-request preferences.',
    );
  } finally {
    savingPrefs.value = false;
  }
}

onMounted(() => {
  if (canUseWatchlist.value) {
    void loadState();
  } else {
    loading.value = false;
  }
});

useSseEvent('watchlist.updated', () => {
  if (canUseWatchlist.value) {
    void loadState();
  }
});
</script>

<template>
  <section
    v-if="canUseWatchlist"
    class="border border-border bg-card rounded-ui overflow-hidden"
  >
    <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <div class="flex items-center gap-2 min-w-0">
        <BookmarkCheck class="h-4 w-4 text-accent shrink-0" />
        <h3 class="text-xs font-semibold uppercase tracking-wider font-mono text-fg">
          Plex Watchlist &amp; Requests
        </h3>
      </div>

      <span
        v-if="plexStatus?.has_token && !plexStatus.token_stale"
        class="inline-flex items-center gap-1 rounded-ui border border-ok/40 bg-ok-soft px-2 py-0.5 font-mono text-[11px] text-ok"
      >
        <CheckCircle2 class="h-3 w-3" />
        <span>Connected</span>
      </span>
      <span
        v-else-if="plexStatus?.token_stale"
        class="inline-flex items-center gap-1 rounded-ui border border-warn/50 bg-warn-soft px-2 py-0.5 font-mono text-[11px] text-warn"
      >
        <AlertTriangle class="h-3 w-3" />
        <span>Reconnect Required</span>
      </span>
      <span
        v-else
        class="inline-flex items-center gap-1 rounded-ui border border-border bg-bg px-2 py-0.5 font-mono text-[11px] text-muted"
      >
        Not Connected
      </span>
    </div>

    <div v-if="loading" class="p-4 flex items-center gap-2 text-xs text-muted font-mono">
      <Loader2 class="h-3.5 w-3.5 animate-spin text-accent" />
      <span>Loading Plex Watchlist status…</span>
    </div>

    <div v-else class="divide-y divide-border">
      <!-- Stale Token Warning -->
      <div
        v-if="plexStatus?.token_stale"
        role="alert"
        class="flex flex-wrap items-center justify-between gap-3 bg-warn-soft/50 px-4 py-3 text-xs text-warn"
      >
        <div class="flex items-start gap-2 min-w-0">
          <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
          <p class="leading-relaxed">
            Your Plex Watchlist token expired or was revoked. Reconnect your Plex account to resume syncing.
          </p>
        </div>
        <button
          type="button"
          class="btn btn-primary btn-sm shrink-0"
          :disabled="plexPolling"
          @click="beginPlexLink"
        >
          <Loader2 v-if="plexPolling" class="h-3.5 w-3.5 animate-spin" />
          <Link2 v-else class="h-3.5 w-3.5" />
          <span>{{ plexPolling ? 'Waiting for Plex…' : 'Reconnect Plex' }}</span>
        </button>
      </div>

      <!-- Plex Account Connection Row -->
      <div class="p-4 space-y-3">
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div class="space-y-1 min-w-0">
            <div class="text-sm font-medium text-fg">
              <template v-if="plexStatus?.has_token">
                {{ plexStatus.plex_username || 'Linked Plex Account' }}
              </template>
              <template v-else-if="plexStatus?.linked">
                Plex Watchlist Disconnected
              </template>
              <template v-else>
                Link your Plex.tv Account
              </template>
            </div>
            <p class="text-xs text-muted leading-relaxed">
              <template v-if="plexStatus?.has_token">
                Syncs titles from your Plex Watchlist into Marquee's Your Watchlist shelf.
                <span class="font-mono text-[11px] text-fg/80">Last sync: {{ formattedLastSync }}</span>
              </template>
              <template v-else>
                Connect your Plex.tv account so items you bookmark in Plex appear in Your Watchlist across Discover and Dashboard.
              </template>
            </p>
          </div>

          <div class="flex flex-wrap items-center gap-2 shrink-0">
            <button
              v-if="plexStatus?.has_token && !plexStatus.token_stale && canWriteWatchlist"
              type="button"
              class="btn btn-sm"
              :disabled="syncing"
              @click="handleSyncNow"
            >
              <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': syncing }" />
              <span>{{ syncing ? 'Syncing…' : 'Sync Now' }}</span>
            </button>

            <button
              type="button"
              class="btn btn-sm"
              :class="plexStatus?.has_token ? '' : 'btn-primary'"
              :disabled="plexPolling"
              @click="beginPlexLink"
            >
              <Loader2 v-if="plexPolling" class="h-3.5 w-3.5 animate-spin" />
              <Link2 v-else class="h-3.5 w-3.5" />
              <span>
                {{
                  plexPolling
                    ? 'Waiting for Plex…'
                    : plexStatus?.has_token
                      ? 'Reconnect'
                      : 'Link Plex Account'
                }}
              </span>
            </button>

            <button
              v-if="plexStatus?.has_token || (plexStatus?.linked && plexStatus.can_remove_identity)"
              type="button"
              class="btn btn-sm text-err hover:border-err/60"
              @click="unlinkError = null; confirmUnlink = true"
            >
              <Unlink class="h-3.5 w-3.5" />
              <span>{{ plexStatus?.can_remove_identity ? 'Unlink' : 'Disconnect' }}</span>
            </button>
          </div>
        </div>

        <div
          v-if="plexPolling && plexAuthUrl && isSafeHttpUrl(plexAuthUrl)"
          class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs"
        >
          <span class="text-muted">Complete sign-in in the Plex tab to finish linking.</span>
          <div class="flex items-center gap-2">
            <a
              :href="plexAuthUrl"
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex items-center gap-1 font-medium text-accent hover:underline"
            >
              <span>Open Plex Auth</span>
              <ExternalLink class="h-3 w-3" />
            </a>
            <button
              type="button"
              class="text-muted hover:text-fg cursor-pointer"
              @click="stopPolling"
            >
              Cancel
            </button>
          </div>
        </div>
      </div>

      <!-- Auto-Request Toggles (Requesters & Managers) -->
      <div v-if="canCreateRequests" class="p-4 space-y-3">
        <div>
          <div class="font-mono text-[10px] uppercase tracking-wider text-muted">
            Plex Watchlist Auto-Request
          </div>
          <p class="mt-0.5 text-xs text-muted">
            Automatically submit media requests (using your default granted profile and quotas) for new titles synced from your Plex Watchlist.
          </p>
        </div>

        <div class="grid gap-2.5 sm:grid-cols-2">
          <label
            class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer hover:border-border-strong transition-colors"
            :class="{ 'opacity-60 pointer-events-none': savingPrefs }"
          >
            <input
              type="checkbox"
              class="mt-0.5 h-4 w-4 accent-accent shrink-0"
              :checked="prefs.plex_auto_request_movies"
              :disabled="savingPrefs"
              @change="toggleAutoRequest('movies', ($event.target as HTMLInputElement).checked)"
            />
            <div class="min-w-0">
              <div class="text-xs font-medium text-fg flex items-center gap-1.5">
                <Film class="h-3.5 w-3.5 text-accent" />
                <span>Auto-request Watchlisted Movies</span>
              </div>
              <p class="mt-0.5 text-[11px] text-muted">
                Request newly watchlisted movies not already in the library.
              </p>
            </div>
          </label>

          <label
            class="flex items-start gap-2.5 rounded-ui border border-border bg-bg p-3 cursor-pointer hover:border-border-strong transition-colors"
            :class="{ 'opacity-60 pointer-events-none': savingPrefs }"
          >
            <input
              type="checkbox"
              class="mt-0.5 h-4 w-4 accent-accent shrink-0"
              :checked="prefs.plex_auto_request_tv"
              :disabled="savingPrefs"
              @change="toggleAutoRequest('tv', ($event.target as HTMLInputElement).checked)"
            />
            <div class="min-w-0">
              <div class="text-xs font-medium text-fg flex items-center gap-1.5">
                <Tv class="h-3.5 w-3.5 text-accent" />
                <span>Auto-request Watchlisted TV Shows</span>
              </div>
              <p class="mt-0.5 text-[11px] text-muted">
                Request newly watchlisted shows and monitor future seasons.
              </p>
            </div>
          </label>
        </div>
      </div>

      <!-- Current Request Quotas Summary -->
      <div v-if="canCreateRequests && quota" class="p-4">
        <div class="font-mono text-[10px] uppercase tracking-wider text-muted mb-2">
          My Request Quotas
        </div>
        <div class="grid gap-2.5 sm:grid-cols-2">
          <div class="rounded-ui border border-border bg-bg px-3 py-2 flex items-center justify-between gap-2">
            <span class="text-xs text-muted flex items-center gap-1.5">
              <Film class="h-3.5 w-3.5 text-accent" />
              Movies
            </span>
            <span class="font-mono text-xs font-semibold text-fg tabular-nums">
              <template v-if="quota.movie.unlimited">Unlimited</template>
              <template v-else>
                {{ quota.movie.remaining ?? 0 }} / {{ quota.movie.limit }} left ({{ quota.movie.window_days }}d)
              </template>
            </span>
          </div>
          <div class="rounded-ui border border-border bg-bg px-3 py-2 flex items-center justify-between gap-2">
            <span class="text-xs text-muted flex items-center gap-1.5">
              <Tv class="h-3.5 w-3.5 text-accent" />
              TV / Anime
            </span>
            <span class="font-mono text-xs font-semibold text-fg tabular-nums">
              <template v-if="quota.tv.unlimited">Unlimited</template>
              <template v-else>
                {{ quota.tv.remaining ?? 0 }} / {{ quota.tv.limit }} left ({{ quota.tv.window_days }}d)
              </template>
            </span>
          </div>
        </div>
      </div>
    </div>

    <ConfirmModal
      :open="confirmUnlink"
      :title="plexStatus?.can_remove_identity ? 'Unlink Plex Account' : 'Disconnect Plex Watchlist'"
      :message="
        plexStatus?.can_remove_identity
          ? 'Unlink your Plex account and remove Plex-synced watchlist items? Your local Marquee bookmarks will be kept.'
          : 'Disconnect Plex Watchlist sync and remove Plex-synced watchlist items? Your Plex sign-in will remain active so you are not locked out.'
      "
      :confirm-label="plexStatus?.can_remove_identity ? 'Unlink Plex' : 'Disconnect'"
      danger
      :busy="unlinkBusy"
      :error="unlinkError"
      @close="confirmUnlink = false; unlinkError = null"
      @confirm="handleUnlink"
    />
  </section>
</template>

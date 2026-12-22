<script setup lang="ts">
/**
 * Self-service Trakt OAuth Device Code account linking & personal Watchlist sync card (`/account/profile`).
 *
 * Uses `/api/v1/account/trakt/*` endpoints (interactive session only) to initiate and poll
 * Trakt Device Code authorization (`trakt.tv/activate`), toggle auto-requesting, trigger
 * on-demand Watchlist syncs, and unlink/revoke Trakt tokens.
 */
import { onBeforeUnmount, onMounted, ref } from 'vue';
import {
  AlertTriangle,
  Bookmark,
  Check,
  CheckCircle2,
  Copy,
  ExternalLink,
  Link2,
  Loader2,
  RefreshCw,
  Unlink,
} from 'lucide-vue-next';
import {
  getAccountTraktStatus,
  pollAccountTraktLink,
  putAccountTrakt,
  startAccountTraktLink,
  syncTraktWatchlist,
  unlinkAccountTrakt,
  type TraktAccountLinkStatusResponse,
  type TraktDeviceLinkStartResponse,
} from '@/api/watchlist';
import { errorMessage } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { isSafeHttpUrl } from '@/lib/navigation';

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
}>();

const loading = ref(true);
const saving = ref(false);
const syncing = ref(false);
const unlinking = ref(false);
const status = ref<TraktAccountLinkStatusResponse | null>(null);

const deviceAuth = ref<TraktDeviceLinkStartResponse | null>(null);
const polling = ref(false);
const copied = ref(false);
let pollTimer: ReturnType<typeof setTimeout> | null = null;
let copiedTimer: ReturnType<typeof setTimeout> | null = null;
let pollInFlight = false;
let pollDeadline = 0;
let pollSessionId = 0;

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

let loadController: AbortController | null = null;

onBeforeUnmount(() => {
  loadController?.abort();
  loadController = null;
  stopPolling();
  if (copiedTimer) {
    clearTimeout(copiedTimer);
    copiedTimer = null;
  }
});

async function loadStatus(): Promise<void> {
  loadController?.abort();
  const controller = new AbortController();
  loadController = controller;
  loading.value = true;
  try {
    status.value = await getAccountTraktStatus(controller.signal);
  } catch (err) {
    if (controller.signal.aborted) return;
    emit('error', errorMessage(err, 'Failed to load Trakt watchlist status.'));
  } finally {
    if (loadController === controller) {
      loading.value = false;
    }
  }
}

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
    const res = await pollAccountTraktLink(pollId);
    if (sessionId !== pollSessionId || !polling.value) return;
    if (res.status === 'linked' && res.link) {
      stopPolling();
      status.value = res.link;
      emit(
        'feedback',
        res.link.username
          ? `Connected Trakt account '@${res.link.username}' for Watchlist sync.`
          : 'Connected Trakt account for Watchlist sync.',
      );
      return;
    }
    if (res.status === 'expired') {
      stopPolling();
      emit('error', 'Trakt activation code expired. Please start again.');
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
    emit('error', errorMessage(err, 'Failed to complete Trakt account linking.'));
  } finally {
    if (sessionId === pollSessionId) {
      pollInFlight = false;
    }
  }
}

async function beginTraktLink(): Promise<void> {
  stopPolling();
  const sessionId = pollSessionId;
  polling.value = true;
  try {
    const started = await startAccountTraktLink();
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
    emit('error', errorMessage(err, 'Unable to start Trakt OAuth Device Flow.'));
  }
}

async function handleToggleAutoRequest(event: Event): Promise<void> {
  if (!status.value?.linked) return;
  const input = event.target as HTMLInputElement | null;
  const prevValue = status.value.auto_request_enabled;
  saving.value = true;
  try {
    status.value = await putAccountTrakt({
      auto_request_enabled: !prevValue,
    });
    emit(
      'feedback',
      status.value.auto_request_enabled
        ? 'Trakt Watchlist auto-request enabled.'
        : 'Trakt Watchlist auto-request disabled.',
    );
  } catch (err) {
    if (input) {
      input.checked = prevValue;
    }
    emit('error', errorMessage(err, 'Failed to update Trakt auto-request setting.'));
  } finally {
    saving.value = false;
  }
}

async function handleSync(): Promise<void> {
  syncing.value = true;
  try {
    const res = await syncTraktWatchlist();
    emit('feedback', `Trakt Watchlist sync queued (job #${res.job_id}).`);
  } catch (err) {
    emit('error', errorMessage(err, 'Failed to queue Trakt Watchlist sync.'));
  } finally {
    syncing.value = false;
  }
}

async function handleUnlink(): Promise<void> {
  stopPolling();
  unlinking.value = true;
  try {
    await unlinkAccountTrakt();
    if (status.value) {
      status.value = {
        ...status.value,
        linked: false,
        username: null,
        token_stale: false,
        auto_request_enabled: false,
        last_synced_at: null,
      };
    }
    emit('feedback', 'Trakt Watchlist account unlinked.');
  } catch (err) {
    emit('error', errorMessage(err, 'Failed to unlink Trakt account.'));
  } finally {
    unlinking.value = false;
  }
}

onMounted(() => void loadStatus());
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <span class="micro-label inline-flex items-center gap-1.5">
        <Bookmark class="h-3.5 w-3.5 text-accent" />
        <span>TRAKT WATCHLIST</span>
      </span>
      <span
        v-if="status"
        class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
        :class="
          status.linked
            ? status.token_stale
              ? 'bg-warn-soft text-warn'
              : 'bg-ok-soft text-ok'
            : 'bg-bg text-muted'
        "
      >
        {{ status.linked ? (status.token_stale ? 'Reconnect Needed' : 'Linked') : 'Not Linked' }}
      </span>
    </header>

    <div class="p-4 space-y-3">
      <p class="text-xs text-muted">
        Connect your Trakt account via OAuth Device Code to sync your personal Trakt Watchlist into Discover and optionally auto-request unowned movies &amp; shows.
      </p>

      <div v-if="loading" class="text-xs font-mono text-muted">Loading…</div>

      <template v-else-if="status">
        <div
          v-if="!status.oauth_configured"
          class="flex items-start gap-2 rounded-ui border border-border bg-bg p-3 text-xs text-muted"
        >
          <AlertTriangle class="h-4 w-4 shrink-0 text-warn mt-0.5" />
          <span>
            Trakt OAuth is not configured yet. An administrator needs to add a Trakt Client ID &amp; Client Secret in <strong>Settings → Metadata</strong>.
          </span>
        </div>

        <div
          v-if="status.linked"
          class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-bg p-3"
        >
          <div class="space-y-0.5 text-xs">
            <div class="flex items-center gap-1.5 font-medium text-fg">
              <CheckCircle2 class="h-3.5 w-3.5 text-ok" />
              <span>{{ status.username ? `@${status.username}` : 'Trakt Account Linked' }}</span>
            </div>
            <p class="font-mono text-[11px] text-muted">
              {{
                status.last_synced_at
                  ? `Last synced ${new Date(status.last_synced_at).toLocaleString()}`
                  : 'Not synced yet'
              }}
            </p>
          </div>
          <div class="flex flex-wrap items-center gap-1.5">
            <button
              v-if="status.token_stale && status.oauth_configured"
              type="button"
              class="btn btn-primary btn-sm"
              :disabled="polling"
              @click="beginTraktLink"
            >
              <Link2 class="h-3.5 w-3.5" />
              <span>Reconnect</span>
            </button>
            <button type="button" class="btn btn-sm" :disabled="syncing" @click="handleSync">
              <Loader2 v-if="syncing" class="h-3.5 w-3.5 animate-spin" />
              <RefreshCw v-else class="h-3.5 w-3.5" />
              <span>Sync Now</span>
            </button>
            <button type="button" class="btn btn-sm text-err" :disabled="unlinking" @click="handleUnlink">
              <Unlink class="h-3.5 w-3.5" />
              <span>Unlink</span>
            </button>
          </div>
        </div>

        <label v-if="status.linked" class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input
            type="checkbox"
            :checked="status.auto_request_enabled"
            :disabled="saving"
            class="accent-[var(--accent)]"
            @change="handleToggleAutoRequest"
          />
          <span>Auto-request new Trakt Watchlist items using my default quality profile</span>
        </label>

        <!-- Active Device Code Panel -->
        <div
          v-if="deviceAuth"
          class="rounded-ui border border-accent/40 bg-bg p-3.5 space-y-2.5"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <span class="text-xs font-semibold text-fg">Enter this code on Trakt</span>
            <span class="inline-flex items-center gap-1.5 font-mono text-[11px] text-muted">
              <Loader2 class="h-3.5 w-3.5 animate-spin text-accent" />
              Waiting for approval…
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-2">
            <code class="px-3 py-1.5 rounded-ui border border-border bg-card font-mono text-base font-bold tracking-widest text-fg">
              {{ deviceAuth.user_code }}
            </code>
            <button type="button" class="btn btn-sm" @click="copyCode">
              <Check v-if="copied" class="h-3.5 w-3.5 text-ok" />
              <Copy v-else class="h-3.5 w-3.5" />
              <span>{{ copied ? 'Copied' : 'Copy Code' }}</span>
            </button>
            <a
              :href="deviceAuth.verification_url"
              target="_blank"
              rel="noopener noreferrer"
              class="btn btn-primary btn-sm"
            >
              <ExternalLink class="h-3.5 w-3.5" />
              <span>Open Trakt Activate</span>
            </a>
            <button type="button" class="btn btn-sm" @click="stopPolling">Cancel</button>
          </div>
        </div>

        <div v-else-if="!status.linked && status.oauth_configured">
          <button
            type="button"
            class="btn btn-primary btn-sm"
            :disabled="polling"
            @click="beginTraktLink"
          >
            <Loader2 v-if="polling" class="h-3.5 w-3.5 animate-spin" />
            <Link2 v-else class="h-3.5 w-3.5" />
            <span>Connect Trakt Account</span>
          </button>
        </div>
      </template>
    </div>
  </section>
</template>

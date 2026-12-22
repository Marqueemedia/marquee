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
} from '@/api/watchlist';
import { useTraktDeviceAuth } from '@/composables/useTraktDeviceAuth';
import { errorMessage } from '@/lib/api';

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
}>();

const loading = ref(true);
const saving = ref(false);
const syncing = ref(false);
const unlinking = ref(false);
const status = ref<TraktAccountLinkStatusResponse | null>(null);

const {
  deviceAuth,
  polling,
  copied,
  beginAuth: beginTraktLink,
  stopPolling,
  copyCode,
} = useTraktDeviceAuth({
  start: startAccountTraktLink,
  poll: async (pollId) => {
    const res = await pollAccountTraktLink(pollId);
    if (res.status === 'linked' && res.link) {
      status.value = res.link;
      emit(
        'feedback',
        res.link.username
          ? `Connected Trakt account '@${res.link.username}' for Watchlist sync.`
          : 'Connected Trakt account for Watchlist sync.',
      );
      return { status: 'complete' };
    }
    if (res.status === 'expired' || res.status === 'denied' || res.status === 'slow_down') {
      return { status: res.status };
    }
    return { status: 'pending' };
  },
  onError: (msg) => emit('error', msg),
  startErrorFallback: 'Unable to start Trakt OAuth Device Flow.',
  pollErrorFallback: 'Failed to complete Trakt account linking.',
});

let loadController: AbortController | null = null;

onBeforeUnmount(() => {
  loadController?.abort();
  loadController = null;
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

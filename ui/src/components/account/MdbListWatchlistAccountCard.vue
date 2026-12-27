<script setup lang="ts">
import { onMounted, ref } from 'vue';
import { Bookmark, CheckCircle2, Loader2, RefreshCw, Unlink } from 'lucide-vue-next';
import {
  getAccountMdbListStatus,
  putAccountMdbList,
  syncMdbListWatchlist,
  unlinkAccountMdbList,
  type MdbListAccountLinkStatusResponse,
} from '@/api/watchlist';
import { errorMessage } from '@/lib/api';

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
}>();

const loading = ref(true);
const saving = ref(false);
const syncing = ref(false);
const unlinking = ref(false);
const status = ref<MdbListAccountLinkStatusResponse | null>(null);
const apiKeyInput = ref('');

async function loadStatus(): Promise<void> {
  loading.value = true;
  try {
    status.value = await getAccountMdbListStatus();
  } catch (err) {
    emit('error', errorMessage(err, 'Failed to load MDBList watchlist status.'));
  } finally {
    loading.value = false;
  }
}

async function handleLink(): Promise<void> {
  const key = apiKeyInput.value.trim();
  if (!key) return;
  saving.value = true;
  try {
    status.value = await putAccountMdbList({
      api_key: key,
      auto_request_enabled: status.value?.auto_request_enabled ?? false,
    });
    apiKeyInput.value = '';
    emit('feedback', 'MDBList Watchlist account linked.');
  } catch (err) {
    emit('error', errorMessage(err, 'Failed to link MDBList API key.'));
  } finally {
    saving.value = false;
  }
}

async function handleToggleAutoRequest(event: Event): Promise<void> {
  if (!status.value?.linked) return;
  const input = event.target as HTMLInputElement | null;
  const prevValue = status.value.auto_request_enabled;
  const nextValue = !prevValue;
  saving.value = true;
  try {
    status.value = await putAccountMdbList({
      auto_request_enabled: nextValue,
    });
    emit(
      'feedback',
      status.value.auto_request_enabled
        ? 'MDBList Watchlist auto-request enabled.'
        : 'MDBList Watchlist auto-request disabled.',
    );
  } catch (err) {
    if (input) input.checked = prevValue;
    emit('error', errorMessage(err, 'Failed to update MDBList auto-request setting.'));
  } finally {
    saving.value = false;
  }
}

async function handleSync(): Promise<void> {
  syncing.value = true;
  try {
    const res = await syncMdbListWatchlist();
    emit('feedback', `MDBList Watchlist sync queued (job #${res.job_id}).`);
  } catch (err) {
    emit('error', errorMessage(err, 'Failed to queue MDBList Watchlist sync.'));
  } finally {
    syncing.value = false;
  }
}

async function handleUnlink(): Promise<void> {
  unlinking.value = true;
  try {
    await unlinkAccountMdbList();
    status.value = {
      linked: false,
      username: null,
      token_stale: false,
      auto_request_enabled: false,
      last_synced_at: null,
    };
    emit('feedback', 'MDBList Watchlist account unlinked.');
  } catch (err) {
    emit('error', errorMessage(err, 'Failed to unlink MDBList account.'));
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
        <span>MDBLIST WATCHLIST</span>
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
        {{ status.linked ? (status.token_stale ? 'Key Expired' : 'Linked') : 'Not Linked' }}
      </span>
    </header>

    <div class="p-4 space-y-3">
      <p class="text-xs text-muted">
        Link your personal MDBList API key (from <code class="font-mono">mdblist.com/preferences</code>) to sync your MDBList Watchlist into Discover and optionally auto-request items.
      </p>

      <div v-if="loading" class="text-xs font-mono text-muted">Loading…</div>

      <template v-else-if="status">
        <div
          v-if="status.linked"
          class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-bg p-3"
        >
          <div class="space-y-0.5 text-xs">
            <div class="flex items-center gap-1.5 font-medium text-fg">
              <CheckCircle2 class="h-3.5 w-3.5 text-ok" />
              <span>{{ status.username ? `@${status.username}` : 'MDBList Account Linked' }}</span>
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
            @change="handleToggleAutoRequest($event)"
          />
          <span>Auto-request new MDBList Watchlist items using my default quality profile</span>
        </label>

        <form class="flex flex-wrap items-center gap-2" @submit.prevent="handleLink">
          <input
            v-model="apiKeyInput" aria-label="Personal MDBList API key"
            type="password"
            autocomplete="new-password"
            class="field flex-1 min-w-[200px] text-base sm:text-sm font-mono"
            :placeholder="status.linked ? 'Paste new API key to rotate…' : 'Paste your personal MDBList API key…'"
          />
          <button
            type="submit"
            class="btn btn-primary btn-sm"
            :disabled="saving || !apiKeyInput.trim()"
          >
            <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
            <span>{{ status.linked ? 'Update Key' : 'Link MDBList' }}</span>
          </button>
        </form>
      </template>
    </div>
  </section>
</template>

<script setup lang="ts">
import { onBeforeUnmount, onMounted, reactive, ref } from 'vue';
import { ExternalLink, KeyRound, Loader2, RefreshCw, Server } from 'lucide-vue-next';
import { pollPlexPin, startPlexPin, type DiscoveredPlexServer } from '@/api/integrations';
import {
  grantExternalAuthUser,
  listPlexAuthUsers,
  type ExternalLinkedUserResponse,
  type ExternalServerUserResponse,
  type MarqueeUserOptionResponse,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';
import { isSafeHttpUrl } from '@/lib/navigation';
import ExternalAccessGrantsPanel from './ExternalAccessGrantsPanel.vue';
import type { AuthFormState } from './types';

const props = defineProps<{
  form: AuthFormState;
  roleOptions: string[];
  canManageUsers: boolean;
  initialMachineId: string;
  busyRevokeId: string | null;
}>();

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
  revoke: [externalId: string, label: string];
}>();

const plexPolling = ref(false);
const plexAuthUrl = ref<string | null>(null);
const plexDiscoveryToken = ref<string | null>(null);
const plexConnected = ref(false);
const plexServers = ref<DiscoveredPlexServer[]>([]);
const selectedPlexMachineId = ref(props.initialMachineId);
const serverUsers = ref<ExternalServerUserResponse[]>([]);
const linkedUsers = ref<ExternalLinkedUserResponse[]>([]);
const marqueeUsers = ref<MarqueeUserOptionResponse[]>([]);
const grantSelection = reactive<Record<string, string>>({});
const loadingUsers = ref(false);
const busyGrantId = ref<string | null>(null);

let plexTimer: ReturnType<typeof setInterval> | null = null;
let isDisposed = false;
let plexSessionSeq = 0;

function stopPlexPolling(): void {
  plexSessionSeq += 1;
  if (plexTimer) {
    clearInterval(plexTimer);
    plexTimer = null;
  }
  plexPolling.value = false;
}

onBeforeUnmount(() => {
  isDisposed = true;
  stopPlexPolling();
});

async function loadUsers(): Promise<void> {
  if (!props.canManageUsers) return;
  loadingUsers.value = true;
  emit('error', '');
  try {
    const res = await listPlexAuthUsers({
      discovery_token: plexDiscoveryToken.value,
      machine_id: selectedPlexMachineId.value || null,
    });
    // Once the backend persists the discovery token, clear the short-lived ephemeral
    // token so future refreshes after 15 minutes use the persisted encrypted DB token.
    if (plexDiscoveryToken.value) {
      plexDiscoveryToken.value = null;
      plexConnected.value = true;
    }
    if (res.server_users.length > 0) {
      plexConnected.value = true;
    }
    serverUsers.value = res.server_users;
    linkedUsers.value = res.linked_users;
    marqueeUsers.value = res.marquee_users;
    for (const u of res.server_users) {
      if (!grantSelection[u.external_id]) {
        grantSelection[u.external_id] = `create:${props.form.plex.default_role || 'Requester'}`;
      }
    }
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to load Plex server users.');
  } finally {
    loadingUsers.value = false;
  }
}

defineExpose({ reloadUsers: loadUsers });

onMounted(() => {
  void loadUsers();
});

function pickServer(srv: DiscoveredPlexServer): void {
  selectedPlexMachineId.value = srv.machine_id;
  const existing = props.form.plex.allowed_machine_ids_text
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);
  if (!existing.includes(srv.machine_id)) {
    existing.push(srv.machine_id);
    props.form.plex.allowed_machine_ids_text = existing.join(', ');
  }
  void loadUsers();
}

async function beginDiscovery(): Promise<void> {
  stopPlexPolling();
  const seq = plexSessionSeq;
  emit('error', '');
  emit('feedback', '');
  plexPolling.value = true;
  try {
    const pin = await startPlexPin();
    if (isDisposed || seq !== plexSessionSeq) return;
    if (!isSafeHttpUrl(pin.auth_url)) {
      stopPlexPolling();
      emit('error', 'Received an unsafe Plex authentication URL.');
      return;
    }
    plexAuthUrl.value = pin.auth_url;
    window.open(pin.auth_url, '_blank', 'noopener,noreferrer');

    const startedAt = Date.now();
    let pollInFlight = false;
    plexTimer = setInterval(async () => {
      if (isDisposed || seq !== plexSessionSeq) {
        stopPlexPolling();
        return;
      }
      if (pollInFlight) return;
      if (Date.now() - startedAt > 180_000) {
        stopPlexPolling();
        emit('error', 'Plex sign-in timed out.');
        return;
      }
      pollInFlight = true;
      try {
        const res = await pollPlexPin(pin.pin_id);
        if (isDisposed || seq !== plexSessionSeq) return;
        if (res.status === 'authenticated') {
          stopPlexPolling();
          plexDiscoveryToken.value = res.discovery_token;
          plexServers.value = res.servers ?? [];
          if (plexServers.value.length > 0) {
            pickServer(plexServers.value[0]!);
          } else {
            void loadUsers();
          }
          emit('feedback', `Signed in to Plex — discovered ${plexServers.value.length} server(s).`);
        }
      } catch (err) {
        stopPlexPolling();
        emit('error', err instanceof ApiClientError ? err.message : 'Plex discovery failed.');
      } finally {
        pollInFlight = false;
      }
    }, 2000);
  } catch (err) {
    stopPlexPolling();
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to start Plex sign-in.');
  }
}

async function handleGrant(u: ExternalServerUserResponse): Promise<void> {
  const choice = grantSelection[u.external_id] || `create:${props.form.plex.default_role}`;
  const isLink = choice.startsWith('link:');
  const target = choice.slice(choice.indexOf(':') + 1);
  busyGrantId.value = u.external_id;
  emit('error', '');
  emit('feedback', '');
  try {
    await grantExternalAuthUser('plex', {
      external_id: u.external_id,
      external_username: u.username,
      external_email: u.email ?? null,
      mode: isLink ? 'link' : 'create',
      marquee_user_id: isLink ? target : null,
      role: isLink ? null : target,
    });
    emit('feedback', `Granted Marquee access to ${u.username}.`);
    await loadUsers();
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : `Failed to grant access to ${u.username}.`);
  } finally {
    busyGrantId.value = null;
  }
}
</script>

<template>
  <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
    <input v-model="form.plex.enabled" type="checkbox" class="accent-[var(--accent)]" />
    <span>Enable Sign in with Plex</span>
  </label>

  <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
    <label class="block space-y-1">
      <span class="micro-label">Default Role (when granting new users)</span>
      <select v-model="form.plex.default_role" class="field text-base sm:text-sm">
        <option v-for="r in roleOptions" :key="r" :value="r">{{ r }}</option>
      </select>
    </label>
    <label class="block space-y-1">
      <span class="micro-label">Allowed Server Machine IDs</span>
      <input
        v-model="form.plex.allowed_machine_ids_text"
        type="text"
        class="field font-mono text-base sm:text-sm"
        placeholder="Auto-filled when you pick a Plex server"
      />
    </label>
  </div>

  <div class="flex flex-wrap gap-4">
    <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
      <input v-model="form.plex.require_server_access" type="checkbox" class="accent-[var(--accent)]" />
      <span>Require access to an allowed Plex server</span>
    </label>
    <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
      <input v-model="form.plex.auto_provision" type="checkbox" class="accent-[var(--accent)]" />
      <span>Auto-provision all server users (unchecked = explicit grant required)</span>
    </label>
  </div>

  <div v-if="canManageUsers" class="space-y-3 rounded-ui border border-border bg-obi/60 p-3.5">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div>
        <div class="flex flex-wrap items-center gap-2">
          <span class="micro-label">PLEX SERVER USERS &amp; EXPLICIT ACCESS GRANTS</span>
          <span
            v-if="serverUsers.length > 0"
            class="px-1.5 py-0.5 font-mono text-[10px] border border-ok/40 bg-ok-soft text-ok rounded-chip"
          >
            Connected · {{ serverUsers.length }} user{{ serverUsers.length === 1 ? '' : 's' }}
          </span>
        </div>
        <p class="text-xs text-muted mt-0.5">
          <template v-if="serverUsers.length > 0">
            Connected to Plex using your saved credentials. Grant Marquee access below or refresh anytime.
          </template>
          <template v-else>
            Sign in with your Plex admin account to pull users who have access to your server, then explicitly grant Marquee access per user.
          </template>
        </p>
      </div>
      <div class="flex flex-wrap items-center gap-2 shrink-0">
        <button
          v-if="serverUsers.length > 0 || plexServers.length > 0 || plexConnected"
          type="button"
          class="btn btn-sm"
          :disabled="loadingUsers"
          @click="loadUsers"
        >
          <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loadingUsers }" />
          <span>Refresh Users</span>
        </button>
        <button
          type="button"
          class="btn btn-sm"
          :class="serverUsers.length > 0 || plexDiscoveryToken || plexConnected ? '' : 'btn-primary'"
          :disabled="plexPolling"
          @click="beginDiscovery"
        >
          <Loader2 v-if="plexPolling" class="h-3.5 w-3.5 animate-spin" />
          <KeyRound v-else class="h-3.5 w-3.5" />
          <span>
            {{
              plexPolling
                ? 'Waiting for Plex…'
                : serverUsers.length > 0 || plexDiscoveryToken || plexConnected
                  ? 'Switch Plex Account'
                  : 'Sign in with Plex'
            }}
          </span>
        </button>
      </div>
    </div>

    <div v-if="plexPolling && plexAuthUrl && isSafeHttpUrl(plexAuthUrl)" class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs">
      <span class="text-muted">Complete sign-in in Plex:</span>
      <a :href="plexAuthUrl" target="_blank" rel="noopener noreferrer" class="btn btn-sm">
        <ExternalLink class="h-3.5 w-3.5" />
        <span>Open Plex</span>
      </a>
    </div>

    <div v-if="plexServers.length" class="flex flex-wrap items-center gap-1.5">
      <button
        v-for="srv in plexServers"
        :key="srv.machine_id"
        type="button"
        class="px-2.5 py-1 rounded-ui border text-xs flex items-center gap-1.5 cursor-pointer"
        :class="selectedPlexMachineId === srv.machine_id ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-fg'"
        @click="pickServer(srv)"
      >
        <Server class="h-3.5 w-3.5" />
        <span>{{ srv.name }}</span>
      </button>
    </div>

    <ExternalAccessGrantsPanel
      provider="plex"
      :server-users="serverUsers"
      :linked-users="linkedUsers"
      :marquee-users="marqueeUsers"
      :grant-selection="grantSelection"
      :role-options="roleOptions"
      :busy-id="busyGrantId || busyRevokeId"
      granted-heading="Currently Granted Plex Accounts"
      empty-granted-text="No Plex accounts have been explicitly granted access yet."
      linked-prefix="Plex"
      @grant="handleGrant"
      @revoke="(extId, label) => emit('revoke', extId, label)"
    />
  </div>
</template>

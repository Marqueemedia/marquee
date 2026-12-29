<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import {
  CheckCircle2,
  ExternalLink,
  KeyRound,
  Loader2,
  RefreshCw,
  Save,
  Server,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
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

export type PlexAuthModalMode = 'add' | 'edit' | 'users';

export interface SavePlexAuthPayload {
  mode: 'add' | 'edit';
  previousMachineId: string | null;
  machineId: string | null;
  serverName?: string | null;
  enabled: boolean;
  default_role: string;
  require_server_access: boolean;
  auto_provision: boolean;
}

const props = defineProps<{
  open: boolean;
  mode: PlexAuthModalMode;
  targetMachineId: string | null;
  targetServerName?: string | null;
  form: AuthFormState;
  roleOptions: string[];
  canManageUsers: boolean;
  saving: boolean;
  saveError?: string;
  busyRevokeId: string | null;
}>();

const emit = defineEmits<{
  close: [];
  save: [payload: SavePlexAuthPayload];
  revoke: [externalId: string, label: string];
  'users-changed': [];
  'server-discovered': [machineId: string, name: string];
}>();

const modalError = ref('');
const modalFeedback = ref('');
const submitting = ref(false);

// Plex PIN OAuth discovery state
const plexPolling = ref(false);
const plexAuthUrl = ref<string | null>(null);
const plexDiscoveryToken = ref<string | null>(null);
const plexServers = ref<DiscoveredPlexServer[]>([]);
const plexConnected = ref(false);
const showManualMachineId = ref(false);

// Form draft for add / edit modes
const draft = reactive({
  machineId: '',
  serverName: '',
  enabled: true,
  default_role: 'Requester',
  require_server_access: true,
  auto_provision: false,
});

// Users & grants state for users mode
const loadingUsers = ref(false);
const busyGrantId = ref<string | null>(null);
const serverUsers = ref<ExternalServerUserResponse[]>([]);
const linkedUsers = ref<ExternalLinkedUserResponse[]>([]);
const marqueeUsers = ref<MarqueeUserOptionResponse[]>([]);
const grantSelection = reactive<Record<string, string>>({});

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
  plexAuthUrl.value = null;
}

onBeforeUnmount(() => {
  isDisposed = true;
  stopPlexPolling();
  plexDiscoveryToken.value = null;
  plexAuthUrl.value = null;
});

const modalTitle = computed(() => {
  if (props.mode === 'add') return 'Add Plex Auth Server';
  if (props.mode === 'edit') {
    return props.targetServerName
      ? `Edit ${props.targetServerName}`
      : props.targetMachineId
        ? 'Edit Plex Auth Server'
        : 'Edit Plex Auth Policy';
  }
  return props.targetServerName
    ? `Plex Users — ${props.targetServerName}`
    : 'Plex Server Users & Access Grants';
});

const modalSubtitle = computed(() => {
  if (props.mode === 'add') {
    return 'Sign in with Plex to select a server for Sign in with Plex and user discovery.';
  }
  if (props.mode === 'edit') {
    return 'Update the Plex server machine ID or authentication policy.';
  }
  return props.targetMachineId
    ? `Server ID: ${props.targetMachineId}`
    : 'View discovered Plex users and explicitly grant or revoke Marquee access.';
});

const effectiveMachineId = computed(() =>
  props.mode === 'users'
    ? (props.targetMachineId || '').trim()
    : draft.machineId.trim(),
);

async function loadUsers(persistOnly = false): Promise<void> {
  if (!props.canManageUsers) return;
  loadingUsers.value = true;
  if (!persistOnly) {
    modalError.value = '';
  }
  try {
    const res = await listPlexAuthUsers({
      discovery_token: plexDiscoveryToken.value,
      machine_id: effectiveMachineId.value || null,
    });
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
    if (!persistOnly) {
      modalError.value =
        err instanceof ApiClientError ? err.message : 'Failed to load Plex server users.';
    }
  } finally {
    loadingUsers.value = false;
  }
}

defineExpose({ reloadUsers: () => loadUsers(false) });

watch(
  () => [props.open, props.mode, props.targetMachineId] as const,
  ([isOpen, mode, targetMid]) => {
    stopPlexPolling();
    if (!isOpen) {
      plexAuthUrl.value = null;
      plexDiscoveryToken.value = null;
      submitting.value = false;
      return;
    }
    modalError.value = '';
    modalFeedback.value = '';
    plexAuthUrl.value = null;
    plexDiscoveryToken.value = null;
    plexServers.value = [];
    plexConnected.value = false;
    showManualMachineId.value = mode === 'edit' && Boolean(targetMid);

    draft.machineId = targetMid ?? '';
    draft.serverName = props.targetServerName ?? '';
    draft.enabled = mode === 'add' ? true : props.form.plex.enabled;
    draft.default_role = props.form.plex.default_role || 'Requester';
    draft.require_server_access = props.form.plex.require_server_access;
    draft.auto_provision = props.form.plex.auto_provision;

    if (mode === 'users') {
      void loadUsers(false);
    }
  },
  { immediate: true },
);

function pickServer(srv: DiscoveredPlexServer): void {
  draft.machineId = srv.machine_id;
  draft.serverName = srv.name;
  emit('server-discovered', srv.machine_id, srv.name);
  if (props.mode === 'users' || plexDiscoveryToken.value) {
    void loadUsers(props.mode !== 'users');
  }
}

async function beginPlexSignIn(): Promise<void> {
  stopPlexPolling();
  const seq = plexSessionSeq;
  modalError.value = '';
  modalFeedback.value = '';
  plexPolling.value = true;
  try {
    const pin = await startPlexPin();
    if (isDisposed || !props.open || seq !== plexSessionSeq) return;
    if (!isSafeHttpUrl(pin.auth_url)) {
      stopPlexPolling();
      modalError.value = 'Received an unsafe Plex authentication URL.';
      return;
    }
    plexAuthUrl.value = pin.auth_url;
    window.open(pin.auth_url, '_blank', 'noopener,noreferrer');

    const startedAt = Date.now();
    let pollInFlight = false;
    let skipTicks = 0;
    plexTimer = setInterval(async () => {
      if (isDisposed || !props.open || seq !== plexSessionSeq) {
        stopPlexPolling();
        return;
      }
      if (pollInFlight) return;
      if (skipTicks > 0) {
        skipTicks -= 1;
        return;
      }
      if (Date.now() - startedAt > 180_000) {
        stopPlexPolling();
        modalError.value = 'Plex sign-in timed out. Please try again.';
        return;
      }
      pollInFlight = true;
      try {
        const res = await pollPlexPin(pin.pin_id);
        if (isDisposed || !props.open || seq !== plexSessionSeq) return;
        if (res.status === 'authenticated') {
          stopPlexPolling();
          plexDiscoveryToken.value = res.discovery_token;
          plexServers.value = res.servers ?? [];
          for (const srv of plexServers.value) {
            emit('server-discovered', srv.machine_id, srv.name);
          }
          if (props.mode === 'users') {
            await loadUsers(false);
            modalFeedback.value = `Signed in to Plex — loaded ${serverUsers.value.length} user(s).`;
          } else {
            if (plexServers.value.length > 0) {
              const matched =
                plexServers.value.find((s) => s.machine_id === draft.machineId) ??
                plexServers.value[0]!;
              pickServer(matched);
            } else {
              void loadUsers(true);
            }
            modalFeedback.value = `Signed in to Plex — discovered ${plexServers.value.length} server(s).`;
          }
        }
      } catch (err) {
        if (isDisposed || !props.open || seq !== plexSessionSeq) return;
        if (err instanceof ApiClientError && err.status === 429) {
          skipTicks = 2;
          return;
        }
        stopPlexPolling();
        modalError.value =
          err instanceof ApiClientError ? err.message : 'Plex authentication failed.';
      } finally {
        pollInFlight = false;
      }
    }, 3500);
  } catch (err) {
    if (isDisposed || !props.open || seq !== plexSessionSeq) return;
    stopPlexPolling();
    modalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to start Plex sign-in.';
  }
}

async function handleSubmit(): Promise<void> {
  if (props.mode === 'users' || props.saving || submitting.value) return;
  modalError.value = '';
  const trimmedMid = draft.machineId.trim();
  if (props.mode === 'add' && !trimmedMid) {
    modalError.value = 'Sign in with Plex to pick a server, or enter a Server Machine ID.';
    return;
  }
  submitting.value = true;
  try {
    // Ensure any active discovery token is persisted to the backend before closing
    if (plexDiscoveryToken.value) {
      await loadUsers(true);
    }
    if (isDisposed || !props.open) return;
    emit('save', {
      mode: props.mode,
      previousMachineId: props.targetMachineId,
      machineId: trimmedMid || null,
      serverName: draft.serverName.trim() || null,
      enabled: draft.enabled,
      default_role: draft.default_role,
      require_server_access: draft.require_server_access,
      auto_provision: draft.auto_provision,
    });
  } finally {
    submitting.value = false;
  }
}

async function handleGrant(u: ExternalServerUserResponse): Promise<void> {
  const choice = grantSelection[u.external_id] || `create:${props.form.plex.default_role}`;
  const isLink = choice.startsWith('link:');
  const target = choice.slice(choice.indexOf(':') + 1);
  busyGrantId.value = u.external_id;
  modalError.value = '';
  modalFeedback.value = '';
  try {
    await grantExternalAuthUser('plex', {
      external_id: u.external_id,
      external_username: u.username,
      external_email: u.email ?? null,
      mode: isLink ? 'link' : 'create',
      marquee_user_id: isLink ? target : null,
      role: isLink ? null : target,
    });
    modalFeedback.value = `Granted Marquee access to ${u.username}.`;
    await loadUsers(false);
    emit('users-changed');
  } catch (err) {
    modalError.value =
      err instanceof ApiClientError
        ? err.message
        : `Failed to grant access to ${u.username}.`;
  } finally {
    busyGrantId.value = null;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="modalTitle"
    :subtitle="modalSubtitle"
    size="lg"
    :busy="saving || submitting"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <div
        v-if="modalFeedback"
        class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
        role="status"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0" />
        <span>{{ modalFeedback }}</span>
      </div>
      <p v-if="modalError || saveError" class="alert alert-err" role="alert">{{ modalError || saveError }}</p>

      <!-- ADD / EDIT SERVER & POLICY MODE -->
      <form v-if="mode === 'add' || mode === 'edit'" class="space-y-4" @submit.prevent="handleSubmit">
        <div
          v-if="mode === 'add' || targetMachineId"
          class="space-y-3 rounded-ui border border-border bg-obi/60 p-3.5"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div>
              <span class="micro-label">PLEX SERVER CONNECTION</span>
              <p class="text-xs text-muted mt-0.5">
                Sign in with the Plex account that owns or accesses this server to pick it automatically.
              </p>
            </div>
            <button
              type="button"
              class="btn btn-sm btn-primary shrink-0"
              :disabled="plexPolling"
              @click="beginPlexSignIn"
            >
              <Loader2 v-if="plexPolling" class="h-3.5 w-3.5 animate-spin" />
              <KeyRound v-else class="h-3.5 w-3.5" />
              <span>{{ plexPolling ? 'Waiting for Plex…' : 'Sign in with Plex' }}</span>
            </button>
          </div>

          <div
            v-if="plexPolling && plexAuthUrl && isSafeHttpUrl(plexAuthUrl)"
            class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs"
          >
            <span class="text-muted">Complete sign-in in Plex:</span>
            <a :href="plexAuthUrl" target="_blank" rel="noopener noreferrer" class="btn btn-sm">
              <ExternalLink class="h-3.5 w-3.5" />
              <span>Open Plex</span>
            </a>
          </div>

          <div v-if="plexServers.length > 0" class="space-y-1.5">
            <span class="micro-label">SELECT PLEX SERVER</span>
            <div class="flex flex-wrap items-center gap-1.5">
              <button
                v-for="srv in plexServers"
                :key="srv.machine_id"
                type="button"
                class="px-2.5 py-1.5 rounded-ui border text-xs flex items-center gap-1.5 cursor-pointer"
                :class="
                  draft.machineId === srv.machine_id
                    ? 'border-accent bg-accent text-accent-fg font-semibold'
                    : 'border-border bg-bg text-fg'
                "
                @click="pickServer(srv)"
              >
                <Server class="h-3.5 w-3.5" />
                <span>{{ srv.name }}</span>
              </button>
            </div>
          </div>

          <div v-if="draft.machineId && !showManualMachineId" class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs">
            <div class="min-w-0">
              <div class="font-semibold text-fg">{{ draft.serverName || 'Selected Plex Server' }}</div>
              <div class="font-mono text-[11px] text-muted truncate">{{ draft.machineId }}</div>
            </div>
            <button
              type="button"
              class="text-xs text-accent hover:underline shrink-0 cursor-pointer"
              @click="showManualMachineId = true"
            >
              Edit ID
            </button>
          </div>

          <div v-else class="space-y-1">
            <div class="flex items-center justify-between">
              <span class="micro-label">SERVER MACHINE ID</span>
              <button
                v-if="!showManualMachineId"
                type="button"
                class="text-[11px] text-accent hover:underline cursor-pointer"
                @click="showManualMachineId = true"
              >
                Enter manually
              </button>
            </div>
            <input
              v-if="showManualMachineId"
              v-model="draft.machineId" aria-label="Plex server machine ID"
              type="text"
              class="field font-mono text-base sm:text-sm"
              placeholder="e.g. 9f8e7d6c5b4a3210..."
            />
          </div>
        </div>

        <div class="space-y-3 rounded-ui border border-border bg-bg p-3.5">
          <span class="micro-label">PLEX AUTHENTICATION POLICY</span>

          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="draft.enabled" type="checkbox" class="accent-[var(--accent)]" />
            <span>Enable Sign in with Plex</span>
          </label>

          <label class="block space-y-1">
            <span class="micro-label">Default Role (when granting new users)</span>
            <select v-model="draft.default_role" class="field text-base sm:text-sm">
              <option v-for="r in roleOptions" :key="r" :value="r">{{ r }}</option>
            </select>
          </label>

          <div class="space-y-2 pt-1">
            <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="draft.require_server_access" type="checkbox" class="accent-[var(--accent)]" />
              <span>Require access to an allowed Plex server</span>
            </label>
            <label class="flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="draft.auto_provision" type="checkbox" class="accent-[var(--accent)]" />
              <span>Auto-provision all server users (unchecked = explicit grant required)</span>
            </label>
          </div>
        </div>

        <div class="flex items-center justify-end gap-2 pt-2 border-t border-border">
          <button type="button" class="btn btn-sm" :disabled="saving" @click="emit('close')">
            Cancel
          </button>
          <button type="submit" class="btn btn-primary btn-sm" :disabled="saving || !canManageUsers">
            <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
            <Save v-else class="h-3.5 w-3.5" />
            <span>{{ mode === 'add' ? 'Add Plex Server' : 'Save Changes' }}</span>
          </button>
        </div>
      </form>

      <!-- VIEW USERS & ACCESS GRANTS MODE -->
      <div v-else class="space-y-3">
        <div class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-border bg-obi/60 p-3">
          <div class="flex flex-wrap items-center gap-2">
            <span class="micro-label">PLEX SERVER USERS</span>
            <span
              v-if="serverUsers.length > 0"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-ok/40 bg-ok-soft text-ok rounded-chip"
            >
              Connected · {{ serverUsers.length }} user{{ serverUsers.length === 1 ? '' : 's' }}
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-2">
            <button
              type="button"
              class="btn btn-sm"
              :disabled="loadingUsers"
              @click="loadUsers(false)"
            >
              <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loadingUsers }" />
              <span>Refresh Users</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :class="serverUsers.length > 0 || plexConnected ? '' : 'btn-primary'"
              :disabled="plexPolling"
              @click="beginPlexSignIn"
            >
              <Loader2 v-if="plexPolling" class="h-3.5 w-3.5 animate-spin" />
              <KeyRound v-else class="h-3.5 w-3.5" />
              <span>
                {{
                  plexPolling
                    ? 'Waiting for Plex…'
                    : serverUsers.length > 0 || plexConnected
                      ? 'Switch Plex Account'
                      : 'Sign in with Plex'
                }}
              </span>
            </button>
          </div>
        </div>

        <div
          v-if="plexPolling && plexAuthUrl && isSafeHttpUrl(plexAuthUrl)"
          class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs"
        >
          <span class="text-muted">Complete sign-in in Plex:</span>
          <a :href="plexAuthUrl" target="_blank" rel="noopener noreferrer" class="btn btn-sm">
            <ExternalLink class="h-3.5 w-3.5" />
            <span>Open Plex</span>
          </a>
        </div>

        <div v-if="loadingUsers && serverUsers.length === 0" class="py-8 flex items-center justify-center gap-2 text-xs font-mono text-muted">
          <Loader2 class="h-4 w-4 animate-spin" />
          <span>Loading Plex server users…</span>
        </div>

        <ExternalAccessGrantsPanel
          v-else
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
    </div>
  </ArchitecturalModal>
</template>

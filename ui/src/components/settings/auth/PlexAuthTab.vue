<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import {
  Pencil,
  Plus,
  Power,
  Server,
  SlidersHorizontal,
  Trash2,
  UserMinus,
  Users,
} from 'lucide-vue-next';
import {
  listPlexAuthUsers,
  type ExternalLinkedUserResponse,
} from '@/api/settings';
import type { AuthFormState } from './types';

const props = defineProps<{
  form: AuthFormState;
  canEditSettings?: boolean;
  canManageUsers: boolean;
  busy: boolean;
  busyRevokeId: string | null;
  serverNames: Record<string, string>;
}>();

const canEdit = computed(() => props.canEditSettings ?? props.canManageUsers);

const emit = defineEmits<{
  add: [];
  edit: [machineId: string | null];
  viewUsers: [machineId: string | null];
  toggle: [];
  remove: [machineId: string];
  revoke: [externalId: string, label: string];
}>();

const linkedUsers = ref<ExternalLinkedUserResponse[]>([]);

const configuredMachineIds = computed(() =>
  props.form.plex.allowed_machine_ids_text
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean),
);

const isConfigured = computed(
  () => configuredMachineIds.value.length > 0 || props.form.plex.enabled,
);

function displayServerName(machineId: string, index: number): string {
  return props.serverNames[machineId] || (configuredMachineIds.value.length === 1 ? 'Plex Server' : `Plex Server ${index + 1}`);
}

async function loadSummary(): Promise<void> {
  if (!props.canManageUsers) return;
  try {
    const res = await listPlexAuthUsers({});
    linkedUsers.value = res.linked_users ?? [];
  } catch {
    // non-fatal summary load
  }
}

defineExpose({ reloadUsers: loadSummary });

onMounted(() => {
  void loadSummary();
});
</script>

<template>
  <!-- Top Header Box (matches SsoAuthTab) -->
  <div class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-obi/60 p-3.5">
    <div class="space-y-0.5 min-w-0">
      <div class="flex flex-wrap items-center gap-2">
        <span class="text-sm font-semibold text-fg">Sign in with Plex</span>
        <span
          v-if="isConfigured"
          class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
          :class="form.plex.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
        >
          {{ form.plex.enabled ? 'Active' : 'Disabled' }}
        </span>
      </div>
      <p class="text-xs text-muted">
        Connect one or more Plex servers for Sign in with Plex and explicit user access grants.
      </p>
    </div>

    <div v-if="canEdit" class="flex flex-wrap items-center gap-1.5 shrink-0">
      <button
        v-if="isConfigured"
        type="button"
        class="btn btn-sm"
        :disabled="busy"
        :title="form.plex.enabled ? 'Disable Sign in with Plex' : 'Enable Sign in with Plex'"
        @click="emit('toggle')"
      >
        <Power class="h-3.5 w-3.5" :class="form.plex.enabled ? 'text-ok' : 'text-muted'" />
        <span>{{ form.plex.enabled ? 'Disable' : 'Enable' }}</span>
      </button>
      <button
        v-if="isConfigured"
        type="button"
        class="btn btn-sm"
        :disabled="busy"
        @click="emit('edit', null)"
      >
        <SlidersHorizontal class="h-3.5 w-3.5" />
        <span>Policy</span>
      </button>
      <button
        type="button"
        class="btn btn-primary btn-sm"
        :disabled="busy"
        @click="emit('add')"
      >
        <Plus class="h-3.5 w-3.5" />
        <span>Add Plex Server</span>
      </button>
    </div>
  </div>

  <!-- Policy Summary Strip -->
  <div
    v-if="isConfigured"
    class="flex flex-wrap items-center gap-x-4 gap-y-1.5 rounded-ui border border-border bg-bg px-3.5 py-2.5 text-[11px] text-muted font-mono"
  >
    <span>Default role: <strong class="text-fg font-medium">{{ form.plex.default_role }}</strong></span>
    <span>Require server access: <strong class="text-fg font-medium">{{ form.plex.require_server_access ? 'On' : 'Off' }}</strong></span>
    <span>Auto-provision: <strong class="text-fg font-medium">{{ form.plex.auto_provision ? 'On' : 'Off' }}</strong></span>
    <span>Granted accounts: <strong class="text-fg font-medium">{{ linkedUsers.length }}</strong></span>
  </div>

  <!-- Empty State -->
  <div
    v-if="configuredMachineIds.length === 0"
    class="rounded-ui border border-dashed border-border bg-bg/60 px-5 py-8 text-center space-y-3"
  >
    <div class="mx-auto flex h-10 w-10 items-center justify-center rounded-full bg-obi text-muted">
      <Server class="h-5 w-5" />
    </div>
    <div class="space-y-1 max-w-md mx-auto">
      <div class="text-sm font-semibold text-fg">No Plex auth servers configured</div>
      <p class="text-xs text-muted">
        Add one or more Plex servers to let friends and family sign in with Plex and manage explicit access grants.
      </p>
    </div>
    <div v-if="canEdit || (canManageUsers && form.plex.enabled)" class="flex flex-wrap items-center justify-center gap-2">
      <button
        v-if="canEdit"
        type="button"
        class="btn btn-primary btn-sm"
        :disabled="busy"
        @click="emit('add')"
      >
        <Plus class="h-3.5 w-3.5" />
        <span>Add Plex Server</span>
      </button>
      <button
        v-if="canManageUsers && form.plex.enabled"
        type="button"
        class="btn btn-sm"
        @click="emit('viewUsers', null)"
      >
        <Users class="h-3.5 w-3.5" />
        <span>View Users</span>
      </button>
    </div>
  </div>

  <!-- Configured Plex Server Cards -->
  <div v-else class="space-y-3">
    <div
      v-for="(mid, idx) in configuredMachineIds"
      :key="mid"
      class="rounded-ui border border-border bg-bg p-4 space-y-3"
    >
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div class="flex items-start gap-2.5 min-w-0 flex-1">
          <div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-ui bg-obi text-accent">
            <Server class="h-4 w-4" />
          </div>
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="text-sm font-semibold text-fg">
                {{ displayServerName(mid, idx) }}
              </span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-accent/15 text-accent">
                Plex
              </span>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
                :class="form.plex.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
              >
                {{ form.plex.enabled ? 'Active' : 'Disabled' }}
              </span>
            </div>
            <div class="font-mono text-[11px] text-muted break-all">
              Machine ID: {{ mid }}
            </div>
          </div>
        </div>

        <div v-if="canManageUsers || canEdit" class="flex flex-wrap items-center gap-1.5 shrink-0">
          <button
            v-if="canManageUsers"
            type="button"
            class="btn btn-sm"
            @click="emit('viewUsers', mid)"
          >
            <Users class="h-3.5 w-3.5" />
            <span>Users</span>
          </button>
          <button
            v-if="canEdit"
            type="button"
            class="btn btn-sm"
            :disabled="busy"
            @click="emit('edit', mid)"
          >
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
          <button
            v-if="canEdit"
            type="button"
            class="btn btn-sm text-err hover:border-err/50"
            :disabled="busy"
            :aria-label="`Remove Plex server ${displayServerName(mid, idx)}`"
            @click="emit('remove', mid)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
  </div>

  <!-- Currently Granted Plex Accounts (read-only summary list with Revoke) -->
  <div v-if="canManageUsers && linkedUsers.length > 0" class="space-y-2 pt-1">
    <span class="micro-label">CURRENTLY GRANTED PLEX ACCOUNTS ({{ linkedUsers.length }})</span>
    <div class="divide-y divide-border rounded-ui border border-border bg-bg">
      <div
        v-for="lu in linkedUsers"
        :key="lu.external_id"
        class="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2.5"
      >
        <div class="min-w-0">
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="text-xs font-semibold text-fg">{{ lu.username }}</span>
            <span
              v-for="r in lu.roles"
              :key="r"
              class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip bg-accent/15 text-accent"
            >
              {{ r }}
            </span>
          </div>
          <div class="text-[11px] text-muted font-mono">
            Plex: {{ lu.external_username || lu.external_id }}
            <template v-if="lu.email"> · {{ lu.email }}</template>
          </div>
        </div>
        <button
          type="button"
          class="btn btn-sm text-err hover:border-err/50 shrink-0"
          :disabled="busyRevokeId === lu.external_id"
          @click="emit('revoke', lu.external_id, lu.external_username || lu.username)"
        >
          <UserMinus class="h-3.5 w-3.5" />
          <span>Revoke</span>
        </button>
      </div>
    </div>
  </div>
</template>

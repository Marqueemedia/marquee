<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue';
import { CheckCircle2, Loader2, RefreshCw, ShieldCheck } from 'lucide-vue-next';
import type { MediaServerResponse } from '@/api/integrations';
import {
  grantExternalAuthUser,
  listJellyfinAuthUsers,
  testJellyfinAuth,
  type ExternalLinkedUserResponse,
  type ExternalServerUserResponse,
  type MarqueeUserOptionResponse,
  type TestJellyfinAuthResponse,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';
import ExternalAccessGrantsPanel from './ExternalAccessGrantsPanel.vue';
import type { AuthFormState } from './types';

const props = defineProps<{
  form: AuthFormState;
  roleOptions: string[];
  canEditSettings?: boolean;
  canManageUsers: boolean;
  jellyfinEmbyServers: MediaServerResponse[];
  initialServerId: string;
  busyRevokeId: string | null;
}>();

const canEdit = computed(() => props.canEditSettings ?? props.canManageUsers);

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
  revoke: [externalId: string, label: string];
}>();

const testing = ref(false);
const testResult = ref<TestJellyfinAuthResponse | null>(null);
const testError = ref('');

const selectedServerId = ref(props.initialServerId);
const serverUsers = ref<ExternalServerUserResponse[]>([]);
const linkedUsers = ref<ExternalLinkedUserResponse[]>([]);
const marqueeUsers = ref<MarqueeUserOptionResponse[]>([]);
const grantSelection = reactive<Record<string, string>>({});
const loadingUsers = ref(false);
const busyGrantId = ref<string | null>(null);

async function runTest(): Promise<void> {
  testing.value = true;
  testResult.value = null;
  testError.value = '';
  try {
    testResult.value = await testJellyfinAuth({
      server_url: props.form.jellyfin.server_url.trim(),
      allow_insecure_tls: props.form.jellyfin.allow_insecure_tls,
    });
  } catch (err) {
    testError.value =
      err instanceof ApiClientError ? err.message : 'Jellyfin / Emby connection test failed.';
  } finally {
    testing.value = false;
  }
}

async function loadUsers(): Promise<void> {
  if (!props.canManageUsers) return;
  loadingUsers.value = true;
  emit('error', '');
  try {
    const res = await listJellyfinAuthUsers({
      media_server_id: selectedServerId.value || null,
    });
    serverUsers.value = res.server_users;
    linkedUsers.value = res.linked_users;
    marqueeUsers.value = res.marquee_users;
    for (const u of res.server_users) {
      if (!grantSelection[u.external_id]) {
        grantSelection[u.external_id] = `create:${props.form.jellyfin.default_role || 'Viewer'}`;
      }
    }
  } catch (err) {
    emit(
      'error',
      err instanceof ApiClientError ? err.message : 'Failed to load Jellyfin / Emby server users.',
    );
  } finally {
    loadingUsers.value = false;
  }
}

defineExpose({ reloadUsers: loadUsers });

onMounted(() => {
  void loadUsers();
});

function onSelectServer(): void {
  const srv = props.jellyfinEmbyServers.find((s) => String(s.id) === selectedServerId.value);
  if (srv) {
    if (!props.form.jellyfin.server_url.trim()) {
      props.form.jellyfin.server_url = srv.base_url;
    }
    if (srv.server_type === 'emby' || srv.server_type === 'jellyfin') {
      props.form.jellyfin.server_type = srv.server_type;
    }
  }
  void loadUsers();
}

async function handleGrant(u: ExternalServerUserResponse): Promise<void> {
  const choice = grantSelection[u.external_id] || `create:${props.form.jellyfin.default_role}`;
  const isLink = choice.startsWith('link:');
  const target = choice.slice(choice.indexOf(':') + 1);
  busyGrantId.value = u.external_id;
  emit('error', '');
  emit('feedback', '');
  try {
    await grantExternalAuthUser('jellyfin', {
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
  <div class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-obi/60 p-3.5">
    <div class="space-y-0.5">
      <div class="text-sm font-semibold text-fg">Jellyfin / Emby Authentication</div>
      <p class="text-xs text-muted">
        Verify credentials directly against your Jellyfin or Emby server via AuthenticateByName.
      </p>
    </div>
    <label class="inline-flex items-center gap-2 text-xs font-medium text-fg cursor-pointer shrink-0">
      <input
        v-model="form.jellyfin.enabled"
        type="checkbox"
        :disabled="!canEdit"
        class="accent-[var(--accent)]"
      />
      <span>{{ form.jellyfin.enabled ? 'Enabled' : 'Disabled' }}</span>
    </label>
  </div>

  <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
    <label class="block space-y-1 sm:col-span-2">
      <span class="micro-label">Server URL</span>
      <div class="flex items-center gap-1.5">
        <input
          v-model="form.jellyfin.server_url"
          type="url"
          :disabled="!canEdit"
          class="field font-mono text-base sm:text-sm flex-1 min-w-0"
          placeholder="http://jellyfin:8096"
        />
        <button
          type="button"
          class="btn btn-sm shrink-0"
          :disabled="!canManageUsers || testing || !form.jellyfin.server_url.trim()"
          @click="runTest"
        >
          <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
          <ShieldCheck v-else class="h-3.5 w-3.5" />
          <span>Test</span>
        </button>
      </div>
    </label>
    <label class="block space-y-1">
      <span class="micro-label">Server Type</span>
      <select
        v-model="form.jellyfin.server_type"
        :disabled="!canEdit"
        class="field text-base sm:text-sm"
      >
        <option value="jellyfin">Jellyfin</option>
        <option value="emby">Emby</option>
      </select>
    </label>
  </div>

  <div v-if="testResult" class="rounded-ui border border-ok/40 bg-ok-soft p-3 text-xs text-ok flex items-center gap-2">
    <CheckCircle2 class="h-4 w-4 shrink-0" />
    <span>
      Connected to <strong>{{ testResult.server_name || 'Media Server' }}</strong>
      <span v-if="testResult.version" class="font-mono"> (v{{ testResult.version }})</span>
    </span>
  </div>
  <p v-if="testError" class="alert alert-err" role="alert">{{ testError }}</p>

  <label class="block space-y-1 max-w-xs">
    <span class="micro-label">Default Role (when granting new users)</span>
    <select
      v-model="form.jellyfin.default_role"
      :disabled="!canEdit"
      class="field text-base sm:text-sm"
    >
      <option v-for="r in roleOptions" :key="r" :value="r">{{ r }}</option>
    </select>
  </label>

  <div class="flex flex-wrap gap-4">
    <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
      <input
        v-model="form.jellyfin.auto_provision"
        type="checkbox"
        :disabled="!canEdit"
        class="accent-[var(--accent)]"
      />
      <span>Auto-provision all server users (unchecked = explicit grant required)</span>
    </label>
    <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
      <input
        v-model="form.jellyfin.allow_insecure_tls"
        type="checkbox"
        :disabled="!canEdit"
        class="accent-[var(--accent)]"
      />
      <span>Allow Insecure TLS</span>
    </label>
  </div>

  <div v-if="canManageUsers" class="space-y-3 rounded-ui border border-border bg-obi/60 p-3.5">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div>
        <div class="micro-label">JELLYFIN / EMBY SERVER USERS &amp; EXPLICIT ACCESS GRANTS</div>
        <p class="text-xs text-muted mt-0.5">
          Select a connected Jellyfin or Emby server to pull its user list, then explicitly grant Marquee access per user.
        </p>
      </div>
      <div class="flex flex-wrap items-center gap-2 min-w-0">
        <select
          v-if="jellyfinEmbyServers.length"
          v-model="selectedServerId" aria-label="Jellyfin or Emby server"
          class="field w-auto max-w-full min-w-0 text-base sm:text-xs"
          @change="onSelectServer"
        >
          <option value="">Select server…</option>
          <option v-for="s in jellyfinEmbyServers" :key="String(s.id)" :value="String(s.id)">
            {{ s.name }} ({{ s.server_type }})
          </option>
        </select>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="loadingUsers || !selectedServerId"
          @click="loadUsers"
        >
          <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loadingUsers }" />
          <span>Load Users</span>
        </button>
      </div>
    </div>

    <p v-if="!jellyfinEmbyServers.length" class="text-xs text-muted">
      Connect a Jellyfin or Emby server in <strong>Settings → Media Servers</strong> first to pull its user list.
    </p>

    <ExternalAccessGrantsPanel
      provider="jellyfin"
      :server-users="serverUsers"
      :linked-users="linkedUsers"
      :marquee-users="marqueeUsers"
      :grant-selection="grantSelection"
      :role-options="roleOptions"
      :busy-id="busyGrantId || busyRevokeId"
      granted-heading="Currently Granted Jellyfin / Emby Accounts"
      empty-granted-text="No Jellyfin or Emby accounts have been explicitly granted access yet."
      linked-prefix="Server User"
      @grant="handleGrant"
      @revoke="(extId, label) => emit('revoke', extId, label)"
    />
  </div>
</template>

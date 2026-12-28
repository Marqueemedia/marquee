<script setup lang="ts">
/**
 * Self-service Personal API Keys management card for `/account/profile`.
 * Owns create draft state (defaulting to least-privilege restricted scopes + optional expiration),
 * dismissible revealed key banner, and reuses `ApiKeyEditModal` for editing existing keys.
 */
import { computed, onBeforeUnmount, ref } from 'vue';
import { Check, Copy, KeyRound, Pencil, Plus, Trash2, X } from 'lucide-vue-next';
import ApiKeyEditModal from '@/components/settings/security/ApiKeyEditModal.vue';
import {
  createApiKey,
  type ApiKeyResponse,
  type CreatedApiKeyResponse,
} from '@/api/security';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { formatDateTime } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

defineProps<{
  apiKeys: ApiKeyResponse[];
  loading: boolean;
}>();

const emit = defineEmits<{
  created: [key: ApiKeyResponse];
  updated: [key: ApiKeyResponse];
  revoke: [key: ApiKeyResponse];
  error: [message: string];
}>();

const auth = useAuthStore();
const availableScopes = computed(() => [...(auth.principal?.permissions ?? [])].sort());

const newKeyName = ref('');
const keyScopeMode = ref<'restricted' | 'full'>(
  availableScopes.value.length > 0 ? 'restricted' : 'full',
);
const selectedScopes = ref<string[]>([]);
const expiresPreset = ref<'never' | '30d' | '90d' | '365d'>('never');
const creatingKey = ref(false);
const createdKey = ref<CreatedApiKeyResponse | null>(null);
const copiedRawKey = ref(false);
const editKey = ref<ApiKeyResponse | null>(null);
let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

onBeforeUnmount(() => {
  if (copyResetTimer !== null) {
    clearTimeout(copyResetTimer);
    copyResetTimer = null;
  }
  createdKey.value = null;
});

function formatDate(iso: string | null | undefined): string {
  if (!iso) return 'Never';
  return formatDateTime(iso);
}

function isExpired(iso: string | null | undefined): boolean {
  if (!iso) return false;
  return new Date(iso).getTime() <= Date.now();
}

function computePresetExpiry(preset: 'never' | '30d' | '90d' | '365d'): string | null {
  if (preset === 'never') return null;
  const days = preset === '30d' ? 30 : preset === '90d' ? 90 : 365;
  return new Date(Date.now() + days * 24 * 60 * 60 * 1000).toISOString();
}

function toggleScope(scope: string): void {
  const idx = selectedScopes.value.indexOf(scope);
  if (idx >= 0) selectedScopes.value.splice(idx, 1);
  else selectedScopes.value.push(scope);
}

async function handleCreateKey(): Promise<void> {
  if (creatingKey.value) return;
  const name = newKeyName.value.trim();
  if (!name) return;
  if (keyScopeMode.value === 'restricted' && selectedScopes.value.length === 0) {
    emit('error', 'Select at least one permission scope for a restricted API key.');
    return;
  }
  creatingKey.value = true;
  emit('error', '');
  try {
    const created = await createApiKey({
      name,
      scopes: keyScopeMode.value === 'restricted' ? [...selectedScopes.value] : null,
      expires_at: computePresetExpiry(expiresPreset.value),
    });
    createdKey.value = created;
    copiedRawKey.value = false;
    newKeyName.value = '';
    keyScopeMode.value = availableScopes.value.length > 0 ? 'restricted' : 'full';
    selectedScopes.value = [];
    expiresPreset.value = 'never';
    emit('created', created.key);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to create API key.');
  } finally {
    creatingKey.value = false;
  }
}

function handleRevoke(k: ApiKeyResponse): void {
  if (createdKey.value && String(createdKey.value.key.id) === String(k.id)) {
    createdKey.value = null;
  }
  emit('revoke', k);
}

function handleUpdated(updated: ApiKeyResponse): void {
  emit('updated', updated);
  editKey.value = null;
}

async function copyRawKey(): Promise<void> {
  if (!createdKey.value?.raw_key) return;
  const ok = await copyToClipboard(createdKey.value.raw_key);
  if (ok) {
    copiedRawKey.value = true;
    if (copyResetTimer !== null) clearTimeout(copyResetTimer);
    copyResetTimer = setTimeout(() => {
      copyResetTimer = null;
      copiedRawKey.value = false;
    }, 2000);
  }
}
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <div class="flex items-center gap-2 border-b border-border bg-obi px-4 py-3">
      <KeyRound class="h-4 w-4 text-muted" />
      <h2 class="text-xs font-semibold uppercase tracking-wider text-fg font-mono">
        Personal API Keys
      </h2>
    </div>

    <div class="p-4 space-y-4">
      <form class="space-y-3" @submit.prevent="handleCreateKey">
        <div class="flex flex-col gap-2 sm:flex-row">
          <input
            v-model="newKeyName"
            type="text"
            aria-label="New API key label"
            placeholder="New API key label (e.g. Recyclarr, Seerr)"
            maxlength="128"
            class="h-10 sm:h-9 min-w-0 max-w-full flex-1 border border-border bg-bg px-3 text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent focus-visible:outline-offset-1"
          />
          <select
            v-model="expiresPreset"
            aria-label="API key expiration"
            class="h-10 sm:h-9 min-w-0 max-w-full border border-border bg-bg px-2.5 text-base sm:text-xs font-mono text-fg rounded-ui"
          >
            <option value="never">No expiry</option>
            <option value="30d">Expires in 30d</option>
            <option value="90d">Expires in 90d</option>
            <option value="365d">Expires in 1y</option>
          </select>
          <button
            type="submit"
            :disabled="creatingKey || !newKeyName.trim()"
            class="inline-flex h-10 sm:h-9 items-center justify-center gap-1.5 bg-accent px-3.5 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50"
          >
            <Plus class="h-3.5 w-3.5" />
            Create Key
          </button>
        </div>

        <div class="flex flex-wrap items-center gap-4 text-xs">
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input v-model="keyScopeMode" type="radio" value="restricted" class="accent-[var(--accent)]" />
            <span>Restricted Scopes (Recommended)</span>
          </label>
          <label class="inline-flex items-center gap-1.5 cursor-pointer">
            <input v-model="keyScopeMode" type="radio" value="full" class="accent-[var(--accent)]" />
            <span>Full Account Access</span>
          </label>
        </div>

        <div
          v-if="keyScopeMode === 'restricted' && availableScopes.length > 0"
          class="border border-border bg-bg rounded-ui p-3 space-y-2"
        >
          <div class="micro-label text-[10px]">ALLOWED PERMISSIONS</div>
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
            <label
              v-for="scope in availableScopes"
              :key="scope"
              class="inline-flex items-center gap-2 text-xs font-mono text-fg cursor-pointer"
            >
              <input
                type="checkbox"
                class="accent-[var(--accent)]"
                :checked="selectedScopes.includes(scope)"
                @change="toggleScope(scope)"
              />
              <span>{{ scope }}</span>
            </label>
          </div>
        </div>
      </form>

      <div
        v-if="createdKey"
        class="border border-ok/50 bg-ok-soft p-3 space-y-2 rounded-ui"
        role="status"
      >
        <div class="flex items-center justify-between gap-2">
          <div class="text-xs font-semibold text-ok">
            API key "{{ createdKey.key.name }}" created — copy it now, it will not be shown again:
          </div>
          <button
            type="button"
            class="btn btn-sm shrink-0"
            aria-label="Dismiss revealed API key"
            @click="createdKey = null"
          >
            <X class="h-3.5 w-3.5" />
            <span>Dismiss</span>
          </button>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <code
            class="flex-1 min-w-0 break-all border border-border bg-bg px-2.5 py-1.5 font-mono text-xs text-fg rounded-ui"
          >
            {{ createdKey.raw_key }}
          </code>
          <button
            type="button"
            class="inline-flex h-9 items-center gap-1.5 border border-border bg-card px-3 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer"
            @click="copyRawKey"
          >
            <Check v-if="copiedRawKey" class="h-3.5 w-3.5 text-ok" />
            <Copy v-else class="h-3.5 w-3.5 text-muted" />
            {{ copiedRawKey ? 'Copied' : 'Copy' }}
          </button>
        </div>
      </div>

      <div v-if="loading" class="text-xs text-muted">Loading API keys...</div>
      <div v-else-if="apiKeys.length === 0" class="text-xs text-muted">
        No API keys created yet.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui">
        <div
          v-for="k in apiKeys"
          :key="String(k.id)"
          class="flex flex-wrap items-center justify-between gap-3 px-3.5 py-2.5"
        >
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <span class="truncate text-xs font-semibold text-fg">{{ k.name }}</span>
              <code class="border border-border bg-chip px-1.5 py-0.5 font-mono text-[10px] text-muted rounded-ui">
                {{ k.key_prefix }}…
              </code>
              <span
                v-if="isExpired(k.expires_at)"
                class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-err-soft text-err rounded-chip"
              >
                Expired
              </span>
              <span
                v-if="!k.scopes || k.scopes.length === 0"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip"
              >
                Full Access
              </span>
              <span
                v-for="sc in k.scopes ?? []"
                :key="sc"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-accent/40 bg-bg text-fg rounded-chip"
              >
                {{ sc }}
              </span>
            </div>
            <div class="font-mono text-[11px] text-muted tabular-nums">
              Created {{ formatDate(k.created_at) }} · Last used {{ formatDate(k.last_used_at) }}
              <template v-if="k.expires_at"> · Expires {{ formatDate(k.expires_at) }}</template>
            </div>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <button
              v-if="!isExpired(k.expires_at)"
              type="button"
              class="inline-flex h-10 sm:h-8 items-center gap-1 border border-border bg-bg px-2.5 text-xs text-fg hover:border-border-strong rounded-ui cursor-pointer"
              :aria-label="`Edit API key ${k.name}`"
              @click="editKey = k"
            >
              <Pencil class="h-3.5 w-3.5" />
              Edit
            </button>
            <button
              type="button"
              class="inline-flex h-10 sm:h-8 items-center gap-1 border border-border bg-bg px-2.5 text-xs text-err hover:border-err/50 rounded-ui cursor-pointer"
              @click="handleRevoke(k)"
            >
              <Trash2 class="h-3.5 w-3.5" />
              Revoke
            </button>
          </div>
        </div>
      </div>
    </div>

    <ApiKeyEditModal
      :api-key="editKey"
      :available-scopes="availableScopes"
      @close="editKey = null"
      @saved="handleUpdated"
    />
  </section>
</template>

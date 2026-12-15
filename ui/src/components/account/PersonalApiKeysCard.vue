<script setup lang="ts">
import { onBeforeUnmount, ref } from 'vue';
import { Check, Copy, KeyRound, Plus, Trash2 } from 'lucide-vue-next';
import {
  createApiKey,
  type ApiKeyResponse,
  type CreatedApiKeyResponse,
} from '@/api/security';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { formatDateTime } from '@/lib/format';

defineProps<{
  apiKeys: ApiKeyResponse[];
  loading: boolean;
}>();

const emit = defineEmits<{
  created: [key: ApiKeyResponse];
  revoke: [key: ApiKeyResponse];
  error: [message: string];
}>();

const newKeyName = ref('');
const creatingKey = ref(false);
const createdKey = ref<CreatedApiKeyResponse | null>(null);
const copiedRawKey = ref(false);
let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

onBeforeUnmount(() => {
  if (copyResetTimer) {
    clearTimeout(copyResetTimer);
    copyResetTimer = null;
  }
});

function formatDate(iso: string | null | undefined): string {
  if (!iso) return 'Never';
  return formatDateTime(iso);
}

async function handleCreateKey(): Promise<void> {
  const name = newKeyName.value.trim();
  if (!name) return;
  creatingKey.value = true;
  emit('error', '');
  try {
    const created = await createApiKey({ name });
    createdKey.value = created;
    copiedRawKey.value = false;
    newKeyName.value = '';
    emit('created', created.key);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to create API key.');
  } finally {
    creatingKey.value = false;
  }
}

async function copyRawKey(): Promise<void> {
  if (!createdKey.value?.raw_key) return;
  const ok = await copyToClipboard(createdKey.value.raw_key);
  if (ok) {
    copiedRawKey.value = true;
    if (copyResetTimer) clearTimeout(copyResetTimer);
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
      <form class="flex flex-col gap-2 sm:flex-row" @submit.prevent="handleCreateKey">
        <input
          v-model="newKeyName"
          type="text"
          aria-label="New API key label"
          placeholder="New API key label (e.g. Recyclarr, Seerr)"
          maxlength="128"
          class="h-10 sm:h-9 flex-1 border border-border bg-bg px-3 text-base sm:text-sm text-fg rounded-ui focus:border-border-strong focus:outline-none"
        />
        <button
          type="submit"
          :disabled="creatingKey || !newKeyName.trim()"
          class="inline-flex h-10 sm:h-9 items-center justify-center gap-1.5 bg-accent px-3.5 text-xs font-semibold text-accent-fg rounded-ui cursor-pointer disabled:opacity-50"
        >
          <Plus class="h-3.5 w-3.5" />
          Create Key
        </button>
      </form>

      <div
        v-if="createdKey"
        class="border border-ok/50 bg-ok-soft p-3 space-y-2 rounded-ui"
      >
        <div class="text-xs font-semibold text-ok">
          API key "{{ createdKey.key.name }}" created — copy it now, it will not be shown again:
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
          <div class="min-w-0 space-y-0.5">
            <div class="flex items-center gap-2">
              <span class="truncate text-xs font-semibold text-fg">{{ k.name }}</span>
              <code class="border border-border bg-chip px-1.5 py-0.5 font-mono text-[10px] text-muted rounded-ui">
                {{ k.key_prefix }}…
              </code>
            </div>
            <div class="font-mono text-[11px] text-muted tabular-nums">
              Created {{ formatDate(k.created_at) }} · Last used {{ formatDate(k.last_used_at) }}
            </div>
          </div>
          <button
            type="button"
            class="inline-flex h-10 sm:h-8 items-center gap-1 border border-border bg-bg px-2.5 text-xs text-err hover:border-err/50 rounded-ui cursor-pointer"
            @click="emit('revoke', k)"
          >
            <Trash2 class="h-3.5 w-3.5" />
            Revoke
          </button>
        </div>
      </div>
    </div>
  </section>
</template>

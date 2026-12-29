<script setup lang="ts">
/**
 * API Keys tab panel for `/settings/integrations?tab=keys`.
 *
 * Owns least-privilege scope presets, key creation form, dismissible one-time revealed key banner
 * (with timer cleanup), key list rows, and pointer to `*arr v3` / native API endpoints.
 */
import { computed, onBeforeUnmount, ref } from 'vue';
import { Check, Copy, KeyRound, Link2, Pencil, Plus, Trash2, X } from 'lucide-vue-next';
import { createApiKey, type ApiKeyResponse } from '@/api/security';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { formatDateTime, formatRelative } from '@/lib/format';

const API_KEY_PRESETS = [
  {
    id: 'seerr',
    label: 'Seerr / Jellyseerr',
    defaultName: 'Seerr',
    scopes: ['library.view', 'library.manage', 'queue.view', 'queue.manage'],
    note: 'Add/monitor media requests, manage request tags, trigger searches, and track download queue progress. Add library.delete only if you want Seerr admins to delete media from Marquee.',
  },
  {
    id: 'bazarr',
    label: 'Bazarr',
    defaultName: 'Bazarr',
    scopes: ['library.view', 'library.manage', 'queue.view'],
    note: 'Sync movies, series, episodes, and media files, read import history, and trigger post-subtitle rescans.',
  },
  {
    id: 'recyclarr',
    label: 'Recyclarr / Profilarr',
    defaultName: 'Recyclarr',
    scopes: ['library.view', 'system.settings'],
    note: 'Sync custom formats, quality profiles, quality definitions, delay/release profiles, naming, and media management settings.',
  },
  {
    id: 'homepage',
    label: 'Homepage / Homarr',
    defaultName: 'Homepage Widget',
    scopes: ['library.view', 'queue.view', 'calendar.view'],
    note: 'Read-only library counts, wanted/missing totals, download queue, and upcoming calendar widgets.',
  },
  {
    id: 'maintainerr',
    label: 'Maintainerr',
    defaultName: 'Maintainerr',
    scopes: ['library.view', 'library.manage', 'library.delete', 'queue.view'],
    note: 'Audit library/history, unmonitor items, manage tags & import exclusions, and delete expired media files.',
  },
  {
    id: 'huntarr',
    label: 'Huntarr / Cleanuparr',
    defaultName: 'Huntarr',
    scopes: ['library.view', 'queue.view', 'queue.manage'],
    note: 'Read wanted/missing/cutoff items, inspect queue & blocklist, trigger searches, and clear stalled downloads.',
  },
  {
    id: 'companion',
    label: 'nzb360 / LunaSea',
    defaultName: 'Mobile Companion',
    scopes: [
      'library.view',
      'library.manage',
      'library.delete',
      'calendar.view',
      'queue.view',
      'queue.manage',
    ],
    note: 'Full library, calendar, search, and queue control without system settings, user management, or audit log access.',
  },
];

const props = defineProps<{
  apiKeys: ApiKeyResponse[];
  loading: boolean;
  availableScopes: string[];
  canViewSettings: boolean;
  revealedKey: string | null;
}>();

const emit = defineEmits<{
  created: [key: ApiKeyResponse, rawKey: string];
  dismissRevealed: [];
  edit: [key: ApiKeyResponse];
  revoke: [key: ApiKeyResponse];
  openIntegrations: [];
  error: [message: string];
}>();

const newKeyName = ref('');
const keyScopeMode = ref<'full' | 'restricted'>('restricted');
const selectedScopes = ref<string[]>([]);
const keyExpiresPreset = ref<'never' | '30d' | '90d' | '365d'>('never');
const activePresetId = ref<string | null>(null);
const creatingKey = ref(false);
const copiedKey = ref(false);
let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

const activePreset = computed(
  () => API_KEY_PRESETS.find((p) => p.id === activePresetId.value) ?? null,
);

onBeforeUnmount(() => {
  if (copyResetTimer !== null) {
    clearTimeout(copyResetTimer);
    copyResetTimer = null;
  }
  emit('dismissRevealed');
});

function isKeyExpired(iso: string | null | undefined): boolean {
  if (!iso) return false;
  return new Date(iso).getTime() <= Date.now();
}

function computeExpiryFromPreset(preset: 'never' | '30d' | '90d' | '365d'): string | null {
  if (preset === 'never') return null;
  const days = preset === '30d' ? 30 : preset === '90d' ? 90 : 365;
  return new Date(Date.now() + days * 24 * 60 * 60 * 1000).toISOString();
}

function toggleScope(scope: string): void {
  activePresetId.value = null;
  const idx = selectedScopes.value.indexOf(scope);
  if (idx >= 0) selectedScopes.value.splice(idx, 1);
  else selectedScopes.value.push(scope);
}

function applyPreset(presetId: string): void {
  const preset = API_KEY_PRESETS.find((p) => p.id === presetId);
  if (!preset) return;
  const trimmed = newKeyName.value.trim();
  const isPreviousPresetDefault = API_KEY_PRESETS.some((p) => p.defaultName === trimmed);
  keyScopeMode.value = 'restricted';
  selectedScopes.value = preset.scopes.filter((s) => props.availableScopes.includes(s));
  activePresetId.value = preset.id;
  if (!trimmed || isPreviousPresetDefault) {
    newKeyName.value = preset.defaultName;
  }
}

async function handleCreateKey(): Promise<void> {
  if (creatingKey.value || !newKeyName.value.trim()) return;
  if (keyScopeMode.value === 'restricted' && selectedScopes.value.length === 0) {
    emit('error', 'Select at least one permission scope for a restricted API key.');
    return;
  }
  creatingKey.value = true;
  emit('error', '');
  try {
    const res = await createApiKey({
      name: newKeyName.value.trim(),
      scopes: keyScopeMode.value === 'restricted' ? [...selectedScopes.value] : null,
      expires_at: computeExpiryFromPreset(keyExpiresPreset.value),
    });
    copiedKey.value = false;
    newKeyName.value = '';
    keyScopeMode.value = 'restricted';
    selectedScopes.value = [];
    keyExpiresPreset.value = 'never';
    activePresetId.value = null;
    emit('created', res.key, res.raw_key);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to create API key.');
  } finally {
    creatingKey.value = false;
  }
}

async function copyRevealed(): Promise<void> {
  if (!props.revealedKey) return;
  const ok = await copyToClipboard(props.revealedKey);
  if (ok) {
    copiedKey.value = true;
    if (copyResetTimer !== null) clearTimeout(copyResetTimer);
    copyResetTimer = setTimeout(() => {
      copyResetTimer = null;
      copiedKey.value = false;
    }, 2000);
  } else {
    emit('error', 'Unable to copy automatically — please select and copy the key manually.');
  }
}
</script>

<template>
  <section class="space-y-4">
    <div
      v-if="revealedKey"
      class="border border-ok/40 bg-ok-soft text-ok p-4 rounded-ui space-y-2"
      role="status"
    >
      <div class="flex items-center justify-between gap-2">
        <div class="text-xs font-semibold">API Key Created — Copy now (shown once only)</div>
        <button
          type="button"
          class="btn btn-sm"
          aria-label="Dismiss revealed API key"
          @click="emit('dismissRevealed')"
        >
          <X class="h-3.5 w-3.5" />
          <span>Dismiss</span>
        </button>
      </div>
      <div class="flex flex-col sm:flex-row sm:items-center gap-2">
        <code class="font-mono text-xs bg-bg text-fg px-2.5 py-1.5 border border-border rounded-ui break-all flex-1">
          {{ revealedKey }}
        </code>
        <button type="button" class="btn btn-sm shrink-0" @click="copyRevealed">
          <Check v-if="copiedKey" class="h-3.5 w-3.5 text-ok" />
          <Copy v-else class="h-3.5 w-3.5" />
          <span>{{ copiedKey ? 'Copied' : 'Copy' }}</span>
        </button>
      </div>
    </div>

    <form class="border border-border bg-card rounded-ui p-4 space-y-3" @submit.prevent="handleCreateKey">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span class="micro-label">NEW API KEY</span>
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="font-mono text-[10px] text-muted uppercase">Presets:</span>
          <button
            v-for="preset in API_KEY_PRESETS"
            :key="preset.id"
            type="button"
            class="px-2 py-0.5 text-[11px] font-mono border rounded-chip cursor-pointer transition-colors"
            :class="
              activePresetId === preset.id && keyScopeMode === 'restricted'
                ? 'border-accent bg-obi text-fg font-semibold'
                : 'border-border bg-bg hover:border-accent text-muted hover:text-fg'
            "
            @click="applyPreset(preset.id)"
          >
            {{ preset.label }}
          </button>
        </div>
      </div>

      <div class="flex flex-col sm:flex-row gap-2">
        <input
          v-model="newKeyName"
          type="text"
          aria-label="New API key name"
          class="field text-base sm:text-sm flex-1"
          placeholder="Key name (e.g. Jellyseerr, Homepage)"
          required
        />
        <select
          v-model="keyExpiresPreset"
          aria-label="API key expiration"
          class="field w-auto text-base sm:text-xs font-mono"
        >
          <option value="never">No expiry</option>
          <option value="30d">Expires in 30d</option>
          <option value="90d">Expires in 90d</option>
          <option value="365d">Expires in 1y</option>
        </select>
        <button type="submit" class="btn btn-primary shrink-0" :disabled="creatingKey">
          <Plus class="h-3.5 w-3.5" />
          <span>Generate API Key</span>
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

      <div v-if="keyScopeMode === 'restricted'" class="border border-border bg-bg rounded-ui p-3 space-y-2">
        <div class="micro-label text-[10px]">ALLOWED PERMISSIONS</div>
        <p v-if="activePreset" class="text-xs text-muted">
          <strong class="text-fg">{{ activePreset.label }}:</strong> {{ activePreset.note }}
        </p>
        <div class="grid grid-cols-2 sm:grid-cols-3 gap-2">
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

    <div class="divide-y divide-border border border-border rounded-ui bg-card">
      <div v-if="!loading && apiKeys.length === 0" class="py-10 text-center text-xs font-mono text-muted">
        No API keys created yet.
      </div>
      <div
        v-for="k in apiKeys"
        :key="String(k.id)"
        class="p-3.5 flex items-center justify-between gap-2 min-w-0"
      >
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <KeyRound class="h-3.5 w-3.5 text-accent shrink-0" />
            <span class="text-sm font-semibold text-fg truncate">{{ k.name }}</span>
            <span class="font-mono text-xs text-muted">{{ k.key_prefix }}…</span>
            <span
              v-if="isKeyExpired(k.expires_at)"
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
          <div class="font-mono text-[11px] text-muted">
            Created {{ formatDateTime(k.created_at) }}
            <template v-if="k.last_used_at"> · Last used {{ formatRelative(k.last_used_at) }}</template>
            <template v-if="k.expires_at"> · Expires {{ formatDateTime(k.expires_at) }}</template>
          </div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            v-if="!isKeyExpired(k.expires_at)"
            type="button"
            class="btn btn-sm"
            :aria-label="`Edit API key ${k.name}`"
            title="Edit API key"
            @click="emit('edit', k)"
          >
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            class="btn btn-sm text-err"
            :aria-label="`Revoke API key ${k.name}`"
            title="Revoke API key"
            @click="emit('revoke', k)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <div
      v-if="canViewSettings"
      class="flex flex-wrap items-center justify-between gap-3 border border-border bg-card rounded-ui px-4 py-3 text-xs"
    >
      <div class="flex items-center gap-2 min-w-0 text-muted">
        <Link2 class="h-3.5 w-3.5 text-accent shrink-0" />
        <span>
          Need Radarr/Sonarr v3 shims, per-library endpoints, or Native API v1 URLs?
        </span>
      </div>
      <button
        type="button"
        class="btn btn-sm shrink-0"
        @click="emit('openIntegrations')"
      >
        <span>View *arr &amp; API Endpoints →</span>
      </button>
    </div>
  </section>
</template>

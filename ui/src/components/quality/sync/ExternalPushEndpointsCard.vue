<script setup lang="ts">
/**
 * Radarr/Sonarr compatibility endpoint and scoped API key helper card for Recyclarr/Profilarr.
 */
import { Check, ChevronDown, ChevronUp, Copy, Key, Loader2, X } from 'lucide-vue-next';
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { RouterLink } from 'vue-router';
import { createApiKey } from '@/api/security';
import { useConnectionOrigin } from '@/composables/useConnectionOrigin';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';

const emit = defineEmits<{
  notify: [message: string];
  error: [message: string];
}>();

const expanded = ref(false);
const {
  originMode,
  isLocalFallback,
  hasDistinctOrigins,
  activeOrigin: origin,
  loadPublicUrl,
} = useConnectionOrigin({ defaultMode: 'local' });

const radarrUrl = computed(() => `${origin.value}/radarr`);
const sonarrUrl = computed(() => `${origin.value}/sonarr`);
const copiedKey = ref<string | null>(null);
let copiedTimer: ReturnType<typeof setTimeout> | null = null;

onBeforeUnmount(() => {
  if (copiedTimer !== null) {
    clearTimeout(copiedTimer);
    copiedTimer = null;
  }
});

const quickKeyName = ref('Profilarr');
const generatingKey = ref(false);
const generatedRawKey = ref<string | null>(null);
const generatedKeyName = ref('');

async function copyUrl(key: string, value: string): Promise<void> {
  const ok = await copyToClipboard(value);
  if (ok) {
    copiedKey.value = key;
    if (copiedTimer !== null) clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => {
      if (copiedKey.value === key) copiedKey.value = null;
      copiedTimer = null;
    }, 1800);
  } else {
    emit('error', 'Unable to copy automatically — please select and copy manually.');
  }
}

async function generateScopedApiKey(): Promise<void> {
  const name = quickKeyName.value.trim() || 'Profilarr';
  generatingKey.value = true;
  try {
    const res = await createApiKey({
      name,
      scopes: ['library.view', 'system.settings'],
    });
    generatedRawKey.value = res.raw_key;
    generatedKeyName.value = res.key.name;
    emit('notify', `Created scoped API key "${res.key.name}". Copy it now — it won't be shown again.`);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to create API key.');
  } finally {
    generatingKey.value = false;
  }
}

onMounted(() => {
  void loadPublicUrl();
});
</script>

<template>
  <div class="plate border-border">
    <div class="plate-header flex-wrap gap-2">
      <button
        type="button"
        class="flex items-center gap-2 text-left cursor-pointer min-w-0"
        :aria-expanded="expanded"
        @click="expanded = !expanded"
      >
        <ChevronUp v-if="expanded" class="h-3.5 w-3.5 text-muted shrink-0" />
        <ChevronDown v-else class="h-3.5 w-3.5 text-muted shrink-0" />
        <span class="micro-label">EXTERNAL PROFILARR / RECYCLARR PUSH ENDPOINTS</span>
        <span class="chip text-accent text-[10px]">OPTIONAL</span>
      </button>

      <div class="flex items-center gap-2 ml-auto">
        <div
          v-if="expanded && hasDistinctOrigins"
          class="inline-flex border border-border rounded-ui overflow-hidden bg-bg"
          role="group"
          aria-label="Endpoint base origin"
        >
          <button
            type="button"
            class="px-2 py-0.5 text-[11px] font-mono cursor-pointer transition-colors"
            :class="originMode === 'local' ? 'bg-obi text-fg font-semibold' : 'text-muted hover:text-fg'"
            @click="originMode = 'local'"
          >
            Local / LAN
          </button>
          <button
            type="button"
            class="px-2 py-0.5 text-[11px] font-mono cursor-pointer transition-colors"
            :class="originMode === 'public' ? 'bg-obi text-fg font-semibold' : 'text-muted hover:text-fg'"
            @click="originMode = 'public'"
          >
            Public URL
          </button>
        </div>
        <RouterLink to="/settings/integrations?tab=arr" class="font-mono text-[11px] text-accent hover:underline">
          All Connection URLs →
        </RouterLink>
      </div>
    </div>

    <div v-if="expanded" class="plate-body space-y-4 text-xs">
      <p
        v-if="hasDistinctOrigins && originMode === 'local' && isLocalFallback"
        class="font-mono text-[11px] text-muted"
      >
        Showing Docker service address (<code class="text-fg">http://marquee:9898</code>). Replace with your server's LAN IP and port if connecting from another host.
      </p>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div class="space-y-1.5 rounded-ui border border-border bg-bg p-3">
          <div class="flex items-center justify-between gap-2">
            <span class="font-semibold text-fg">Movies (Radarr v3)</span>
            <span class="chip text-[10px]">RADARR V3</span>
          </div>
          <div class="flex items-center gap-1.5">
            <input :value="radarrUrl" aria-label="Radarr compatibility endpoint URL" readonly class="field flex-1 font-mono text-base sm:text-xs" />
            <button
              type="button"
              class="btn btn-sm shrink-0"
              aria-label="Copy Radarr v3 endpoint URL"
              title="Copy Radarr v3 URL"
              @click="copyUrl('radarr', radarrUrl)"
            >
              <Check v-if="copiedKey === 'radarr'" class="h-3.5 w-3.5 text-ok" />
              <Copy v-else class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        <div class="space-y-1.5 rounded-ui border border-border bg-bg p-3">
          <div class="flex items-center justify-between gap-2">
            <span class="font-semibold text-fg">TV &amp; Anime (Sonarr v3)</span>
            <span class="chip text-[10px]">SONARR V3</span>
          </div>
          <div class="flex items-center gap-1.5">
            <input :value="sonarrUrl" aria-label="Sonarr compatibility endpoint URL" readonly class="field flex-1 font-mono text-base sm:text-xs" />
            <button
              type="button"
              class="btn btn-sm shrink-0"
              aria-label="Copy Sonarr v3 endpoint URL"
              title="Copy Sonarr v3 URL"
              @click="copyUrl('sonarr', sonarrUrl)"
            >
              <Check v-if="copiedKey === 'sonarr'" class="h-3.5 w-3.5 text-ok" />
              <Copy v-else class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>

      <!-- Inline Scoped API Key Generator -->
      <div class="rounded-ui border border-border bg-obi/40 p-3 space-y-2.5">
        <div class="flex flex-col sm:flex-row sm:items-end gap-2">
          <label class="block flex-1 space-y-1">
            <span class="micro-label">
              Quick-Create Scoped API Key (scopes: <code class="font-mono">library.view</code>, <code class="font-mono">system.settings</code>)
            </span>
            <input
              v-model="quickKeyName"
              type="text"
              placeholder="Profilarr"
              class="field text-base sm:text-xs"
              @keydown.enter.prevent="generateScopedApiKey"
            />
          </label>
          <button
            type="button"
            class="btn btn-sm btn-primary shrink-0"
            :disabled="generatingKey"
            @click="generateScopedApiKey"
          >
            <Loader2 v-if="generatingKey" class="h-3.5 w-3.5 animate-spin" />
            <Key v-else class="h-3.5 w-3.5" />
            <span>Generate API Key</span>
          </button>
        </div>

        <div
          v-if="generatedRawKey"
          role="status"
          class="rounded-ui border border-ok/50 bg-ok-soft p-3 space-y-2"
        >
          <div class="flex items-start justify-between gap-2">
            <div>
              <div class="font-semibold text-ok">API key "{{ generatedKeyName }}" created</div>
              <div class="text-[11px] text-muted">Copy this key now — it is shown only once.</div>
            </div>
            <button type="button" class="btn btn-sm" aria-label="Dismiss key" @click="generatedRawKey = null">
              <X class="h-3.5 w-3.5" />
            </button>
          </div>
          <div class="flex items-center gap-1.5">
            <code class="flex-1 min-w-0 break-all rounded-ui border border-border bg-bg px-2.5 py-1.5 font-mono text-xs select-all">
              {{ generatedRawKey }}
            </code>
            <button type="button" class="btn btn-sm shrink-0" @click="copyUrl('api-key', generatedRawKey)">
              <Check v-if="copiedKey === 'api-key'" class="h-3.5 w-3.5 text-ok" />
              <Copy v-else class="h-3.5 w-3.5" />
              <span>{{ copiedKey === 'api-key' ? 'Copied' : 'Copy' }}</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

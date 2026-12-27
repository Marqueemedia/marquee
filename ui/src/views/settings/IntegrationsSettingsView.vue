<script setup lang="ts">
/**
 * API & External Apps settings view (`/settings/integrations`).
 *
 * Pairs scoped API keys (with integration presets) right next to the `*arr v3` compatibility
 * shims and native OpenAPI v1 / Homepage widget endpoints they authenticate.
 * Cross-Seed webhook configuration lives under Download Clients → Download Handling.
 * Route requires `system.settings`.
 */
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { Check, CheckCircle2, Copy, ExternalLink, KeyRound, Link2 } from 'lucide-vue-next';
import { RouterLink } from 'vue-router';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import ApiKeyEditModal from '@/components/settings/security/ApiKeyEditModal.vue';
import SecurityApiKeysTab from '@/components/settings/security/SecurityApiKeysTab.vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import { getGeneralSettings } from '@/api/settings';
import { useApiKeysTab } from '@/composables/useApiKeysTab';
import { useConnectionOrigin } from '@/composables/useConnectionOrigin';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';

const INTEGRATIONS_TAB_IDS = ['keys', 'arr', 'native_api'] as const;
type TabId = (typeof INTEGRATIONS_TAB_IDS)[number];

const activeTab = useSettingsTab<TabId>(() => INTEGRATIONS_TAB_IDS, 'keys');
const loading = ref(true);
const loadError = ref('');
const copiedKey = ref<string | null>(null);

const publicUrl = ref('');
const libraries = ref<LibraryResponse[]>([]);

const {
  apiKeys,
  loading: keysLoading,
  error: keysError,
  feedback: keysFeedback,
  revealedKey,
  editingKey,
  revokeTarget,
  revoking,
  revokeError,
  canViewSettings,
  availableScopes,
  clearRevealedKey,
  requestRevoke,
  closeRevokeModal,
  onKeyCreated,
  onKeyUpdated,
  confirmRevoke,
} = useApiKeysTab();

const {
  originMode,
  isLocalFallback,
  hasDistinctOrigins,
  activeOrigin: origin,
} = useConnectionOrigin({ externalPublicUrl: publicUrl });

const tabs = computed(() => [
  { id: 'keys', label: 'API Keys', count: apiKeys.value.length },
  { id: 'arr', label: '*arr v3 Shims', count: libraries.value.length + 3 },
  { id: 'native_api', label: 'Native API & Homepage' },
]);

const activeError = computed(() => (activeTab.value === 'keys' ? keysError.value : loadError.value));

const coreArrEndpoints = computed(() => [
  {
    id: 'radarr',
    label: 'Radarr v3 Shim (Movies)',
    baseUrl: `${origin.value}/radarr`,
    apiUrl: `${origin.value}/radarr/api/v3`,
    note: 'Use for Seerr / Jellyseerr (set Base URL to /radarr — omit /api/v3), Bazarr (movies), Recyclarr / Profilarr, and Radarr widgets.',
  },
  {
    id: 'sonarr',
    label: 'Sonarr v3 Shim (Series & Anime)',
    baseUrl: `${origin.value}/sonarr`,
    apiUrl: `${origin.value}/sonarr/api/v3`,
    note: 'Use for Seerr / Jellyseerr (set Base URL to /sonarr — omit /api/v3), Bazarr (TV), Recyclarr / Profilarr, and Sonarr widgets.',
  },
  {
    id: 'unified',
    label: 'Unified *arr v3 Shim (All Media)',
    baseUrl: origin.value,
    apiUrl: `${origin.value}/api/v3`,
    note: 'Exposes all movie, series, and anime libraries under one v3 compatibility root.',
  },
]);

const homepageYaml = computed(
  () => `- Marquee:
    icon: marquee.png
    href: ${origin.value}
    description: Unified media manager
    widget:
      type: radarr
      url: ${origin.value}/radarr
      key: YOUR_SCOPED_API_KEY`,
);

let copyTimer: ReturnType<typeof setTimeout> | null = null;

async function copyText(key: string, text: string): Promise<void> {
  const ok = await copyToClipboard(text);
  if (ok) {
    copiedKey.value = key;
    if (copyTimer) clearTimeout(copyTimer);
    copyTimer = setTimeout(() => {
      if (copiedKey.value === key) copiedKey.value = null;
      copyTimer = null;
    }, 2000);
  }
}

watch(activeTab, () => {
  clearRevealedKey();
});

onUnmounted(() => {
  if (copyTimer) {
    clearTimeout(copyTimer);
    copyTimer = null;
  }
});

async function load(): Promise<void> {
  loading.value = true;
  loadError.value = '';
  try {
    const [gen, libs] = await Promise.all([getGeneralSettings(), listLibraries()]);
    publicUrl.value = gen.public_url ?? '';
    libraries.value = libs;
  } catch (err) {
    loadError.value =
      err instanceof ApiClientError ? err.message : 'Failed to load integration settings.';
  } finally {
    loading.value = false;
  }
}

onMounted(() => void load());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Manage scoped API keys alongside Marquee's built-in <code>*arr v3</code> shims and native OpenAPI v1 endpoints for Seerr, Bazarr, Recyclarr, Homepage, and custom scripts.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="API and external apps sections" />

    <div
      v-if="keysFeedback && activeTab === 'keys'"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ keysFeedback }}</span>
    </div>
    <p v-if="activeError" class="alert alert-err" role="alert">{{ activeError }}</p>

    <!-- Tab 1: API Keys -->
    <SecurityApiKeysTab
      v-if="activeTab === 'keys'"
      :api-keys="apiKeys"
      :loading="keysLoading"
      :available-scopes="availableScopes"
      :can-view-settings="canViewSettings"
      :revealed-key="revealedKey"
      @created="onKeyCreated"
      @dismiss-revealed="clearRevealedKey"
      @edit="editingKey = $event"
      @revoke="requestRevoke"
      @open-integrations="activeTab = 'arr'"
      @error="keysError = $event"
    />

    <div v-else-if="loading" class="py-12 text-center text-xs font-mono text-muted">
      Loading integrations…
    </div>

    <!-- Tab 2: *arr v3 Shims -->
    <template v-else-if="activeTab === 'arr'">
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
          <div class="flex items-center gap-2">
            <Link2 class="h-3.5 w-3.5 text-accent" />
            <span class="micro-label">*ARR V3 COMPATIBILITY ENDPOINTS</span>
          </div>
          <div class="flex flex-wrap items-center gap-2">
            <div
              v-if="hasDistinctOrigins"
              class="inline-flex border border-border rounded-ui overflow-hidden bg-bg"
              role="group"
              aria-label="Connection URL base origin"
            >
              <button
                type="button"
                class="px-2.5 py-1 text-[11px] font-mono cursor-pointer transition-colors"
                :class="originMode === 'public' ? 'bg-obi text-fg font-semibold' : 'text-muted hover:text-fg'"
                @click="originMode = 'public'"
              >
                Public URL
              </button>
              <button
                type="button"
                class="px-2.5 py-1 text-[11px] font-mono cursor-pointer transition-colors"
                :class="originMode === 'local' ? 'bg-obi text-fg font-semibold' : 'text-muted hover:text-fg'"
                @click="originMode = 'local'"
              >
                Local / LAN
              </button>
            </div>
            <button type="button" class="btn btn-sm" @click="activeTab = 'keys'">
              <KeyRound class="h-3.5 w-3.5" />
              <span>Create Scoped API Key</span>
            </button>
          </div>
        </header>

        <div
          v-if="hasDistinctOrigins && originMode === 'local' && isLocalFallback"
          class="border-b border-border bg-bg px-4 py-2 text-[11px] font-mono text-muted"
        >
          Showing Docker service address (<code class="text-fg">http://marquee:9898</code>). Replace with your server's LAN IP and port if connecting from another host.
        </div>

        <div class="divide-y divide-border">
          <div v-for="ep in coreArrEndpoints" :key="ep.id" class="p-4 space-y-1.5">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span class="text-sm font-semibold text-fg">{{ ep.label }}</span>
              <span class="font-mono text-[10px] text-muted">API: {{ ep.apiUrl }}</span>
            </div>
            <div class="flex items-center gap-2">
              <code class="flex-1 min-w-0 font-mono text-xs bg-bg border border-border rounded-ui px-2.5 py-1.5 text-fg break-all">
                {{ ep.baseUrl }}
              </code>
              <button type="button" class="btn btn-sm shrink-0" @click="copyText(ep.id, ep.baseUrl)">
                <Check v-if="copiedKey === ep.id" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
                <span>{{ copiedKey === ep.id ? 'Copied' : 'Copy' }}</span>
              </button>
            </div>
            <p class="text-xs text-muted">{{ ep.note }}</p>
          </div>
        </div>
      </section>

      <!-- Per-Library *arr v3 Endpoints -->
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="border-b border-border bg-obi px-4 py-2.5">
          <span class="micro-label">PER-LIBRARY *ARR SHIMS (FOR MULTI-LIBRARY SEERR / JELLYSEERR)</span>
        </header>
        <div v-if="libraries.length === 0" class="p-6 text-center text-xs font-mono text-muted">
          No physical libraries configured yet. Add a library first to generate scoped *arr URLs.
        </div>
        <div v-else class="divide-y divide-border">
          <div
            v-for="lib in libraries"
            :key="String(lib.id)"
            class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2"
          >
            <div class="min-w-0 space-y-0.5">
              <div class="flex items-center gap-2">
                <span class="text-sm font-semibold text-fg">{{ lib.name }}</span>
                <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-muted rounded-chip">
                  {{ lib.media_type }}
                </span>
              </div>
              <div class="font-mono text-xs text-muted break-all">
                {{ origin }}/arr/library/{{ lib.id }}
              </div>
            </div>
            <button
              type="button"
              class="btn btn-sm shrink-0"
              @click="copyText(`lib-${lib.id}`, `${origin}/arr/library/${lib.id}`)"
            >
              <Check v-if="copiedKey === `lib-${lib.id}`" class="h-3.5 w-3.5 text-ok" />
              <Copy v-else class="h-3.5 w-3.5" />
              <span>{{ copiedKey === `lib-${lib.id}` ? 'Copied' : 'Copy Base URL' }}</span>
            </button>
          </div>
        </div>
      </section>

      <section class="border border-border bg-card rounded-ui p-4 flex flex-wrap items-center justify-between gap-3">
        <div class="space-y-0.5 text-xs">
          <div class="font-semibold text-fg">Looking for Prowlarr, Download Clients, or Cross-Seed?</div>
          <p class="text-muted">Prowlarr sync lives under Settings → Indexers; qBittorrent/SABnzbd/NZBGet and Cross-Seed live under Settings → Download Clients.</p>
        </div>
        <div class="flex flex-wrap gap-2">
          <RouterLink to="/settings/indexers" class="btn btn-sm">Indexers &amp; Prowlarr</RouterLink>
          <RouterLink to="/settings/downloads?tab=handling" class="btn btn-sm">Downloads &amp; Cross-Seed</RouterLink>
          <RouterLink to="/settings/notifications" class="btn btn-sm">Notifications</RouterLink>
        </div>
      </section>
    </template>

    <!-- Tab 3: Native API & Homepage -->
    <section v-else class="space-y-4">
      <div class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
          <span class="micro-label">NATIVE MARQUEE V1 EXTERNAL API</span>
          <a
            :href="`${origin}/api/docs`"
            target="_blank"
            rel="noopener noreferrer"
            class="btn btn-sm btn-primary shrink-0"
          >
            <ExternalLink class="h-3.5 w-3.5" />
            <span>Open API Explorer</span>
          </a>
        </header>
        <div class="p-4 space-y-3 text-xs">
          <p class="text-muted">
            Curated external integration endpoints authenticated via <code class="font-mono text-fg">X-Api-Key</code>
            or <code class="font-mono text-fg">Authorization: Bearer</code> headers.
          </p>

          <div class="space-y-1">
            <span class="micro-label">Interactive API Explorer</span>
            <div class="flex items-center gap-2">
              <code class="flex-1 min-w-0 font-mono bg-bg border border-border rounded-ui px-2.5 py-1.5 break-all">
                {{ origin }}/api/docs
              </code>
              <button type="button" class="btn btn-sm shrink-0" @click="copyText('docs', `${origin}/api/docs`)">
                <Check v-if="copiedKey === 'docs'" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
                <span>{{ copiedKey === 'docs' ? 'Copied' : 'Copy' }}</span>
              </button>
            </div>
          </div>

          <div class="space-y-1">
            <span class="micro-label">OpenAPI 3.1 Specification (Curated External API)</span>
            <div class="flex items-center gap-2">
              <code class="flex-1 min-w-0 font-mono bg-bg border border-border rounded-ui px-2.5 py-1.5 break-all">
                {{ origin }}/api/v1/openapi.json
              </code>
              <button type="button" class="btn btn-sm shrink-0" @click="copyText('openapi', `${origin}/api/v1/openapi.json`)">
                <Check v-if="copiedKey === 'openapi'" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
                <span>{{ copiedKey === 'openapi' ? 'Copied' : 'Copy' }}</span>
              </button>
            </div>
          </div>

          <div class="space-y-1">
            <span class="micro-label">Real-Time Events Stream (SSE)</span>
            <div class="flex items-center gap-2">
              <code class="flex-1 min-w-0 font-mono bg-bg border border-border rounded-ui px-2.5 py-1.5 break-all">
                {{ origin }}/api/v1/events
              </code>
              <button type="button" class="btn btn-sm shrink-0" @click="copyText('events', `${origin}/api/v1/events`)">
                <Check v-if="copiedKey === 'events'" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
                <span>{{ copiedKey === 'events' ? 'Copied' : 'Copy' }}</span>
              </button>
            </div>
          </div>

          <div class="space-y-1">
            <span class="micro-label">System Status Endpoint</span>
            <div class="flex items-center gap-2">
              <code class="flex-1 min-w-0 font-mono bg-bg border border-border rounded-ui px-2.5 py-1.5 break-all">
                {{ origin }}/api/v1/system/status
              </code>
              <button type="button" class="btn btn-sm shrink-0" @click="copyText('status', `${origin}/api/v1/system/status`)">
                <Check v-if="copiedKey === 'status'" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
                <span>{{ copiedKey === 'status' ? 'Copied' : 'Copy' }}</span>
              </button>
            </div>
          </div>
        </div>
      </div>

      <div class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
          <span class="micro-label">HOMEPAGE DASHBOARD WIDGET (YAML)</span>
          <button type="button" class="btn btn-sm" @click="copyText('homepage', homepageYaml)">
            <Check v-if="copiedKey === 'homepage'" class="h-3.5 w-3.5 text-ok" />
            <Copy v-else class="h-3.5 w-3.5" />
            <span>{{ copiedKey === 'homepage' ? 'Copied' : 'Copy YAML' }}</span>
          </button>
        </header>
        <div class="p-4 space-y-2">
          <pre class="font-mono text-xs bg-bg border border-border rounded-ui p-3 overflow-x-auto text-fg">{{ homepageYaml }}</pre>
          <p class="text-xs text-muted">
            Tip: Generate a restricted API key with the <strong>Homepage</strong> preset in the
            <button type="button" class="text-accent hover:underline font-medium" @click="activeTab = 'keys'">API Keys tab</button>.
          </p>
        </div>
      </div>
    </section>

    <ApiKeyEditModal
      :api-key="editingKey"
      :available-scopes="availableScopes"
      @close="editingKey = null"
      @saved="onKeyUpdated"
    />

    <ConfirmModal
      :open="Boolean(revokeTarget)"
      title="Revoke API Key"
      :message="revokeTarget ? `Revoke '${revokeTarget.name}'?` : null"
      confirm-label="Revoke"
      danger
      :busy="revoking"
      :error="revokeError"
      @close="closeRevokeModal"
      @confirm="confirmRevoke"
    />
  </div>
</template>

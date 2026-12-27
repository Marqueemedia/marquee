<script setup lang="ts">
/**
 * External API, Arr v3 compatibility bridges, and Cross-Seed integration setup view (`/settings/integrations`).
 *
 * Uses `useConnectionOrigin` to render copyable Radarr/Sonarr/per-library Arr v3 endpoints,
 * Cross-Seed webhook snippets, and native OpenAPI docs links. Route requires `system.settings`.
 */
import { computed, onMounted, onUnmounted, reactive, ref } from 'vue';
import {
  Check,
  CheckCircle2,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  KeyRound,
  Link2,
  Loader2,
  Save,
  Trash2,
  Webhook,
} from 'lucide-vue-next';
import { RouterLink } from 'vue-router';
import PageTabs from '@/components/primitives/PageTabs.vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import {
  getAutomationSettings,
  getGeneralSettings,
  putAutomationSettings,
  type AutomationSettingsDto,
  type UpdateAutomationSettingsBody,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { useConnectionOrigin } from '@/composables/useConnectionOrigin';

type TabId = 'arr' | 'cross_seed' | 'native_api';

const activeTab = ref<TabId>('arr');
const loading = ref(true);
const savingCrossSeed = ref(false);
const error = ref('');
const feedback = ref('');
const copiedKey = ref<string | null>(null);

const publicUrl = ref('');
const libraries = ref<LibraryResponse[]>([]);
const automation = ref<AutomationSettingsDto | null>(null);

const crossSeedForm = reactive({
  webhook_url: '',
  api_key: '',
  clear_api_key: false,
  show_api_key: false,
});

const {
  originMode,
  isLocalFallback,
  hasDistinctOrigins,
  activeOrigin: origin,
} = useConnectionOrigin({ externalPublicUrl: publicUrl });

const tabs = computed(() => [
  { id: 'arr', label: '*arr v3 Shims', count: libraries.value.length + 3 },
  { id: 'cross_seed', label: 'Cross-Seed Webhook' },
  { id: 'native_api', label: 'Native API & Homepage' },
]);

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

onUnmounted(() => {
  if (copyTimer) {
    clearTimeout(copyTimer);
    copyTimer = null;
  }
});

async function load(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [gen, libs, auto] = await Promise.all([
      getGeneralSettings(),
      listLibraries(),
      getAutomationSettings(),
    ]);
    publicUrl.value = gen.public_url ?? '';
    libraries.value = libs;
    automation.value = auto;
    crossSeedForm.webhook_url = auto.cross_seed_webhook_url ?? '';
    crossSeedForm.api_key = '';
    crossSeedForm.clear_api_key = false;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load integration settings.';
  } finally {
    loading.value = false;
  }
}

async function saveCrossSeed(): Promise<void> {
  if (!automation.value) return;
  savingCrossSeed.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const payload: UpdateAutomationSettingsBody = {
      ...automation.value,
      cross_seed_webhook_url: crossSeedForm.webhook_url.trim() || null,
      cross_seed_api_key: crossSeedForm.clear_api_key
        ? ''
        : crossSeedForm.api_key.trim() || null,
    };
    const saved = await putAutomationSettings(payload);
    automation.value = saved;
    crossSeedForm.webhook_url = saved.cross_seed_webhook_url ?? '';
    crossSeedForm.api_key = '';
    crossSeedForm.clear_api_key = false;
    feedback.value = 'Cross-Seed webhook settings saved.';
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save Cross-Seed settings.';
  } finally {
    savingCrossSeed.value = false;
  }
}

onMounted(() => void load());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Connect Seerr / Jellyseerr, Bazarr, Recyclarr, Cross-Seed, Homepage, and custom scripts using Marquee's built-in
      <code>*arr v3</code> shims and native OpenAPI v1 endpoints.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="External integration sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading integrations…</div>

    <!-- Tab 1: *arr v3 Shims -->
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
            <RouterLink to="/settings/security" class="btn btn-sm">
              <KeyRound class="h-3.5 w-3.5" />
              <span>Create Scoped API Key</span>
            </RouterLink>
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
          <div class="font-semibold text-fg">Looking for Prowlarr or Download Clients?</div>
          <p class="text-muted">Prowlarr sync lives under Settings → Indexers; qBittorrent/SABnzbd/NZBGet live under Settings → Download Clients.</p>
        </div>
        <div class="flex flex-wrap gap-2">
          <RouterLink to="/settings/indexers" class="btn btn-sm">Indexers &amp; Prowlarr</RouterLink>
          <RouterLink to="/settings/downloads" class="btn btn-sm">Download Clients</RouterLink>
          <RouterLink to="/settings/notifications" class="btn btn-sm">Notifications</RouterLink>
        </div>
      </section>
    </template>

    <!-- Tab 2: Cross-Seed Webhook -->
    <form
      v-else-if="activeTab === 'cross_seed'"
      class="border border-border bg-card rounded-ui overflow-hidden"
      @submit.prevent="saveCrossSeed"
    >
      <header class="flex items-center gap-2 border-b border-border bg-obi px-4 py-2.5">
        <Webhook class="h-3.5 w-3.5 text-accent" />
        <span class="micro-label">CROSS-SEED WEBHOOK INTEGRATION</span>
      </header>
      <div class="p-4 space-y-4">
        <p class="text-xs text-muted">
          Automatically notify your Cross-Seed instance when Marquee imports a release so it can search matching trackers
          without re-downloading.
        </p>

        <label class="block space-y-1">
          <span class="micro-label">Cross-Seed Webhook URL</span>
          <input
            v-model="crossSeedForm.webhook_url"
            type="url"
            class="field font-mono text-base sm:text-sm"
            placeholder="http://cross-seed:2468/api/webhook"
          />
        </label>

        <div class="space-y-1">
          <div class="flex items-center justify-between gap-2">
            <span class="micro-label">
              Cross-Seed API Key (optional)
              <span v-if="automation?.has_cross_seed_api_key && !crossSeedForm.clear_api_key" class="text-ok ml-1">
                (Configured)
              </span>
              <span v-else-if="crossSeedForm.clear_api_key" class="text-warn ml-1">(Will clear on save)</span>
            </span>
            <button
              v-if="automation?.has_cross_seed_api_key && !crossSeedForm.clear_api_key"
              type="button"
              class="text-xs font-mono text-err hover:underline inline-flex items-center gap-1"
              @click="crossSeedForm.clear_api_key = true; crossSeedForm.api_key = ''"
            >
              <Trash2 class="h-3 w-3" />
              <span>Clear saved key</span>
            </button>
          </div>
          <div class="relative">
            <input
              v-model="crossSeedForm.api_key" aria-label="Cross-Seed API key"
              :type="crossSeedForm.show_api_key ? 'text' : 'password'"
              class="field font-mono text-base sm:text-sm pr-10"
              :placeholder="automation?.has_cross_seed_api_key ? '•••••••• (leave blank to keep)' : 'Enter X-Api-Key'"
              autocomplete="new-password"
              @input="crossSeedForm.clear_api_key = false"
            />
            <button
              type="button"
              class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted hover:text-fg"
              :aria-label="crossSeedForm.show_api_key ? 'Hide API key' : 'Show API key'"
              @click="crossSeedForm.show_api_key = !crossSeedForm.show_api_key"
            >
              <EyeOff v-if="crossSeedForm.show_api_key" class="h-4 w-4" />
              <Eye v-else class="h-4 w-4" />
            </button>
          </div>
        </div>
      </div>
      <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
        <button type="submit" class="btn btn-primary" :disabled="savingCrossSeed">
          <Loader2 v-if="savingCrossSeed" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Cross-Seed Settings</span>
        </button>
      </footer>
    </form>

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
            Tip: Generate a restricted API key with the <strong>Homepage</strong> preset under
            <RouterLink to="/settings/security" class="text-accent hover:underline">Settings → Security</RouterLink>.
          </p>
        </div>
      </div>
    </section>
  </div>
</template>

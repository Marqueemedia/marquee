<script setup lang="ts">
/**
 * Admin settings card for mobile companion push notifications (`/api/v1/settings/mobile`).
 * Owns push relay enablement, admin-allowlisted UnifiedPush LAN/Tailscale origins, and the global
 * opt-in toggle for `marquee://` deep links on ntfy, Pushover, and Gotify notification channels.
 * Mutations require an interactive session with `system.settings` (API keys rejected).
 */
import { computed, onMounted, ref } from 'vue';
import {
  AlertTriangle,
  CheckCircle2,
  Loader2,
  Plus,
  Save,
  Smartphone,
  Trash2,
} from 'lucide-vue-next';
import {
  getMobileSettings,
  putMobileSettings,
  type MobileSettingsResponse,
} from '@/api/mobile';
import { ApiClientError } from '@/lib/api';

const MAX_ORIGINS = 32;

const loading = ref(true);
const loaded = ref(false);
const saving = ref(false);
const error = ref('');
const feedback = ref('');

const pushRelayEnabled = ref(true);
const includeMobileDeepLinks = ref(false);
const allowedOrigins = ref<string[]>([]);
const newOrigin = ref('');

const relayUrlConfigured = ref(false);
const relayEffectiveEnabled = ref(false);
const relayAuthConfigured = ref(false);

const canAddOrigin = computed(
  () => allowedOrigins.value.length < MAX_ORIGINS && newOrigin.value.trim().length > 0,
);

function applyView(v: MobileSettingsResponse): void {
  pushRelayEnabled.value = v.push_relay_enabled;
  includeMobileDeepLinks.value = v.include_mobile_deep_links;
  allowedOrigins.value = [...v.unified_push_allowed_origins];
  relayUrlConfigured.value = v.relay_url_configured;
  relayEffectiveEnabled.value = v.relay_effective_enabled;
  relayAuthConfigured.value = v.relay_auth_configured;
}

async function load(): Promise<void> {
  loading.value = true;
  loaded.value = false;
  error.value = '';
  try {
    const view = await getMobileSettings();
    applyView(view);
    loaded.value = true;
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to load mobile push settings.';
  } finally {
    loading.value = false;
  }
}

function addOrigin(): void {
  error.value = '';
  const trimmed = newOrigin.value.trim().replace(/\/+$/, '');
  if (!trimmed) return;
  if (allowedOrigins.value.length >= MAX_ORIGINS) {
    error.value = `At most ${MAX_ORIGINS} UnifiedPush origins may be allowlisted.`;
    return;
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    error.value = 'Enter a valid origin URL such as https://ntfy.lan:8443.';
    return;
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    error.value = 'UnifiedPush origins must use http:// or https://.';
    return;
  }
  if (parsed.username || parsed.password || (parsed.pathname !== '/' && parsed.pathname !== '') || parsed.search || parsed.hash) {
    error.value = 'Enter only the origin (scheme, host, and optional port) with no path or credentials.';
    return;
  }
  const canonical = parsed.origin;
  if (!allowedOrigins.value.includes(canonical)) {
    allowedOrigins.value.push(canonical);
  }
  newOrigin.value = '';
}

function removeOrigin(origin: string): void {
  allowedOrigins.value = allowedOrigins.value.filter((item) => item !== origin);
}

async function handleSave(): Promise<void> {
  if (!loaded.value) return;
  error.value = '';
  feedback.value = '';
  if (newOrigin.value.trim()) {
    addOrigin();
    if (error.value) return;
  }
  saving.value = true;
  try {
    const updated = await putMobileSettings({
      push_relay_enabled: pushRelayEnabled.value,
      unified_push_allowed_origins: allowedOrigins.value,
      include_mobile_deep_links: includeMobileDeepLinks.value,
    });
    applyView(updated);
    feedback.value = 'Saved mobile push settings.';
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to save mobile push settings.';
  } finally {
    saving.value = false;
  }
}

onMounted(() => void load());
</script>

<template>
  <section class="border border-border rounded-ui bg-card p-4 space-y-4 min-w-0">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div class="space-y-1 min-w-0">
        <div class="flex flex-wrap items-center gap-2">
          <Smartphone class="h-4 w-4 text-accent shrink-0" />
          <h2 class="text-sm font-semibold text-fg">Mobile Push Delivery</h2>
          <span
            class="px-1.5 py-0.5 font-mono text-[10px] uppercase rounded-chip"
            :class="
              relayEffectiveEnabled
                ? 'bg-ok-soft text-ok'
                : 'bg-obi text-muted border border-border'
            "
          >
            {{
              relayEffectiveEnabled
                ? 'Relay Active'
                : !pushRelayEnabled
                  ? 'Relay Disabled'
                  : 'Relay URL Unset'
            }}
          </span>
          <span
            v-if="relayAuthConfigured"
            class="px-1.5 py-0.5 font-mono text-[10px] uppercase rounded-chip border border-border bg-chip text-fg"
          >
            Relay Auth Configured
          </span>
        </div>
        <p class="text-xs text-muted">
          Configure end-to-end encrypted push relay delivery for iOS APNs &amp; Android FCM,
          allowlisted homelab UnifiedPush origins, and opt-in mobile deep links.
        </p>
      </div>
    </div>

    <div
      v-if="!loading && pushRelayEnabled && !relayUrlConfigured"
      class="flex items-start gap-2 border border-warn/40 bg-warn-soft text-warn px-3 py-2 rounded-ui text-xs"
      role="status"
    >
      <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
      <span>
        No push relay URL is configured on this server. Set
        <code class="font-mono">MARQUEE_PUSH_RELAY_URL</code> (or inherit from the metadata relay)
        to enable APNs/FCM delivery. Direct poll and UnifiedPush continue to work without a relay.
      </span>
    </div>

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span class="min-w-0 break-words">{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-6 text-center text-xs font-mono text-muted">
      Loading mobile push settings…
    </div>

    <div
      v-else-if="!loaded"
      class="flex flex-wrap items-center justify-between gap-2 border border-border rounded-ui bg-bg px-3.5 py-3 text-xs text-muted"
    >
      <span>Unable to edit mobile push settings until current configuration loads.</span>
      <button type="button" class="btn btn-sm" @click="load">Retry</button>
    </div>

    <form v-else class="space-y-4" @submit.prevent="handleSave">
      <div class="space-y-3 border border-border rounded-ui bg-bg p-3.5">
        <label class="flex items-start gap-2.5 cursor-pointer select-none">
          <input
            v-model="pushRelayEnabled"
            type="checkbox"
            class="mt-0.5 rounded border-border accent-[var(--accent)]"
          />
          <span class="min-w-0 space-y-0.5">
            <span class="block text-xs font-medium text-fg">
              Enable Push Relay for iOS APNs &amp; Android FCM
            </span>
            <span class="block text-[11px] text-muted">
              Standard notifications are RFC 8291 end-to-end encrypted before leaving this server.
              iOS Live Activities send numeric progress state only.
            </span>
          </span>
        </label>

        <label class="flex items-start gap-2.5 cursor-pointer select-none pt-2 border-t border-border">
          <input
            v-model="includeMobileDeepLinks"
            type="checkbox"
            class="mt-0.5 rounded border-border accent-[var(--accent)]"
          />
          <span class="min-w-0 space-y-0.5">
            <span class="block text-xs font-medium text-fg">
              Include <code class="font-mono">marquee://</code> mobile deep links on ntfy, Pushover, and Gotify channels
            </span>
            <span class="block text-[11px] text-muted">
              Global opt-in override. Can also be enabled per channel when editing ntfy, Pushover,
              or Gotify targets.
            </span>
          </span>
        </label>
      </div>

      <div class="space-y-2.5">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <label for="unified-push-origin-input" class="micro-label">
            UNIFIEDPUSH ALLOWED ORIGINS ({{ allowedOrigins.length }}/{{ MAX_ORIGINS }})
          </label>
        </div>
        <p class="text-[11px] text-muted">
          By default, users may only register public <code class="font-mono">https://</code>
          UnifiedPush endpoints. Add specific LAN, Docker, or Tailscale origins (for example
          <code class="font-mono">https://ntfy.lan:8443</code>) to permit self-hosted distributors.
        </p>

        <div class="flex flex-col sm:flex-row gap-2">
          <input
            id="unified-push-origin-input"
            v-model="newOrigin"
            type="url"
            placeholder="https://ntfy.lan:8443"
            autocomplete="off"
            class="field flex-1 min-w-0 font-mono text-base sm:text-sm"
            @keydown.enter.prevent="addOrigin"
          />
          <button
            type="button"
            class="btn shrink-0"
            :disabled="!canAddOrigin"
            @click="addOrigin"
          >
            <Plus class="h-3.5 w-3.5" />
            <span>Add Origin</span>
          </button>
        </div>

        <div
          v-if="allowedOrigins.length === 0"
          class="border border-dashed border-border rounded-ui px-3 py-4 text-center text-xs text-muted"
        >
          No private UnifiedPush origins allowlisted. Public HTTPS distributors remain allowed.
        </div>
        <ul v-else class="divide-y divide-border border border-border rounded-ui bg-bg">
          <li
            v-for="origin in allowedOrigins"
            :key="origin"
            class="flex items-center justify-between gap-2 px-3 py-2 min-w-0"
          >
            <span class="font-mono text-xs text-fg break-all min-w-0">{{ origin }}</span>
            <button
              type="button"
              class="btn btn-sm text-err shrink-0"
              :aria-label="`Remove origin ${origin}`"
              @click="removeOrigin(origin)"
            >
              <Trash2 class="h-3.5 w-3.5" />
              <span>Remove</span>
            </button>
          </li>
        </ul>
      </div>

      <div class="flex justify-end pt-2 border-t border-border">
        <button type="submit" class="btn btn-primary" :disabled="saving">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Mobile Push Settings</span>
        </button>
      </div>
    </form>
  </section>
</template>

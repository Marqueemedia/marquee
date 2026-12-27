<script setup lang="ts">
/**
 * Descriptor-driven create/edit modal for media server targets (Plex, Jellyfin, Emby, Silo).
 * Owns form state, Plex OAuth PIN discovery polling, path-mapping editing, and unsaved connection
 * tests; delegates list persistence and refresh actions to `MediaServersSettingsView.vue`.
 */
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  FlaskConical,
  FolderSearch,
  KeyRound,
  Loader2,
  Plus,
  Server,
  Trash2,
} from 'lucide-vue-next';
import FolderBrowser from '@/components/common/FolderBrowser.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createMediaServer,
  pollPlexPin,
  startPlexPin,
  testUnsavedMediaServer,
  updateMediaServer,
  type DiscoveredPlexServer,
  type MediaServerResponse,
  type MediaServerTestResult,
  type MediaServerType,
  type PathMapping,
} from '@/api/integrations';
import type { TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import {
  MEDIA_SERVER_PROVIDER_LIST,
  MEDIA_SERVER_PROVIDERS,
} from '@/lib/integrationDescriptors';
import { isSafeHttpUrl } from '@/lib/navigation';

const props = withDefaults(
  defineProps<{
    open: boolean;
    editing?: MediaServerResponse | null;
    initialType?: MediaServerType | null;
    tags?: TagResponse[];
  }>(),
  { editing: null, initialType: null, tags: () => [] },
);

const emit = defineEmits<{
  close: [];
  saved: [server: MediaServerResponse];
}>();

const saving = ref(false);
const testing = ref(false);
const error = ref('');
const testNotice = ref('');
const testResult = ref<MediaServerTestResult | null>(null);
const triggersOpen = ref(false);
const advancedOpen = ref(false);
const browsingMappingIdx = ref<number | null>(null);

// Plex OAuth PIN discovery state
const plexPolling = ref(false);
const plexAuthUrl = ref<string | null>(null);
const plexDiscoveryToken = ref<string | null>(null);
const plexServers = ref<DiscoveredPlexServer[]>([]);
const selectedMachineId = ref<string | null>(null);
const autoFilledName = ref<string | null>(null);
const showManualPlexToken = ref(false);
let plexTimer: ReturnType<typeof setInterval> | null = null;

const form = reactive({
  name: '',
  server_type: 'plex' as MediaServerType,
  base_url: '',
  api_token: '',
  enabled: true,
  allow_insecure_tls: false,
  notify_on_import: true,
  notify_on_upgrade: true,
  notify_on_rename: true,
  notify_on_delete: true,
  tag_ids: [] as string[],
  path_mappings: [] as PathMapping[],
});

const providerDescriptor = computed(
  () => MEDIA_SERVER_PROVIDERS[form.server_type] ?? MEDIA_SERVER_PROVIDERS.plex,
);
const supportsPinDiscovery = computed(() => providerDescriptor.value.supportsPinDiscovery);
const selectedPlexServer = computed(
  () => plexServers.value.find((s) => s.machine_id === selectedMachineId.value) ?? null,
);
const defaultProviderNames = new Set(MEDIA_SERVER_PROVIDER_LIST.map((p) => p.defaultName));

const discoveredRemotePaths = computed(() => {
  if (!testResult.value) return [];
  const seen = new Set<string>();
  const out: Array<{ path: string; libraryName: string }> = [];
  for (const lib of testResult.value.libraries) {
    for (const loc of lib.locations ?? []) {
      const clean = loc.trim();
      if (clean && !seen.has(clean)) {
        seen.add(clean);
        out.push({ path: clean, libraryName: lib.name });
      }
    }
  }
  return out;
});

let isDisposed = false;
let plexSessionSeq = 0;

function stopPlexPolling(): void {
  plexSessionSeq += 1;
  if (plexTimer) {
    clearInterval(plexTimer);
    plexTimer = null;
  }
  plexPolling.value = false;
}

onBeforeUnmount(() => {
  isDisposed = true;
  stopPlexPolling();
});

watch(
  () => [props.open, props.editing, props.initialType] as const,
  ([isOpen, s, initType]) => {
    stopPlexPolling();
    if (!isOpen) return;
    error.value = '';
    testNotice.value = '';
    testResult.value = null;
    plexAuthUrl.value = null;
    plexDiscoveryToken.value = null;
    plexServers.value = [];
    selectedMachineId.value = null;
    showManualPlexToken.value = false;
    browsingMappingIdx.value = null;
    triggersOpen.value = false;

    if (s) {
      form.name = s.name;
      autoFilledName.value = null;
      form.server_type = s.server_type;
      form.base_url = s.base_url;
      form.api_token = '';
      form.enabled = s.enabled;
      form.allow_insecure_tls = s.allow_insecure_tls;
      form.notify_on_import = s.notify_on_import;
      form.notify_on_upgrade = s.notify_on_upgrade;
      form.notify_on_rename = s.notify_on_rename;
      form.notify_on_delete = s.notify_on_delete;
      form.tag_ids = (s.tag_ids ?? []).map((id) => String(id));
      form.path_mappings = (s.path_mappings ?? []).map((m) => ({ ...m }));
      advancedOpen.value = form.path_mappings.length > 0 || s.allow_insecure_tls;
    } else {
      const st = initType ?? 'plex';
      form.name = MEDIA_SERVER_PROVIDERS[st]?.defaultName ?? 'Plex';
      autoFilledName.value = form.name;
      form.server_type = st;
      form.base_url = '';
      form.api_token = '';
      form.enabled = true;
      form.allow_insecure_tls = false;
      form.notify_on_import = true;
      form.notify_on_upgrade = true;
      form.notify_on_rename = true;
      form.notify_on_delete = true;
      form.tag_ids = [];
      form.path_mappings = [];
      advancedOpen.value = false;
    }
  },
  { immediate: true },
);

watch(
  () => form.server_type,
  (nextType) => {
    const nextDesc = MEDIA_SERVER_PROVIDERS[nextType] ?? MEDIA_SERVER_PROVIDERS.plex;
    if (!nextDesc.supportsPinDiscovery) {
      stopPlexPolling();
    }
    if (
      !props.editing &&
      (!form.name.trim() ||
        form.name === autoFilledName.value ||
        defaultProviderNames.has(form.name.trim()))
    ) {
      form.name = nextDesc.defaultName;
      autoFilledName.value = nextDesc.defaultName;
    }
  },
);

async function beginPlexSignIn(): Promise<void> {
  stopPlexPolling();
  const seq = plexSessionSeq;
  error.value = '';
  testNotice.value = '';
  plexPolling.value = true;
  try {
    const pin = await startPlexPin();
    if (isDisposed || !props.open || seq !== plexSessionSeq) {
      return;
    }
    if (!isSafeHttpUrl(pin.auth_url)) {
      stopPlexPolling();
      error.value = 'Received an unsafe Plex authentication URL.';
      return;
    }
    plexAuthUrl.value = pin.auth_url;
    window.open(pin.auth_url, '_blank', 'noopener,noreferrer');

    const startedAt = Date.now();
    let pollInFlight = false;
    plexTimer = setInterval(async () => {
      if (isDisposed || !props.open || seq !== plexSessionSeq) {
        stopPlexPolling();
        return;
      }
      if (pollInFlight) return;
      if (Date.now() - startedAt > 180_000) {
        stopPlexPolling();
        error.value = 'Plex sign-in timed out. Please try again.';
        return;
      }
      pollInFlight = true;
      try {
        const res = await pollPlexPin(pin.pin_id);
        if (isDisposed || !props.open || seq !== plexSessionSeq) {
          return;
        }
        if (res.status === 'authenticated') {
          stopPlexPolling();
          plexDiscoveryToken.value = res.discovery_token;
          plexServers.value = res.servers ?? [];
          if (plexServers.value.length > 0) {
            pickPlexServer(plexServers.value[0]);
          }
          testNotice.value = `Signed in to Plex — found ${plexServers.value.length} server(s).`;
        }
      } catch (err) {
        if (isDisposed || !props.open || seq !== plexSessionSeq) {
          return;
        }
        stopPlexPolling();
        error.value = err instanceof ApiClientError ? err.message : 'Plex authentication failed.';
      } finally {
        pollInFlight = false;
      }
    }, 2000);
  } catch (err) {
    if (isDisposed || !props.open || seq !== plexSessionSeq) {
      return;
    }
    stopPlexPolling();
    error.value = err instanceof ApiClientError ? err.message : 'Failed to start Plex sign-in.';
  }
}

function pickPlexServer(srv: DiscoveredPlexServer): void {
  selectedMachineId.value = srv.machine_id;
  const trimmed = form.name.trim();
  const isDefaultOrAuto =
    !trimmed ||
    trimmed === 'Plex' ||
    trimmed === autoFilledName.value ||
    plexServers.value.some((p) => p.name === trimmed);
  if (isDefaultOrAuto) {
    form.name = srv.name;
    autoFilledName.value = srv.name;
  }
  const preferred =
    srv.connections.find((c) => c.local && !c.relay) ??
    srv.connections.find((c) => !c.relay) ??
    srv.connections[0];
  if (preferred) {
    form.base_url = preferred.uri;
  }
}

function addPathMapping(remotePrefix = ''): void {
  form.path_mappings.push({ local_prefix: '', remote_prefix: remotePrefix });
  advancedOpen.value = true;
}

function removePathMapping(idx: number): void {
  form.path_mappings.splice(idx, 1);
  if (browsingMappingIdx.value === idx) {
    browsingMappingIdx.value = null;
  } else if (browsingMappingIdx.value !== null && browsingMappingIdx.value > idx) {
    browsingMappingIdx.value -= 1;
  }
}

function buildPayload() {
  return {
    name: form.name.trim() || providerDescriptor.value.defaultName,
    server_type: form.server_type,
    base_url: form.base_url.trim(),
    api_token: form.api_token.trim() || null,
    plex_discovery_token: supportsPinDiscovery.value ? plexDiscoveryToken.value : null,
    plex_machine_id: supportsPinDiscovery.value ? selectedMachineId.value : null,
    enabled: form.enabled,
    allow_insecure_tls: form.allow_insecure_tls,
    notify_on_import: form.notify_on_import,
    notify_on_upgrade: form.notify_on_upgrade,
    notify_on_rename: form.notify_on_rename,
    notify_on_delete: form.notify_on_delete,
    tag_ids: form.tag_ids,
    path_mappings: form.path_mappings
      .map((m) => ({
        local_prefix: m.local_prefix.trim(),
        remote_prefix: m.remote_prefix.trim(),
      }))
      .filter((m) => m.local_prefix && m.remote_prefix),
  };
}

async function runTest(): Promise<void> {
  if (!form.base_url.trim()) {
    error.value = 'Base URL is required to test.';
    return;
  }
  testing.value = true;
  error.value = '';
  testNotice.value = '';
  testResult.value = null;
  try {
    const res = await testUnsavedMediaServer({
      ...buildPayload(),
      id: props.editing ? String(props.editing.id) : null,
    });
    testResult.value = res;
    if (
      res.server_name &&
      (!form.name.trim() ||
        form.name === autoFilledName.value ||
        defaultProviderNames.has(form.name.trim()))
    ) {
      form.name = res.server_name;
      autoFilledName.value = res.server_name;
    }
    testNotice.value = `Connected to ${res.server_name} (${res.server_version}) — ${res.libraries.length} library section(s).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Media server connection test failed.';
  } finally {
    testing.value = false;
  }
}

async function submit(): Promise<void> {
  if (!form.name.trim() || !form.base_url.trim()) {
    error.value = 'Name and Base URL are required.';
    return;
  }
  saving.value = true;
  error.value = '';
  try {
    const body = buildPayload();
    const saved = props.editing
      ? await updateMediaServer(String(props.editing.id), body)
      : await createMediaServer(body);
    emit('saved', saved);
    emit('close');
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save media server.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editing ? `Edit ${editing.name}` : 'Add Media Server'"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form class="space-y-4" @submit.prevent="submit">
      <!-- Server Type Picker -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input v-model="form.name" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Server Type</span>
          <select v-model="form.server_type" class="field text-base sm:text-sm" :disabled="Boolean(editing)">
            <option
              v-for="provider in MEDIA_SERVER_PROVIDER_LIST"
              :key="provider.type"
              :value="provider.type"
            >
              {{ provider.label }}
            </option>
          </select>
        </label>
      </div>

      <!-- Plex OAuth PIN Sign-In & Auto-Discovery -->
      <div v-if="supportsPinDiscovery" class="space-y-3 rounded-ui border border-border bg-obi/60 p-3.5">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div>
            <div class="micro-label">PLEX ACCOUNT SIGN-IN</div>
            <p class="text-xs text-muted mt-0.5">
              Sign in with Plex to automatically discover your servers, connection URLs, and token.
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
            <span>{{ plexPolling ? 'Waiting for Plex…' : plexDiscoveryToken ? 'Re-authenticate Plex' : 'Sign in with Plex' }}</span>
          </button>
        </div>

        <div v-if="plexPolling && plexAuthUrl && isSafeHttpUrl(plexAuthUrl)" class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs">
          <span class="text-muted">Complete sign-in in the Plex tab (or open it directly):</span>
          <a :href="plexAuthUrl" target="_blank" rel="noopener noreferrer" class="btn btn-sm shrink-0">
            <ExternalLink class="h-3.5 w-3.5" />
            <span>Open Plex</span>
          </a>
        </div>

        <!-- Discovered Plex Servers -->
        <div v-if="plexServers.length" class="space-y-2">
          <span class="micro-label block">Discovered Plex Servers</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="srv in plexServers"
              :key="srv.machine_id"
              type="button"
              class="px-3 py-1.5 rounded-ui border text-xs font-medium cursor-pointer flex items-center gap-1.5"
              :class="selectedMachineId === srv.machine_id ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-fg'"
              @click="pickPlexServer(srv)"
            >
              <Server class="h-3.5 w-3.5" />
              <span>{{ srv.name }}</span>
              <span class="font-mono text-[10px] opacity-80">{{ srv.owned ? 'Owned' : 'Shared' }}</span>
            </button>
          </div>

          <div v-if="selectedPlexServer?.connections.length" class="space-y-1">
            <span class="micro-label block">Pick Connection URI</span>
            <div class="flex flex-wrap gap-1.5">
              <button
                v-for="conn in selectedPlexServer.connections"
                :key="conn.uri"
                type="button"
                class="px-2.5 py-1 rounded-ui border font-mono text-[11px] cursor-pointer"
                :class="form.base_url === conn.uri ? 'border-ok bg-ok-soft text-ok' : 'border-border bg-bg text-muted hover:text-fg'"
                @click="form.base_url = conn.uri"
              >
                {{ conn.local ? '[Local]' : conn.relay ? '[Relay]' : '[Remote]' }} {{ conn.uri }}
              </button>
            </div>
          </div>
        </div>

        <button
          type="button"
          class="text-xs text-muted underline hover:text-fg cursor-pointer"
          @click="showManualPlexToken = !showManualPlexToken"
        >
          {{ showManualPlexToken ? 'Hide manual X-Plex-Token field' : 'Or enter X-Plex-Token manually' }}
        </button>
      </div>

      <!-- Base URL & Token -->
      <label class="block space-y-1">
        <span class="micro-label">Base URL</span>
        <input
          v-model="form.base_url"
          type="url"
          class="field font-mono text-base sm:text-sm"
          :placeholder="providerDescriptor.urlPlaceholder"
          required
        />
        <span v-if="providerDescriptor.urlHint" class="block text-[11px] text-muted">
          {{ providerDescriptor.urlHint }}
        </span>
      </label>

      <label v-if="!supportsPinDiscovery || showManualPlexToken" class="block space-y-1">
        <span class="micro-label">
          {{ providerDescriptor.tokenLabel }} {{ editing?.has_api_token ? '(leave blank to keep)' : '' }}
        </span>
        <input
          v-model="form.api_token"
          type="password"
          class="field font-mono text-base sm:text-sm"
          :placeholder="providerDescriptor.tokenPlaceholder"
          autocomplete="new-password"
        />
        <span v-if="providerDescriptor.tokenHint" class="block text-[11px] text-muted">
          {{ providerDescriptor.tokenHint }}
        </span>
      </label>

      <!-- Collapsible Triggers -->
      <div class="rounded-ui border border-border overflow-hidden">
        <button
          type="button"
          class="flex w-full items-center justify-between bg-obi/60 px-3 py-2 text-left text-xs cursor-pointer"
          @click="triggersOpen = !triggersOpen"
        >
          <span class="font-semibold text-fg">Refresh Triggers</span>
          <ChevronDown v-if="triggersOpen" class="h-4 w-4 text-muted" />
          <ChevronRight v-else class="h-4 w-4 text-muted" />
        </button>
        <div v-if="triggersOpen" class="grid grid-cols-2 sm:grid-cols-3 gap-2.5 border-t border-border p-3 bg-bg">
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.enabled" type="checkbox" class="accent-[var(--accent)]" />
            <span>Enabled</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.notify_on_import" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Import</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.notify_on_upgrade" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Upgrade</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.notify_on_rename" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Rename</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.notify_on_delete" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Delete</span>
          </label>
        </div>
      </div>

      <!-- Collapsible Path Mappings & TLS -->
      <div class="rounded-ui border border-border overflow-hidden">
        <button
          type="button"
          class="flex w-full items-center justify-between bg-obi/60 px-3 py-2 text-left text-xs cursor-pointer"
          @click="advancedOpen = !advancedOpen"
        >
          <div>
            <span class="font-semibold text-fg">Path Mappings &amp; TLS</span>
            <span class="ml-2 font-mono text-[11px] text-muted">
              {{ form.path_mappings.length }} mapping(s){{ form.allow_insecure_tls ? ' · Self-Signed TLS' : '' }}
            </span>
          </div>
          <ChevronDown v-if="advancedOpen" class="h-4 w-4 text-muted" />
          <ChevronRight v-else class="h-4 w-4 text-muted" />
        </button>
        <div v-if="advancedOpen" class="space-y-3 border-t border-border p-3 bg-bg">
          <div class="space-y-2">
            <div class="flex items-center justify-between">
              <span class="micro-label">Container Path Mappings (Marquee → Media Server)</span>
              <button type="button" class="btn btn-sm" @click="addPathMapping()">
                <Plus class="h-3.5 w-3.5" />
                <span>Add Mapping</span>
              </button>
            </div>
            <div v-for="(m, idx) in form.path_mappings" :key="idx" class="space-y-2">
              <div class="grid grid-cols-1 sm:grid-cols-2 gap-2 items-center">
                <div class="flex gap-1.5">
                  <input
                    v-model="m.local_prefix" aria-label="Local Marquee path prefix"
                    type="text"
                    placeholder="Marquee path (/media/movies)"
                    class="field flex-1 font-mono text-base sm:text-xs"
                  />
                  <button
                    type="button"
                    class="btn btn-sm shrink-0"
                    aria-label="Browse local path"
                    title="Browse local path"
                    @click="browsingMappingIdx = browsingMappingIdx === idx ? null : idx"
                  >
                    <FolderSearch class="h-3.5 w-3.5" />
                  </button>
                </div>
                <div class="flex gap-1.5">
                  <input
                    v-model="m.remote_prefix" aria-label="Remote media server path prefix"
                    type="text"
                    placeholder="Server path (/data/movies)"
                    class="field flex-1 font-mono text-base sm:text-xs"
                  />
                  <button
                    type="button"
                    class="btn btn-sm btn-danger shrink-0"
                    aria-label="Remove path mapping"
                    title="Remove path mapping"
                    @click="removePathMapping(idx)"
                  >
                    <Trash2 class="h-3.5 w-3.5" />
                  </button>
                </div>
              </div>
              <FolderBrowser
                v-if="browsingMappingIdx === idx"
                :initial-path="m.local_prefix || '/'"
                @select="(p) => { m.local_prefix = p; browsingMappingIdx = null; }"
                @cancel="browsingMappingIdx = null"
              />
            </div>

            <div v-if="discoveredRemotePaths.length" class="space-y-1 pt-1">
              <span class="micro-label block">Discovered Remote Paths (click to add mapping)</span>
              <div class="flex flex-wrap gap-1.5">
                <button
                  v-for="rp in discoveredRemotePaths"
                  :key="rp.path"
                  type="button"
                  class="px-2 py-1 rounded-ui border border-border bg-card font-mono text-[10px] text-muted hover:text-fg cursor-pointer"
                  @click="addPathMapping(rp.path)"
                >
                  + {{ rp.libraryName }}: {{ rp.path }}
                </button>
              </div>
            </div>
          </div>

          <div v-if="tags.length > 0" class="space-y-1.5 pb-2 border-b border-border">
            <span class="micro-label">Apply to Tags (optional)</span>
            <p class="text-[11px] text-muted">
              Leave empty to refresh for all media items, or select tags to limit refreshes to matching titles.
            </p>
            <div class="flex flex-wrap gap-1.5">
              <button
                v-for="tag in tags"
                :key="String(tag.id)"
                type="button"
                class="px-2 py-1 text-xs font-mono border rounded-chip transition-colors cursor-pointer"
                :class="
                  form.tag_ids.includes(String(tag.id))
                    ? 'border-accent bg-accent text-accent-fg'
                    : 'border-border bg-bg text-muted hover:text-fg'
                "
                @click="
                  form.tag_ids.includes(String(tag.id))
                    ? (form.tag_ids = form.tag_ids.filter((id) => id !== String(tag.id)))
                    : form.tag_ids.push(String(tag.id))
                "
              >
                #{{ tag.name }}
              </button>
            </div>
          </div>

          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.allow_insecure_tls" type="checkbox" class="accent-[var(--accent)]" />
            <span>Allow Insecure / Self-Signed TLS</span>
          </label>
        </div>
      </div>

      <div
        v-if="testNotice"
        class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
        role="status"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0" />
        <span>{{ testNotice }}</span>
      </div>
      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
    </form>

    <template #footer>
      <button type="button" class="btn" :disabled="saving || testing" @click="runTest">
        <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
        <FlaskConical v-else class="h-3.5 w-3.5" />
        <span>Test Connection</span>
      </button>
      <div class="flex items-center gap-2">
        <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
        <button type="button" class="btn btn-primary" :disabled="saving" @click="submit">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>Save</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>

<script setup lang="ts">
/**
 * Modal for creating, editing, and testing a community subtitle provider.
 *
 * Clears secret inputs (`apiKey`, `password`) whenever the dialog closes so credentials are
 * never retained in component memory. Displays explicit capability hints (such as Jimaku's
 * Japanese `ja`-only scope) and supports interactive connection testing.
 */
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import { Loader2, PlugZap } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  SUBTITLE_PROVIDER_LABELS,
  testSubtitleProvider,
  type SaveSubtitleProviderBody,
  type SubtitleProviderResponse,
  type SubtitleProviderType,
} from '@/api/subtitles';
import { errorMessage } from '@/lib/api';

const DEFAULT_BASE_URLS: Record<SubtitleProviderType, string> = {
  opensubtitles: 'https://api.opensubtitles.com/api/v1',
  subdl: 'https://api.subdl.com/api/v1',
  subsource: 'https://api.subsource.net/api/v1',
  subvault: 'https://api.subvault.tv',
  animetosho: 'https://feed.animetosho.org/json',
  jimaku: 'https://jimaku.cc/api',
};

const props = defineProps<{
  open: boolean;
  provider: SubtitleProviderResponse | null;
  saving: boolean;
}>();

const emit = defineEmits<{
  close: [];
  save: [body: SaveSubtitleProviderBody];
}>();

const form = reactive({
  name: '',
  provider_type: 'opensubtitles' as SubtitleProviderType,
  enabled: true,
  priority: 100,
  base_url: '',
  username: '',
  api_key: '',
  password: '',
  clear_api_key: false,
  clear_password: false,
  allow_insecure_tls: false,
});

const testing = ref(false);
const testResult = ref<{ ok: boolean; message: string } | null>(null);
const localError = ref('');
let modalSession = 0;

const needsApiKey = computed(
  () => form.provider_type !== 'subvault' && form.provider_type !== 'animetosho',
);
const supportsLogin = computed(() => form.provider_type === 'opensubtitles');
const isJimaku = computed(() => form.provider_type === 'jimaku');

function resetSecrets(): void {
  form.api_key = '';
  form.password = '';
  form.clear_api_key = false;
  form.clear_password = false;
}

watch(
  () => [props.open, props.provider?.id] as const,
  ([isOpen]) => {
    modalSession += 1;
    testing.value = false;
    if (!isOpen) {
      resetSecrets();
      testResult.value = null;
      localError.value = '';
      return;
    }
    testResult.value = null;
    localError.value = '';
    resetSecrets();
    if (props.provider) {
      form.name = props.provider.name;
      form.provider_type = props.provider.provider_type;
      form.enabled = props.provider.enabled;
      form.priority = props.provider.priority;
      form.base_url = props.provider.base_url;
      form.username = props.provider.username ?? '';
      form.allow_insecure_tls = props.provider.allow_insecure_tls;
    } else {
      form.name = '';
      form.provider_type = 'opensubtitles';
      form.enabled = true;
      form.priority = 100;
      form.base_url = DEFAULT_BASE_URLS.opensubtitles;
      form.username = '';
      form.allow_insecure_tls = false;
    }
  },
  { immediate: true },
);

onBeforeUnmount(() => {
  modalSession += 1;
  resetSecrets();
});

function onTypeChange(): void {
  if (!props.provider) {
    form.base_url = DEFAULT_BASE_URLS[form.provider_type];
  }
  testResult.value = null;
}

function buildBaseBody(): SaveSubtitleProviderBody {
  return {
    name: form.name.trim(),
    provider_type: form.provider_type,
    enabled: form.enabled,
    priority: Number.isFinite(Number(form.priority)) ? Number(form.priority) : 100,
    base_url: form.base_url.trim() || null,
    username: form.username.trim() || null,
    api_key: form.api_key.trim() || null,
    password: form.password.trim() || null,
    clear_api_key: form.clear_api_key,
    clear_password: form.clear_password,
    allow_insecure_tls: form.allow_insecure_tls,
  };
}

async function runTest(): Promise<void> {
  const session = modalSession;
  testing.value = true;
  testResult.value = null;
  localError.value = '';
  try {
    const res = await testSubtitleProvider({
      provider_id: props.provider?.id ?? null,
      provider_type: form.provider_type,
      base_url: form.base_url.trim() || null,
      username: form.username.trim() || null,
      api_key: form.api_key.trim() || null,
      password: form.password.trim() || null,
      clear_api_key: form.clear_api_key,
      clear_password: form.clear_password,
      allow_insecure_tls: form.allow_insecure_tls,
    });
    if (session !== modalSession) return;
    testResult.value = { ok: res.ok, message: `${res.message} (${res.latency_ms}ms)` };
  } catch (err) {
    if (session !== modalSession) return;
    testResult.value = { ok: false, message: errorMessage(err, 'Connection test failed.') };
  } finally {
    if (session === modalSession) testing.value = false;
  }
}

function submit(): void {
  localError.value = '';
  if (!form.name.trim()) {
    localError.value = 'Provider name is required.';
    return;
  }
  emit('save', buildBaseBody());
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :busy="saving || testing"
    :title="provider ? `Edit ${provider.name}` : 'Add Subtitle Provider'"
    size="md"
    @close="emit('close')"
  >
    <div class="space-y-3.5">
      <div
        v-if="localError"
        role="alert"
        class="rounded-ui border border-err/50 bg-err-soft px-3 py-2 text-xs text-err"
      >
        {{ localError }}
      </div>

      <div
        v-if="isJimaku"
        class="rounded-ui border border-info/40 bg-info-soft px-3 py-2 text-xs text-info"
      >
        Jimaku.cc serves <strong>Japanese (ja)</strong> anime subtitles only. Non-Japanese requests
        automatically skip Jimaku to preserve your API quota.
      </div>

      <div class="grid gap-3 sm:grid-cols-2">
        <div class="space-y-1">
          <label for="sub-prov-name" class="block micro-label">Name</label>
          <input
            id="sub-prov-name"
            v-model="form.name"
            type="text"
            placeholder="OpenSubtitles Main"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg"
          />
        </div>
        <div class="space-y-1">
          <label for="sub-prov-type" class="block micro-label">Provider</label>
          <select
            id="sub-prov-type"
            v-model="form.provider_type"
            :disabled="Boolean(provider)"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg disabled:opacity-60"
            @change="onTypeChange"
          >
            <option
              v-for="(label, key) in SUBTITLE_PROVIDER_LABELS"
              :key="key"
              :value="key"
            >
              {{ label }}
            </option>
          </select>
        </div>
      </div>

      <div class="grid gap-3 sm:grid-cols-3">
        <div class="space-y-1 sm:col-span-2">
          <label for="sub-prov-url" class="block micro-label">Base URL (HTTPS)</label>
          <input
            id="sub-prov-url"
            v-model="form.base_url"
            type="url"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 font-mono text-base sm:text-sm text-fg"
          />
        </div>
        <div class="space-y-1">
          <label for="sub-prov-prio" class="block micro-label">Priority</label>
          <input
            id="sub-prov-prio"
            v-model.number="form.priority"
            type="number"
            min="0"
            max="10000"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg"
          />
        </div>
      </div>

      <div v-if="needsApiKey" class="space-y-1">
        <div class="flex items-center justify-between gap-2">
          <label for="sub-prov-key" class="block micro-label">
            API Key{{ provider?.has_api_key ? ' (leave blank to keep stored)' : '' }}
          </label>
          <label
            v-if="provider?.has_api_key"
            class="inline-flex items-center gap-1.5 text-[11px] text-muted cursor-pointer"
          >
            <input
              v-model="form.clear_api_key"
              type="checkbox"
              class="rounded border-border"
              @change="form.clear_api_key && (form.api_key = '')"
            />
            <span>Clear stored key</span>
          </label>
        </div>
        <input
          id="sub-prov-key"
          v-model="form.api_key"
          type="password"
          :disabled="form.clear_api_key"
          autocomplete="new-password"
          class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg disabled:opacity-50"
        />
      </div>

      <div v-if="supportsLogin" class="grid gap-3 sm:grid-cols-2">
        <div class="space-y-1">
          <label for="sub-prov-user" class="block micro-label">Username (optional JWT login)</label>
          <input
            id="sub-prov-user"
            v-model="form.username"
            type="text"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg"
          />
        </div>
        <div class="space-y-1">
          <div class="flex items-center justify-between gap-2">
            <label for="sub-prov-pw" class="block micro-label">
              Password{{ provider?.has_password ? ' (stored)' : '' }}
            </label>
            <label
              v-if="provider?.has_password"
              class="inline-flex items-center gap-1.5 text-[11px] text-muted cursor-pointer"
            >
              <input
                v-model="form.clear_password"
                type="checkbox"
                class="rounded border-border"
                @change="form.clear_password && (form.password = '')"
              />
              <span>Clear stored password</span>
            </label>
          </div>
          <input
            id="sub-prov-pw"
            v-model="form.password"
            type="password"
            :disabled="form.clear_password"
            autocomplete="new-password"
            class="h-10 sm:h-9 w-full rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg disabled:opacity-50"
          />
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-4 pt-1">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.enabled" type="checkbox" class="rounded border-border" />
          <span>Enabled</span>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-muted cursor-pointer">
          <input v-model="form.allow_insecure_tls" type="checkbox" class="rounded border-border" />
          <span>Allow insecure TLS</span>
        </label>
      </div>

      <div
        v-if="testResult"
        role="status"
        class="rounded-ui border px-3 py-2 text-xs"
        :class="
          testResult.ok
            ? 'border-ok/40 bg-ok-soft text-ok'
            : 'border-err/40 bg-err-soft text-err'
        "
      >
        {{ testResult.message }}
      </div>
    </div>

    <template #footer>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <button
          type="button"
          :disabled="saving || testing"
          class="inline-flex h-9 items-center gap-1.5 rounded-ui border border-border bg-bg px-3 text-xs font-medium text-fg hover:border-border-strong cursor-pointer disabled:opacity-50"
          @click="runTest"
        >
          <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
          <PlugZap v-else class="h-3.5 w-3.5" />
          <span>Test Connection</span>
        </button>
        <div class="flex items-center gap-2">
          <button
            type="button"
            :disabled="saving"
            class="h-9 rounded-ui border border-border bg-bg px-3.5 text-xs font-medium text-fg cursor-pointer"
            @click="emit('close')"
          >
            Cancel
          </button>
          <button
            type="button"
            :disabled="saving"
            class="inline-flex h-9 items-center gap-1.5 rounded-ui bg-accent px-4 text-xs font-semibold text-accent-fg cursor-pointer disabled:opacity-50"
            @click="submit"
          >
            <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
            <span>Save Provider</span>
          </button>
        </div>
      </div>
    </template>
  </ArchitecturalModal>
</template>

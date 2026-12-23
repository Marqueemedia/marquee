<script setup lang="ts">
/**
 * Modal for configuring personal TheTVDB v4 credentials and custom API mirror URL.
 *
 * Allows administrators to save or clear an encrypted TVDB API key and optional Subscriber PIN,
 * optionally switch default episode ordering to `tvdb_aired`, and test connectivity before saving.
 */
import { computed, ref, watch } from 'vue';
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Eye,
  EyeOff,
  FlaskConical,
  Loader2,
  Trash2,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { testTvdb } from '@/api/settings';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  open: boolean;
  hasTvdbKey: boolean;
  hasTvdbPin: boolean;
  initialBaseUrl: string;
  currentDefaultOrdering: string;
  relayActive: boolean;
  saving: boolean;
  saveError?: string;
}>();

const emit = defineEmits<{
  close: [];
  save: [payload: { apiKey: string; pin: string; baseUrl: string; setDefaultTvdbOrdering: boolean }];
  requestClearKey: [];
  requestClearPin: [];
}>();

const apiKeyDraft = ref('');
const pinDraft = ref('');
const baseUrlDraft = ref('');
const showKey = ref(false);
const showPin = ref(false);
const showMirror = ref(false);
const setDefaultTvdbOrdering = ref(false);
const testing = ref(false);
const testFeedback = ref('');
const testError = ref('');

const showOrderingPrompt = computed(
  () =>
    props.currentDefaultOrdering === 'tmdb_aired' &&
    Boolean(apiKeyDraft.value.trim() || baseUrlDraft.value.trim() || props.hasTvdbKey),
);

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      apiKeyDraft.value = '';
      pinDraft.value = '';
      baseUrlDraft.value = props.initialBaseUrl || '';
      showKey.value = false;
      showPin.value = false;
      showMirror.value = Boolean(props.initialBaseUrl?.trim());
      setDefaultTvdbOrdering.value = props.currentDefaultOrdering === 'tmdb_aired';
      testFeedback.value = '';
      testError.value = '';
    }
  },
  { immediate: true },
);

async function handleTest(): Promise<void> {
  testing.value = true;
  testFeedback.value = '';
  testError.value = '';
  try {
    const res = await testTvdb({
      api_key: apiKeyDraft.value.trim() || null,
      pin: pinDraft.value.trim() || null,
      base_url: baseUrlDraft.value.trim() || null,
    });
    testFeedback.value = `TheTVDB connection verified (${res.mode}, ${res.latency_ms}ms).`;
  } catch (err) {
    testError.value = err instanceof ApiClientError ? err.message : 'TheTVDB test failed.';
  } finally {
    testing.value = false;
  }
}

function handleSubmit(): void {
  emit('save', {
    apiKey: apiKeyDraft.value.trim(),
    pin: pinDraft.value.trim(),
    baseUrl: baseUrlDraft.value.trim(),
    setDefaultTvdbOrdering: showOrderingPrompt.value && setDefaultTvdbOrdering.value,
  });
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Configure TheTVDB"
    subtitle="Primary metadata and episode authority for TV Series and Anime (TheTVDB v4 API)."
    size="md"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="tvdb-config-form" class="space-y-4" @submit.prevent="handleSubmit">
      <div
        v-if="relayActive && !hasTvdbKey && !baseUrlDraft.trim()"
        class="rounded-ui border border-ok/35 bg-ok-soft px-3 py-2 text-xs text-ok"
      >
        Built-in <strong>Marquee Metadata Relay</strong> is already active for TheTVDB. Adding a personal API key is optional and overrides the relay for this instance.
      </div>

      <div class="space-y-1">
        <div class="flex items-center justify-between gap-2">
          <label for="modal-tvdb-key" class="micro-label">
            TheTVDB v4 API Key
            <span v-if="hasTvdbKey" class="text-ok ml-1">(Configured)</span>
          </label>
          <button
            v-if="hasTvdbKey"
            type="button"
            class="text-[11px] font-mono text-err hover:underline inline-flex items-center gap-1 cursor-pointer"
            :disabled="saving"
            @click="emit('requestClearKey')"
          >
            <Trash2 class="h-3 w-3" />
            <span>Clear Key</span>
          </button>
        </div>
        <div class="relative flex items-center">
          <input
            id="modal-tvdb-key"
            v-model="apiKeyDraft"
            :type="showKey ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm pr-10"
            :placeholder="hasTvdbKey ? '•••••••• (saved — leave blank to keep)' : 'Enter TheTVDB v4 API key'"
            autocomplete="new-password"
          />
          <button
            type="button"
            class="absolute right-1.5 flex h-8 w-8 items-center justify-center text-muted hover:text-fg cursor-pointer"
            :aria-label="showKey ? 'Hide key' : 'Show key'"
            :aria-pressed="showKey"
            @click="showKey = !showKey"
          >
            <EyeOff v-if="showKey" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
        <span class="block text-[11px] text-muted">
          Encrypted at rest and never returned in plaintext.
          <a
            href="https://thetvdb.com/dashboard/account/apikeys"
            target="_blank"
            rel="noopener noreferrer"
            class="inline-flex items-center gap-0.5 text-accent hover:underline ml-1"
          >
            Get a TVDB v4 key
            <ExternalLink class="h-3 w-3" />
          </a>
        </span>
      </div>

      <div class="space-y-1">
        <div class="flex items-center justify-between gap-2">
          <label for="modal-tvdb-pin" class="micro-label">
            Subscriber PIN (optional)
            <span v-if="hasTvdbPin" class="text-ok ml-1">(Configured)</span>
          </label>
          <button
            v-if="hasTvdbPin"
            type="button"
            class="text-[11px] font-mono text-err hover:underline inline-flex items-center gap-1 cursor-pointer"
            :disabled="saving"
            @click="emit('requestClearPin')"
          >
            <Trash2 class="h-3 w-3" />
            <span>Clear PIN</span>
          </button>
        </div>
        <div class="relative flex items-center">
          <input
            id="modal-tvdb-pin"
            v-model="pinDraft"
            :type="showPin ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm pr-10"
            :placeholder="hasTvdbPin ? '•••••••• (saved — leave blank to keep)' : 'Only needed for user-supported TVDB keys'"
            autocomplete="new-password"
          />
          <button
            type="button"
            class="absolute right-1.5 flex h-8 w-8 items-center justify-center text-muted hover:text-fg cursor-pointer"
            :aria-label="showPin ? 'Hide PIN' : 'Show PIN'"
            :aria-pressed="showPin"
            @click="showPin = !showPin"
          >
            <EyeOff v-if="showPin" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
      </div>

      <label
        v-if="showOrderingPrompt"
        class="flex items-start gap-2 rounded-ui border border-border bg-bg p-2.5 text-xs text-fg cursor-pointer"
      >
        <input
          v-model="setDefaultTvdbOrdering"
          type="checkbox"
          class="mt-0.5 accent-[var(--accent)]"
        />
        <span>
          Set <strong>Default Episode Ordering</strong> for new TV Series &amp; Anime to
          <code class="font-mono">TVDB Aired</code>
        </span>
      </label>

      <!-- Collapsible Custom Mirror URL -->
      <div class="border border-border rounded-ui bg-bg">
        <button
          type="button"
          class="w-full px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs font-mono text-muted hover:text-fg cursor-pointer"
          :aria-expanded="showMirror"
          @click="showMirror = !showMirror"
        >
          <span class="inline-flex items-center gap-1.5">
            <ChevronDown v-if="showMirror" class="h-3.5 w-3.5" />
            <ChevronRight v-else class="h-3.5 w-3.5" />
            <span>ADVANCED API MIRROR</span>
          </span>
          <span>{{ baseUrlDraft.trim() ? 'Custom mirror' : 'Default endpoint' }}</span>
        </button>
        <div v-if="showMirror" class="px-3 pb-3 pt-2 border-t border-border space-y-1">
          <label for="modal-tvdb-base-url" class="micro-label block">
            Custom TVDB Base URL / Self-Hosted Relay (optional)
          </label>
          <input
            id="modal-tvdb-base-url"
            v-model="baseUrlDraft"
            type="url"
            class="field font-mono text-base sm:text-sm"
            placeholder="https://api4.thetvdb.com/v4"
          />
          <p class="text-[11px] text-muted">
            Pointing to a self-hosted Marquee relay (e.g. <code class="font-mono">https://relay.example.com/v4</code>) works without a local API key.
          </p>
        </div>
      </div>

      <div
        v-if="testFeedback"
        class="flex items-center gap-2 rounded-ui border border-ok/40 bg-ok-soft px-3 py-2 text-xs font-mono text-ok"
        role="status"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0" />
        <span>{{ testFeedback }}</span>
      </div>
      <p v-if="testError" class="alert alert-err" role="alert">{{ testError }}</p>
      <p v-if="saveError" class="alert alert-err" role="alert">{{ saveError }}</p>
    </form>

    <template #footer>
      <button
        type="button"
        class="btn btn-sm mr-auto"
        :disabled="testing || saving"
        @click="handleTest"
      >
        <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
        <FlaskConical v-else class="h-3.5 w-3.5" />
        <span>{{ testing ? 'Testing…' : 'Test TVDB' }}</span>
      </button>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">
        Cancel
      </button>
      <button type="submit" form="tvdb-config-form" class="btn btn-primary" :disabled="saving">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <span>{{ saving ? 'Saving…' : 'Save TVDB' }}</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>

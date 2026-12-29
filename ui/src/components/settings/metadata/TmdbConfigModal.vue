<script setup lang="ts">
/**
 * Modal for configuring personal TMDB credentials and custom API mirror URL.
 *
 * Allows administrators to save or clear an encrypted TMDB v3 API key or v4 Bearer token,
 * configure a self-hosted keyless mirror URL, and verify connectivity before saving.
 */
import { ref, watch } from 'vue';
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Eye,
  EyeOff,
  FlaskConical,
  Loader2,
  Trash2,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { testTmdb } from '@/api/settings';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  open: boolean;
  hasTmdbKey: boolean;
  initialBaseUrl: string;
  relayActive?: boolean;
  saving: boolean;
  saveError?: string;
}>();

const emit = defineEmits<{
  close: [];
  save: [payload: { apiKey: string; baseUrl: string }];
  requestClearKey: [];
}>();

const apiKeyDraft = ref('');
const baseUrlDraft = ref('');
const showKey = ref(false);
const showMirror = ref(false);
const testing = ref(false);
const testFeedback = ref('');
const testError = ref('');

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      apiKeyDraft.value = '';
      baseUrlDraft.value = props.initialBaseUrl || '';
      showKey.value = false;
      showMirror.value = Boolean(props.initialBaseUrl?.trim());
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
    const res = await testTmdb({
      api_key: apiKeyDraft.value.trim() || null,
      base_url: baseUrlDraft.value.trim() || null,
    });
    testFeedback.value = `TMDB connection verified (${res.token_type}, ${res.latency_ms}ms).`;
  } catch (err) {
    testError.value = err instanceof ApiClientError ? err.message : 'TMDB test failed.';
  } finally {
    testing.value = false;
  }
}

function handleSubmit(): void {
  emit('save', {
    apiKey: apiKeyDraft.value.trim(),
    baseUrl: baseUrlDraft.value.trim(),
  });
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Configure TMDB"
    subtitle="Primary metadata provider for posters, collections, cast & crew, and catalog search."
    size="md"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="tmdb-config-form" class="space-y-4" @submit.prevent="handleSubmit">
      <div
        v-if="relayActive && !hasTmdbKey && !baseUrlDraft.trim()"
        class="rounded-ui border border-ok/35 bg-ok-soft px-3 py-2 text-xs text-ok"
      >
        Built-in <strong>Marquee Metadata Relay</strong> is already active for TMDB. Adding a personal API key is optional and overrides the relay for this instance.
      </div>
      <div class="space-y-1">
        <div class="flex items-center justify-between gap-2">
          <label for="modal-tmdb-key" class="micro-label">
            TMDB API Key / Read Token
            <span v-if="hasTmdbKey" class="text-ok ml-1">(Configured)</span>
          </label>
          <button
            v-if="hasTmdbKey"
            type="button"
            class="text-[11px] font-mono text-err hover:underline inline-flex items-center gap-1 cursor-pointer"
            :disabled="saving"
            @click="emit('requestClearKey')"
          >
            <Trash2 class="h-3 w-3" />
            <span>Clear</span>
          </button>
        </div>
        <div class="relative flex items-center">
          <input
            id="modal-tmdb-key"
            v-model="apiKeyDraft"
            :type="showKey ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm pr-10"
            :placeholder="hasTmdbKey ? '•••••••• (leave blank to keep)' : 'Enter TMDB v3 key or v4 read token'"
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
          Encrypted at rest and never returned in plaintext. Supports both TMDB v3 API keys and v4 Bearer tokens.
        </span>
      </div>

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
          <label for="modal-tmdb-base-url" class="micro-label block">
            Custom TMDB Base URL (optional)
          </label>
          <input
            id="modal-tmdb-base-url"
            v-model="baseUrlDraft"
            type="url"
            class="field font-mono text-base sm:text-sm"
            placeholder="https://api.themoviedb.org/3"
          />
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
        <span>{{ testing ? 'Testing…' : 'Test TMDB' }}</span>
      </button>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">
        Cancel
      </button>
      <button type="submit" form="tmdb-config-form" class="btn btn-primary" :disabled="saving">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <span>{{ saving ? 'Saving…' : 'Save TMDB' }}</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>

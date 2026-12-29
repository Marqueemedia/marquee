<script setup lang="ts">
import { computed, onUnmounted, reactive, ref, watch } from 'vue';
import { CheckCircle2, FlaskConical, Loader2, Pencil, Plus, RefreshCw, Save } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  saveProwlarrConfig,
  syncProwlarr,
  testProwlarr,
  type ProwlarrConfigResponse,
} from '@/api/acquisition';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';

const props = defineProps<{
  config: ProwlarrConfigResponse | null;
  loadError?: string;
}>();

const emit = defineEmits<{
  'update:config': [value: ProwlarrConfigResponse];
  feedback: [message: string];
  error: [message: string];
}>();

const modalOpen = ref(false);
const saving = ref(false);
const testing = ref(false);
const syncing = ref(false);
const modalError = ref('');
const modalFeedback = ref('');
let testController: AbortController | null = null;
let testSeq = 0;

function abortPendingTest(): void {
  testSeq += 1;
  testController?.abort();
  testController = null;
  testing.value = false;
}

watch(modalOpen, (isOpen) => {
  if (!isOpen) abortPendingTest();
});
onUnmounted(() => abortPendingTest());

const form = reactive({
  base_url: 'http://prowlarr:9696',
  api_key: '',
  sync_indexers: true,
  sync_download_clients: false,
  tag_filter: '',
});

const configured = computed(() =>
  Boolean(props.config?.has_api_key || props.config?.base_url?.trim()),
);

function openModal(): void {
  if (props.config) {
    form.base_url = props.config.base_url || 'http://prowlarr:9696';
    form.sync_indexers = props.config.sync_indexers;
    form.sync_download_clients = props.config.sync_download_clients;
    form.tag_filter = props.config.tag_filter || '';
  } else {
    form.base_url = 'http://prowlarr:9696';
    form.sync_indexers = true;
    form.sync_download_clients = false;
    form.tag_filter = '';
  }
  form.api_key = '';
  modalError.value = '';
  modalFeedback.value = '';
  modalOpen.value = true;
}

async function handleSave(): Promise<void> {
  if (saving.value) return;
  saving.value = true;
  modalError.value = '';
  modalFeedback.value = '';
  emit('error', '');
  emit('feedback', '');
  try {
    const saved = await saveProwlarrConfig({
      base_url: form.base_url.trim(),
      api_key: form.api_key.trim() || null,
      sync_indexers: form.sync_indexers,
      sync_download_clients: form.sync_download_clients,
      tag_filter: form.tag_filter.trim(),
    });
    emit('update:config', saved);
    form.api_key = '';
    modalOpen.value = false;
    emit('feedback', 'Saved Prowlarr configuration.');
  } catch (err) {
    modalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to save Prowlarr configuration.';
  } finally {
    saving.value = false;
  }
}

async function handleTest(useDraft = false): Promise<void> {
  abortPendingTest();
  const seq = testSeq;
  const controller = new AbortController();
  testController = controller;
  testing.value = true;
  if (useDraft) {
    modalError.value = '';
    modalFeedback.value = '';
  } else {
    emit('error', '');
    emit('feedback', '');
  }
  try {
    const res = await testProwlarr(
      useDraft
        ? { base_url: form.base_url.trim() || null, api_key: form.api_key.trim() || null }
        : { base_url: props.config?.base_url?.trim() || null, api_key: null },
      controller.signal,
    );
    if (seq !== testSeq || (useDraft && !modalOpen.value)) return;
    const msg = `Connected to ${res.app_name || 'Prowlarr'} ${res.version || ''} (${res.indexer_count} indexers, ${res.download_client_count} download clients).`;
    if (useDraft) modalFeedback.value = msg;
    else emit('feedback', msg);
  } catch (err) {
    if (seq !== testSeq || controller.signal.aborted) return;
    const msg = err instanceof ApiClientError ? err.message : 'Prowlarr connection test failed.';
    if (useDraft) modalError.value = msg;
    else emit('error', msg);
  } finally {
    if (seq === testSeq) {
      testController = null;
      testing.value = false;
    }
  }
}

async function handleSync(): Promise<void> {
  syncing.value = true;
  emit('error', '');
  emit('feedback', '');
  try {
    const res = await syncProwlarr({
      sync_indexers: props.config?.sync_indexers ?? true,
      sync_download_clients: props.config?.sync_download_clients ?? false,
    });
    emit('feedback', `Prowlarr sync queued (job #${res.job_id}).`);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Prowlarr sync failed.');
  } finally {
    syncing.value = false;
  }
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-xs text-muted">
        Connect Prowlarr to import and keep your Torznab/Newznab indexers (and optionally download clients) synced into Marquee.
      </p>
      <button type="button" class="btn btn-primary shrink-0" @click="openModal">
        <Pencil v-if="configured" class="h-3.5 w-3.5" />
        <Plus v-else class="h-3.5 w-3.5" />
        <span>{{ configured ? 'Edit Prowlarr' : 'Add Prowlarr' }}</span>
      </button>
    </div>

    <p v-if="loadError && !configured" class="alert alert-err text-xs" role="alert">
      {{ loadError }}
    </p>
    <div
      v-else-if="!configured"
      class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
    >
      No Prowlarr service configured yet.
    </div>

    <div v-else class="border border-border rounded-ui bg-card">
      <div class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-3 min-w-0">
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <span class="text-sm font-semibold text-fg">Prowlarr</span>
            <span
              v-if="config?.has_api_key"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-ok-soft text-ok rounded-chip"
            >
              API Key Saved
            </span>
            <span
              v-else
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-warn-soft text-warn rounded-chip"
            >
              API Key Missing
            </span>
            <span
              v-if="config?.sync_indexers"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-muted rounded-chip"
            >
              Indexers
            </span>
            <span
              v-if="config?.sync_download_clients"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-muted rounded-chip"
            >
              Download Clients
            </span>
            <span
              v-if="config?.tag_filter"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip"
            >
              Tag: {{ config.tag_filter }}
            </span>
          </div>
          <div class="font-mono text-xs text-muted break-all">{{ config?.base_url }}</div>
          <div class="font-mono text-[11px] text-muted">
            {{ config?.last_synced_at ? `Last synced ${formatRelative(config.last_synced_at)}` : 'Not synced yet' }}
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-1.5 shrink-0">
          <button type="button" class="btn btn-sm" :disabled="testing || syncing" @click="handleTest(false)">
            <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
            <FlaskConical v-else class="h-3.5 w-3.5" />
            <span>Test</span>
          </button>
          <button
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="syncing || testing || !config?.has_api_key"
            @click="handleSync"
          >
            <Loader2 v-if="syncing" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span>Sync Now</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            aria-label="Edit Prowlarr settings"
            title="Edit Prowlarr settings"
            @click="openModal"
          >
            <Pencil class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <ArchitecturalModal
      :open="modalOpen"
      :title="configured ? 'Edit Prowlarr Sync' : 'Add Prowlarr Sync'"
      size="md"
      :busy="saving"
      @close="modalOpen = false"
    >
      <form id="prowlarr-form" class="space-y-3" @submit.prevent="handleSave">
        <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>
        <div
          v-if="modalFeedback"
          class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
          role="status"
        >
          <CheckCircle2 class="h-3.5 w-3.5 shrink-0" />
          <span>{{ modalFeedback }}</span>
        </div>
        <label class="block space-y-1">
          <span class="micro-label">Prowlarr Base URL</span>
          <input
            v-model="form.base_url"
            type="url"
            placeholder="http://prowlarr:9696"
            class="field font-mono text-base sm:text-sm"
            required
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">
            API Key {{ config?.has_api_key ? '(leave blank to keep saved)' : '' }}
          </span>
          <input
            v-model="form.api_key"
            type="password"
            autocomplete="new-password"
            :placeholder="config?.has_api_key ? '••••••••' : 'Enter Prowlarr API key'"
            class="field font-mono text-base sm:text-sm"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Tag Filter (optional)</span>
          <input
            v-model="form.tag_filter"
            type="text"
            placeholder="e.g. marquee"
            class="field font-mono text-base sm:text-sm"
          />
        </label>
        <div class="flex flex-wrap gap-4 pt-1">
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.sync_indexers" type="checkbox" class="accent-[var(--accent)]" />
            <span>Sync Indexers</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.sync_download_clients" type="checkbox" class="accent-[var(--accent)]" />
            <span>Sync Download Clients</span>
          </label>
        </div>
      </form>
      <template #footer>
        <button
          type="button"
          class="btn mr-auto"
          :disabled="testing || saving"
          @click="handleTest(true)"
        >
          <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
          <FlaskConical v-else class="h-3.5 w-3.5" />
          <span>Test</span>
        </button>
        <button type="button" class="btn" :disabled="saving" @click="modalOpen = false">Cancel</button>
        <button type="submit" form="prowlarr-form" class="btn btn-primary" :disabled="saving">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save</span>
        </button>
      </template>
    </ArchitecturalModal>
  </section>
</template>

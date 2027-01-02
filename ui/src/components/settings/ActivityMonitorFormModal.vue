<script setup lang="ts">
/**
 * Create/edit modal for Tracearr and Tautulli streaming activity monitors.
 *
 * Uses `ACTIVITY_MONITOR_PROVIDER_LIST` descriptors for target-driven defaults and hints,
 * supports connection testing prior to saving, and clears sensitive token drafts on close/unmount.
 */
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import { CheckCircle2, Eye, EyeOff, FlaskConical, Loader2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createActivityMonitor,
  testUnsavedActivityMonitor,
  updateActivityMonitor,
  type ActivityMonitorResponse,
  type ActivityMonitorType,
  type MonitorConnectionTestResult,
} from '@/api/activity';
import { ApiClientError } from '@/lib/api';
import {
  ACTIVITY_MONITOR_PROVIDER_LIST,
  ACTIVITY_MONITOR_PROVIDERS,
} from '@/lib/integrationDescriptors';

const props = defineProps<{
  open: boolean;
  editing: ActivityMonitorResponse | null;
}>();

const emit = defineEmits<{
  close: [];
  saved: [message: string];
}>();

const form = reactive({
  name: '',
  monitor_type: 'tracearr' as ActivityMonitorType,
  base_url: '',
  api_token: '',
  allow_insecure_tls: false,
  enabled: true,
});

const showToken = ref(false);
const saving = ref(false);
const testing = ref(false);
const error = ref('');
const testResult = ref<MonitorConnectionTestResult | null>(null);
let modalSession = 0;

const descriptor = computed(() => ACTIVITY_MONITOR_PROVIDERS[form.monitor_type]);
const isEdit = computed(() => props.editing !== null);

const originChanged = computed(() => {
  if (!props.editing) return false;
  try {
    return new URL(props.editing.base_url).origin !== new URL(form.base_url.trim()).origin;
  } catch {
    return false;
  }
});

function clearSensitive(): void {
  form.api_token = '';
  showToken.value = false;
}

function resetFromProps(): void {
  error.value = '';
  testResult.value = null;
  clearSensitive();
  if (props.editing) {
    form.name = props.editing.name;
    form.monitor_type = props.editing.monitor_type;
    form.base_url = props.editing.base_url;
    form.allow_insecure_tls = props.editing.allow_insecure_tls;
    form.enabled = props.editing.enabled;
  } else {
    form.monitor_type = 'tracearr';
    form.name = ACTIVITY_MONITOR_PROVIDERS.tracearr.defaultName;
    form.base_url = '';
    form.allow_insecure_tls = false;
    form.enabled = true;
  }
}

function selectProvider(type: ActivityMonitorType): void {
  const prevDefault = ACTIVITY_MONITOR_PROVIDERS[form.monitor_type].defaultName;
  form.monitor_type = type;
  if (!isEdit.value && (!form.name.trim() || form.name.trim() === prevDefault)) {
    form.name = ACTIVITY_MONITOR_PROVIDERS[type].defaultName;
  }
  testResult.value = null;
  error.value = '';
}

function buildPayload() {
  return {
    id: props.editing ? String(props.editing.id) : null,
    name: form.name.trim(),
    monitor_type: form.monitor_type,
    base_url: form.base_url.trim(),
    api_token: form.api_token.trim() ? form.api_token.trim() : null,
    allow_insecure_tls: form.allow_insecure_tls,
    enabled: form.enabled,
  };
}

async function handleTest(): Promise<void> {
  error.value = '';
  testResult.value = null;
  if (!form.base_url.trim()) {
    error.value = 'Enter a base URL before testing.';
    return;
  }
  const session = modalSession;
  testing.value = true;
  try {
    const res = await testUnsavedActivityMonitor(buildPayload());
    if (session !== modalSession) return;
    testResult.value = res;
  } catch (err) {
    if (session !== modalSession) return;
    error.value = err instanceof ApiClientError ? err.message : 'Connection test failed.';
  } finally {
    if (session === modalSession) testing.value = false;
  }
}

async function handleSave(): Promise<void> {
  error.value = '';
  if (!form.name.trim()) {
    error.value = 'Monitor name is required.';
    return;
  }
  if (!form.base_url.trim()) {
    error.value = 'Base URL is required.';
    return;
  }
  if (!isEdit.value && !form.api_token.trim()) {
    error.value = 'API token is required.';
    return;
  }
  if (isEdit.value && originChanged.value && !form.api_token.trim()) {
    error.value = 'Changing the server URL origin requires entering a new API token.';
    return;
  }
  const session = modalSession;
  saving.value = true;
  try {
    if (props.editing) {
      await updateActivityMonitor(String(props.editing.id), buildPayload());
      if (session !== modalSession) return;
      emit('saved', `Updated "${form.name.trim()}".`);
    } else {
      await createActivityMonitor(buildPayload());
      if (session !== modalSession) return;
      emit('saved', `Connected "${form.name.trim()}".`);
    }
    clearSensitive();
  } catch (err) {
    if (session !== modalSession) return;
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save activity monitor.';
  } finally {
    if (session === modalSession) saving.value = false;
  }
}

watch(
  () => props.open,
  (isOpen) => {
    modalSession += 1;
    testing.value = false;
    if (isOpen) {
      resetFromProps();
    } else {
      clearSensitive();
    }
  },
  { immediate: true },
);

onBeforeUnmount(() => {
  clearSensitive();
});
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="isEdit ? 'Edit Activity Monitor' : 'Add Activity Monitor'"
    subtitle="Connect Tracearr or Tautulli to unlock live Streaming activity and stream control."
    size="md"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="activity-monitor-form" class="space-y-4" @submit.prevent="handleSave">
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
        <button
          v-for="p in ACTIVITY_MONITOR_PROVIDER_LIST"
          :key="p.type"
          type="button"
          :disabled="isEdit"
          class="rounded-ui border p-3 text-left transition-colors cursor-pointer disabled:opacity-60 disabled:cursor-not-allowed"
          :class="
            form.monitor_type === p.type
              ? 'border-accent bg-accent-soft/40'
              : 'border-border bg-bg hover:border-border-strong'
          "
          @click="selectProvider(p.type)"
        >
          <div class="text-sm font-medium text-fg">{{ p.label }}</div>
          <div class="mt-0.5 text-[11px] text-muted">
            {{ p.supportsViolations ? 'Multi-server · Violations · Trust' : 'Plex activity · History · Stats' }}
          </div>
        </button>
      </div>

      <p v-if="descriptor.urlHint" class="text-xs text-muted">{{ descriptor.urlHint }}</p>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input
            v-model="form.name"
            type="text"
            maxlength="128"
            class="field text-base sm:text-sm"
            placeholder="Main Tracearr"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Base URL</span>
          <input
            v-model="form.base_url"
            type="url"
            class="field font-mono text-base sm:text-sm"
            :placeholder="descriptor.urlPlaceholder"
          />
        </label>
      </div>

      <label class="block space-y-1">
        <span class="micro-label">{{ descriptor.tokenLabel }}</span>
        <div class="flex items-center gap-1.5">
          <input
            v-model="form.api_token"
            :type="showToken ? 'text' : 'password'"
            autocomplete="off"
            class="field font-mono text-base sm:text-sm flex-1 min-w-0"
            :placeholder="isEdit ? 'Leave blank to keep existing token' : descriptor.tokenPlaceholder"
          />
          <button
            type="button"
            class="btn btn-sm h-10 w-10 sm:h-9 sm:w-9 p-0 justify-center shrink-0"
            :aria-label="showToken ? 'Hide token' : 'Show token'"
            @click="showToken = !showToken"
          >
            <EyeOff v-if="showToken" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
        <span class="block text-[11px] text-muted">{{ descriptor.tokenHint }}</span>
        <span v-if="originChanged" class="block text-[11px] text-warn">
          URL origin changed — enter a new API token to save.
        </span>
      </label>

      <div class="flex flex-wrap items-center gap-4 pt-1">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.enabled" type="checkbox" class="accent-[var(--accent)]" />
          <span>Enabled</span>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.allow_insecure_tls" type="checkbox" class="accent-[var(--accent)]" />
          <span>Allow self-signed / insecure TLS</span>
        </label>
      </div>

      <div
        v-if="testResult"
        class="flex items-start gap-2 rounded-ui border border-ok/40 bg-ok-soft p-3 text-xs text-ok"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0 mt-0.5" />
        <div>
          <div class="font-medium">
            Connected to {{ testResult.server_name }} ({{ testResult.server_version }})
          </div>
          <div v-if="testResult.servers.length > 0" class="mt-0.5 opacity-90">
            {{ testResult.servers.length }} monitored media server(s).
          </div>
        </div>
      </div>

      <p v-if="error" role="alert" class="alert alert-err">{{ error }}</p>
    </form>

    <template #footer>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="testing || saving"
          @click="handleTest"
        >
          <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
          <FlaskConical v-else class="h-3.5 w-3.5" />
          <span>Test Connection</span>
        </button>
        <div class="flex items-center gap-2">
          <button type="button" class="btn btn-sm" :disabled="saving" @click="emit('close')">
            Cancel
          </button>
          <button
            type="submit"
            form="activity-monitor-form"
            class="btn btn-sm btn-primary"
            :disabled="saving"
          >
            <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
            <span>{{ isEdit ? 'Save Changes' : 'Add Monitor' }}</span>
          </button>
        </div>
      </div>
    </template>
  </ArchitecturalModal>
</template>

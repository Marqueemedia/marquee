<script setup lang="ts">
/**
 * Outbound SMTP Email transport settings card.
 * Owns loading, saving, credential clearing, and live test-email delivery for `/api/v1/settings/email*`.
 * Shared transport used by Email notification channels, invite emails, and per-requester request emails.
 * Mutations and test delivery require an interactive session with `system.settings` (API keys rejected).
 */
import { onMounted, reactive, ref } from 'vue';
import {
  AlertTriangle,
  CheckCircle2,
  Eye,
  EyeOff,
  FlaskConical,
  Loader2,
  Mail,
  Save,
} from 'lucide-vue-next';
import {
  getEmailSettings,
  putEmailSettings,
  testEmailSettings,
  type EmailSettingsResponse,
  type SmtpEncryption,
  type UpdateEmailSettingsBody,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';

const loading = ref(true);
const saving = ref(false);
const testing = ref(false);
const error = ref('');
const feedback = ref('');
const testResult = ref<{ ok: boolean; message: string; latencyMs: number } | null>(null);

const hasUsername = ref(false);
const hasPassword = ref(false);
const publicUrlConfigured = ref(false);
const clearUsername = ref(false);
const clearPassword = ref(false);
const showPassword = ref(false);
const testRecipient = ref('');

const form = reactive<{
  enabled: boolean;
  host: string;
  port: number;
  encryption: SmtpEncryption;
  from_address: string;
  from_name: string;
  reply_to: string;
  allow_insecure_tls: boolean;
  username: string;
  password: string;
}>({
  enabled: false,
  host: '',
  port: 587,
  encryption: 'start_tls',
  from_address: '',
  from_name: 'Marquee',
  reply_to: '',
  allow_insecure_tls: false,
  username: '',
  password: '',
});

function applyView(v: EmailSettingsResponse): void {
  form.enabled = v.enabled;
  form.host = v.host;
  form.port = v.port;
  form.encryption = v.encryption;
  form.from_address = v.from_address;
  form.from_name = v.from_name || 'Marquee';
  form.reply_to = v.reply_to ?? '';
  form.allow_insecure_tls = v.allow_insecure_tls;
  form.username = '';
  form.password = '';
  hasUsername.value = v.has_username;
  hasPassword.value = v.has_password;
  publicUrlConfigured.value = v.public_url_configured;
  clearUsername.value = false;
  clearPassword.value = false;
  showPassword.value = false;
}

function onEncryptionChange(): void {
  const stdPorts = [25, 465, 587];
  if (!stdPorts.includes(Number(form.port))) return;
  if (form.encryption === 'start_tls') form.port = 587;
  else if (form.encryption === 'implicit_tls') form.port = 465;
  else form.port = 25;
}

function buildPayload(): UpdateEmailSettingsBody {
  const username: string | null = clearUsername.value
    ? ''
    : form.username.trim().length > 0
      ? form.username.trim()
      : null;
  const password: string | null = clearPassword.value
    ? ''
    : form.password.length > 0
      ? form.password
      : null;

  return {
    enabled: form.enabled,
    host: form.host.trim(),
    port: Number(form.port) || 587,
    encryption: form.encryption,
    from_address: form.from_address.trim(),
    from_name: form.from_name.trim() || 'Marquee',
    reply_to: form.reply_to.trim() || null,
    allow_insecure_tls: form.allow_insecure_tls,
    username,
    password,
  };
}

async function load(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const view = await getEmailSettings();
    applyView(view);
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to load SMTP email settings.';
  } finally {
    loading.value = false;
  }
}

async function handleSave(): Promise<void> {
  saving.value = true;
  error.value = '';
  feedback.value = '';
  testResult.value = null;
  try {
    const updated = await putEmailSettings(buildPayload());
    applyView(updated);
    feedback.value = 'Saved outbound SMTP email settings.';
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to save SMTP email settings.';
  } finally {
    saving.value = false;
  }
}

async function handleTest(): Promise<void> {
  if (!testRecipient.value.trim()) {
    error.value = 'Enter a recipient email address to send a test email.';
    return;
  }
  testing.value = true;
  error.value = '';
  feedback.value = '';
  testResult.value = null;
  try {
    const res = await testEmailSettings({
      recipient_email: testRecipient.value.trim(),
      overrides: buildPayload(),
    });
    testResult.value = {
      ok: res.ok,
      message: res.message,
      latencyMs: res.latency_ms,
    };
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to send test email.';
  } finally {
    testing.value = false;
  }
}

onMounted(() => void load());
</script>

<template>
  <section class="border border-border rounded-ui bg-card p-4 space-y-4 min-w-0">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div class="space-y-1 min-w-0">
        <div class="flex flex-wrap items-center gap-2">
          <Mail class="h-4 w-4 text-accent shrink-0" />
          <h2 class="text-sm font-semibold text-fg">Outbound Email (SMTP)</h2>
          <span
            class="px-1.5 py-0.5 font-mono text-[10px] uppercase rounded-chip"
            :class="
              form.enabled
                ? 'bg-ok-soft text-ok'
                : 'bg-obi text-muted border border-border'
            "
          >
            {{ form.enabled ? 'Enabled' : 'Disabled' }}
          </span>
        </div>
        <p class="text-xs text-muted">
          Shared SMTP relay used by Email notification channels, user invitations, and requester updates.
        </p>
      </div>
      <label class="inline-flex items-center gap-2 text-xs font-medium text-fg cursor-pointer select-none">
        <input v-model="form.enabled" type="checkbox" class="rounded border-border" />
        <span>Enable outbound email</span>
      </label>
    </div>

    <div
      v-if="form.enabled && !publicUrlConfigured"
      class="flex items-start gap-2 border border-warn/40 bg-warn-soft text-warn px-3 py-2 rounded-ui text-xs"
      role="status"
    >
      <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
      <span>
        <strong>Public URL</strong> is not set in <strong>Settings &rarr; General</strong>. Invite emails require a configured Public URL to generate clickable links.
      </span>
    </div>

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-6 text-center text-xs font-mono text-muted">
      Loading SMTP settings…
    </div>

    <form v-else class="space-y-4" @submit.prevent="handleSave">
      <div class="grid grid-cols-1 sm:grid-cols-12 gap-3">
        <div class="sm:col-span-5 space-y-1">
          <label class="block text-xs font-medium text-muted" for="smtp-host">SMTP Host</label>
          <input
            id="smtp-host"
            v-model="form.host"
            type="text"
            placeholder="smtp.example.com"
            autocomplete="off"
            class="field w-full text-base sm:text-sm"
          />
        </div>
        <div class="sm:col-span-3 space-y-1">
          <label class="block text-xs font-medium text-muted" for="smtp-port">Port</label>
          <input
            id="smtp-port"
            v-model.number="form.port"
            type="number"
            min="1"
            max="65535"
            class="field w-full text-base sm:text-sm"
          />
        </div>
        <div class="sm:col-span-4 space-y-1">
          <label class="block text-xs font-medium text-muted" for="smtp-encryption">Encryption</label>
          <select
            id="smtp-encryption"
            v-model="form.encryption"
            class="field w-full text-base sm:text-sm"
            @change="onEncryptionChange"
          >
            <option value="start_tls">STARTTLS (587)</option>
            <option value="implicit_tls">Implicit TLS / SMTPS (465)</option>
            <option value="none">None (Plaintext)</option>
          </select>
        </div>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <div class="space-y-1">
          <label class="block text-xs font-medium text-muted" for="smtp-from-address">From Address</label>
          <input
            id="smtp-from-address"
            v-model="form.from_address"
            type="email"
            placeholder="marquee@example.com"
            autocomplete="off"
            class="field w-full text-base sm:text-sm"
          />
        </div>
        <div class="space-y-1">
          <label class="block text-xs font-medium text-muted" for="smtp-from-name">From Name</label>
          <input
            id="smtp-from-name"
            v-model="form.from_name"
            type="text"
            placeholder="Marquee"
            autocomplete="off"
            class="field w-full text-base sm:text-sm"
          />
        </div>
        <div class="space-y-1">
          <label class="block text-xs font-medium text-muted" for="smtp-reply-to">Reply-To (optional)</label>
          <input
            id="smtp-reply-to"
            v-model="form.reply_to"
            type="email"
            placeholder="admin@example.com"
            autocomplete="off"
            class="field w-full text-base sm:text-sm"
          />
        </div>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div class="space-y-1">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <label class="block text-xs font-medium text-muted" for="smtp-username">
              SMTP Username (optional)
            </label>
            <label
              v-if="hasUsername"
              class="inline-flex items-center gap-1 text-[11px] text-muted cursor-pointer"
            >
              <input v-model="clearUsername" type="checkbox" class="rounded border-border" />
              <span>Clear saved</span>
            </label>
          </div>
          <input
            id="smtp-username"
            v-model="form.username"
            type="text"
            :disabled="clearUsername"
            :placeholder="hasUsername ? 'Saved — leave blank to keep' : 'SMTP username'"
            autocomplete="off"
            class="field w-full text-base sm:text-sm"
          />
        </div>
        <div class="space-y-1">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <label class="block text-xs font-medium text-muted" for="smtp-password">
              SMTP Password (optional)
            </label>
            <label
              v-if="hasPassword"
              class="inline-flex items-center gap-1 text-[11px] text-muted cursor-pointer"
            >
              <input v-model="clearPassword" type="checkbox" class="rounded border-border" />
              <span>Clear saved</span>
            </label>
          </div>
          <div class="relative">
            <input
              id="smtp-password"
              v-model="form.password"
              :type="showPassword ? 'text' : 'password'"
              :disabled="clearPassword"
              :placeholder="hasPassword ? 'Saved — leave blank to keep' : 'SMTP password or app password'"
              autocomplete="new-password"
              class="field w-full pr-10 text-base sm:text-sm"
            />
            <button
              type="button"
              class="absolute right-1.5 top-1/2 -translate-y-1/2 p-1.5 text-muted hover:text-fg disabled:opacity-40"
              :disabled="clearPassword"
              :aria-label="showPassword ? 'Hide SMTP password' : 'Show SMTP password'"
              :aria-pressed="showPassword"
              :title="showPassword ? 'Hide password' : 'Show password'"
              @click="showPassword = !showPassword"
            >
              <EyeOff v-if="showPassword" class="h-4 w-4" />
              <Eye v-else class="h-4 w-4" />
            </button>
          </div>
        </div>
      </div>

      <label class="inline-flex items-center gap-2 text-xs text-muted cursor-pointer select-none">
        <input v-model="form.allow_insecure_tls" type="checkbox" class="rounded border-border" />
        <span>Allow self-signed / invalid TLS certificates (LAN relays only)</span>
      </label>

      <div class="pt-2 border-t border-border flex flex-col lg:flex-row lg:items-center justify-between gap-3">
        <div class="flex flex-col sm:flex-row items-stretch sm:items-center gap-2 min-w-0 flex-1">
          <input
            v-model="testRecipient"
            type="email"
            placeholder="test@example.com"
            aria-label="Test email recipient"
            class="field min-w-0 flex-1 text-base sm:text-sm lg:max-w-xs"
          />
          <button
            type="button"
            class="btn btn-sm shrink-0"
            :disabled="testing || !form.host.trim() || !form.from_address.trim()"
            @click="handleTest"
          >
            <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
            <FlaskConical v-else class="h-3.5 w-3.5" />
            <span>Send Test Email</span>
          </button>
        </div>

        <button type="submit" class="btn btn-primary shrink-0 self-start lg:self-auto" :disabled="saving">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save SMTP Settings</span>
        </button>
      </div>

      <div
        v-if="testResult"
        class="px-3 py-2 rounded-ui text-xs font-mono border break-words"
        :class="
          testResult.ok
            ? 'border-ok/40 bg-ok-soft text-ok'
            : 'border-err/40 bg-err-soft text-err'
        "
        role="status"
      >
        {{ testResult.message }} ({{ testResult.latencyMs }}ms)
      </div>
    </form>
  </section>
</template>

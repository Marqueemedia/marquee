<script setup lang="ts">
/**
 * Descriptor-driven modal for creating, editing, and testing notification channels.
 * Owns local form state, secret visibility toggle, unsaved test execution, and save submission;
 * delegates channel list state and deletion orchestration to `NotificationsSettingsView.vue`.
 */
import { computed, reactive, ref, watch } from 'vue';
import { CheckCircle2, Eye, EyeOff, FlaskConical, Loader2, ShieldAlert } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createNotificationChannel,
  testUnsavedNotificationChannel,
  updateNotificationChannel,
  type NotificationChannelResponse,
  type NotificationChannelType,
  type SaveNotificationChannelBody,
} from '@/api/integrations';
import { ApiClientError } from '@/lib/api';
import {
  NOTIFICATION_CHANNEL_PROVIDER_LIST,
  NOTIFICATION_CHANNEL_PROVIDERS,
} from '@/lib/integrationDescriptors';
import { useAuthStore } from '@/stores/auth';

const props = withDefaults(
  defineProps<{
    open: boolean;
    editing?: NotificationChannelResponse | null;
  }>(),
  { editing: null },
);

const emit = defineEmits<{
  close: [];
  saved: [channel: NotificationChannelResponse];
}>();

const auth = useAuthStore();
const isAdmin = computed(() => Boolean(auth.principal?.roles.includes('Admin')));

const saving = ref(false);
const testingModal = ref(false);
const modalError = ref('');
const modalFeedback = ref('');
const showSecrets = ref(false);
const clearAppriseUrls = ref(false);
const clearAppriseConfigKey = ref(false);

const form = reactive({
  name: '',
  channel_type: 'discord' as NotificationChannelType,
  enabled: true,
  allow_insecure_tls: false,
  on_grab: true,
  on_import: true,
  on_upgrade: true,
  on_rename: false,
  on_delete: false,
  on_download_failed: true,
  on_health_issue: true,
  on_request_pending: false,
  on_request_approved: false,
  on_request_declined: false,
  on_request_available: false,
  url: '',
  username: '',
  chat_id: '',
  priority: '' as string | number,
  apprise_tags: '',
  apprise_format: 'text',
  script_path: '',
  script_args_text: '',
  timeout_secs: '' as string | number,
  recipients_text: '',
  webhook_url: '',
  token: '',
  user_key: '',
  signing_secret: '',
  apprise_urls: '',
  apprise_config_key: '',
});

const descriptor = computed(
  () => NOTIFICATION_CHANNEL_PROVIDERS[form.channel_type] ?? NOTIFICATION_CHANNEL_PROVIDERS.webhook,
);

const blockedByAdminRequirement = computed(
  () => descriptor.value.requiresAdmin && !isAdmin.value,
);

const editFlags = computed(() => ({
  has_webhook_url: Boolean(props.editing?.has_webhook_url),
  has_token: Boolean(props.editing?.has_token),
  has_user_key: Boolean(props.editing?.has_user_key),
  has_signing_secret: Boolean(props.editing?.has_signing_secret),
  has_apprise_urls: Boolean(props.editing?.has_apprise_urls),
  has_apprise_config_key: Boolean(props.editing?.has_apprise_config_key),
}));

watch(
  () => [props.open, props.editing] as const,
  ([isOpen, c]) => {
    if (!isOpen) return;
    modalError.value = '';
    modalFeedback.value = '';
    showSecrets.value = false;
    clearAppriseUrls.value = false;
    clearAppriseConfigKey.value = false;
    if (c) {
      Object.assign(form, {
        name: c.name,
        channel_type: c.channel_type,
        enabled: c.enabled,
        allow_insecure_tls: c.allow_insecure_tls,
        on_grab: c.on_grab,
        on_import: c.on_import,
        on_upgrade: c.on_upgrade,
        on_rename: c.on_rename,
        on_delete: c.on_delete,
        on_download_failed: c.on_download_failed,
        on_health_issue: c.on_health_issue,
        on_request_pending: c.on_request_pending,
        on_request_approved: c.on_request_approved,
        on_request_declined: c.on_request_declined,
        on_request_available: c.on_request_available,
        url: c.config.url ?? '',
        username: c.config.username ?? '',
        chat_id: c.config.chat_id ?? '',
        priority: c.config.priority != null ? String(c.config.priority) : '',
        apprise_tags: c.config.apprise_tags ?? '',
        apprise_format: c.config.apprise_format ?? 'text',
        script_path: c.config.script_path ?? '',
        script_args_text: (c.config.script_args ?? []).join('\n'),
        timeout_secs: c.config.timeout_secs != null ? String(c.config.timeout_secs) : '',
        recipients_text: (c.config.recipients ?? []).join(', '),
        webhook_url: '',
        token: '',
        user_key: '',
        signing_secret: '',
        apprise_urls: '',
        apprise_config_key: '',
      });
    } else {
      Object.assign(form, {
        name: '',
        channel_type: 'discord' as NotificationChannelType,
        enabled: true,
        allow_insecure_tls: false,
        on_grab: true,
        on_import: true,
        on_upgrade: true,
        on_rename: false,
        on_delete: false,
        on_download_failed: true,
        on_health_issue: true,
        on_request_pending: false,
        on_request_approved: false,
        on_request_declined: false,
        on_request_available: false,
        url: '',
        username: '',
        chat_id: '',
        priority: '' as string | number,
        apprise_tags: '',
        apprise_format: 'text',
        script_path: '',
        script_args_text: '',
        timeout_secs: '' as string | number,
        recipients_text: '',
        webhook_url: '',
        token: '',
        user_key: '',
        signing_secret: '',
        apprise_urls: '',
        apprise_config_key: '',
      });
    }
  },
  { immediate: true },
);

function buildPayload(): SaveNotificationChannelBody {
  const priorityStr = String(form.priority ?? '').trim();
  const priorityNum = priorityStr ? Number(priorityStr) : null;
  const timeoutStr = String(form.timeout_secs ?? '').trim();
  const timeoutNum = timeoutStr ? Number(timeoutStr) : null;
  const scriptArgs = form.script_args_text
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  const recipients = form.recipients_text
    .split(/[\n,;]+/)
    .map((addr) => addr.trim())
    .filter((addr) => addr.length > 0);
  const appriseUrls: string | null = clearAppriseUrls.value
    ? ''
    : form.apprise_urls.trim() || null;
  const appriseConfigKey: string | null = clearAppriseConfigKey.value
    ? ''
    : form.apprise_config_key.trim() || null;
  const secrets =
    form.webhook_url.trim() ||
    form.token.trim() ||
    form.user_key.trim() ||
    form.signing_secret.trim() ||
    appriseUrls !== null ||
    appriseConfigKey !== null
      ? {
          webhook_url: form.webhook_url.trim() || null,
          token: form.token.trim() || null,
          user_key: form.user_key.trim() || null,
          signing_secret: form.signing_secret.trim() || null,
          apprise_urls: appriseUrls,
          apprise_config_key: appriseConfigKey,
        }
      : null;

  return {
    name: form.name.trim(),
    channel_type: form.channel_type,
    enabled: form.enabled,
    allow_insecure_tls: descriptor.value.showTlsOption ? form.allow_insecure_tls : false,
    on_grab: form.on_grab,
    on_import: form.on_import,
    on_upgrade: form.on_upgrade,
    on_rename: form.on_rename,
    on_delete: form.on_delete,
    on_download_failed: form.on_download_failed,
    on_health_issue: form.on_health_issue,
    on_request_pending: form.on_request_pending,
    on_request_approved: form.on_request_approved,
    on_request_declined: form.on_request_declined,
    on_request_available: form.on_request_available,
    config: {
      url: form.url.trim() || null,
      username: form.username.trim() || null,
      chat_id: form.chat_id.trim() || null,
      priority:
        priorityNum != null && Number.isFinite(priorityNum) ? Math.trunc(priorityNum) : null,
      apprise_tags: descriptor.value.showAppriseTags ? form.apprise_tags.trim() || null : null,
      apprise_format: descriptor.value.showAppriseFormat ? form.apprise_format || 'text' : null,
      script_path: descriptor.value.showScriptPath ? form.script_path.trim() || null : null,
      script_args:
        descriptor.value.showScriptArgs && scriptArgs.length > 0 ? scriptArgs : null,
      timeout_secs:
        descriptor.value.showScriptTimeout && timeoutNum != null && Number.isFinite(timeoutNum)
          ? Math.trunc(timeoutNum)
          : null,
      recipients:
        descriptor.value.showRecipients && recipients.length > 0 ? recipients : null,
    },
    secrets,
  };
}

async function handleModalTest(): Promise<void> {
  if (!form.name.trim()) {
    modalError.value = 'Enter a channel name before testing.';
    return;
  }
  testingModal.value = true;
  modalError.value = '';
  modalFeedback.value = '';
  try {
    const body = buildPayload();
    await testUnsavedNotificationChannel({
      ...body,
      id: props.editing ? String(props.editing.id) : null,
    });
    modalFeedback.value = 'Test notification delivered successfully.';
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Test notification failed.';
  } finally {
    testingModal.value = false;
  }
}

async function save(): Promise<void> {
  if (!form.name.trim()) return;
  saving.value = true;
  modalError.value = '';
  try {
    const body = buildPayload();
    const saved = props.editing
      ? await updateNotificationChannel(String(props.editing.id), body)
      : await createNotificationChannel(body);
    emit('saved', saved);
    emit('close');
  } catch (err) {
    modalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to save notification channel.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editing ? 'Edit Notification Channel' : 'Add Notification Channel'"
    size="md"
    :busy="saving"
    @close="emit('close')"
  >
    <form class="space-y-3" @submit.prevent="save">
      <p v-if="modalError" class="alert alert-err" role="alert">{{ modalError }}</p>
      <div
        v-if="modalFeedback"
        class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
        role="status"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0" />
        <span>{{ modalFeedback }}</span>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input v-model="form.name" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Provider</span>
          <select v-model="form.channel_type" class="field text-base sm:text-sm">
            <option
              v-for="provider in NOTIFICATION_CHANNEL_PROVIDER_LIST"
              :key="provider.type"
              :value="provider.type"
            >
              {{ provider.label }}{{ provider.requiresAdmin && !isAdmin ? ' (Admin only)' : '' }}
            </option>
          </select>
        </label>
      </div>

      <div
        v-if="blockedByAdminRequirement"
        class="flex items-start gap-2 border border-warn/40 bg-warn-soft text-warn px-3 py-2 rounded-ui text-xs"
        role="alert"
      >
        <ShieldAlert class="h-4 w-4 shrink-0 mt-0.5" />
        <span>
          Custom Script channels execute local commands on the Marquee host and require an interactive
          <strong>Admin</strong> session.
        </span>
      </div>

      <div v-if="descriptor.showWebhookUrlSecret" class="block space-y-1">
        <label for="notif-discord-webhook-url" class="micro-label block">
          {{ descriptor.webhookUrlLabel }}
          <span v-if="editing && editFlags.has_webhook_url" class="text-ok ml-1">(Configured)</span>
        </label>
        <div class="relative">
          <input
            id="notif-discord-webhook-url"
            v-model="form.webhook_url"
            :type="showSecrets ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm pr-10"
            :placeholder="
              editFlags.has_webhook_url
                ? '•••••••• (leave blank to keep)'
                : descriptor.webhookUrlPlaceholder
            "
            autocomplete="off"
          />
          <button
            type="button"
            class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted hover:text-fg"
            :aria-label="showSecrets ? 'Hide secrets' : 'Show secrets'"
            :aria-pressed="showSecrets"
            @click="showSecrets = !showSecrets"
          >
            <EyeOff v-if="showSecrets" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
      </div>

      <label v-if="descriptor.urlMode !== 'none'" class="block space-y-1">
        <span class="micro-label">{{ descriptor.urlLabel }}</span>
        <input
          v-model="form.url"
          type="url"
          class="field font-mono text-base sm:text-sm"
          :placeholder="descriptor.urlPlaceholder"
          :required="descriptor.urlMode === 'required'"
        />
      </label>

      <div
        v-if="descriptor.showUsername || descriptor.showPriority"
        class="grid grid-cols-1 sm:grid-cols-2 gap-3"
      >
        <label v-if="descriptor.showUsername" class="block space-y-1">
          <span class="micro-label">{{ descriptor.usernameLabel }}</span>
          <input
            v-model="form.username"
            type="text"
            class="field text-base sm:text-sm"
            :placeholder="descriptor.usernamePlaceholder"
          />
        </label>
        <label v-if="descriptor.showPriority" class="block space-y-1">
          <span class="micro-label">{{ descriptor.priorityLabel }}</span>
          <input
            v-model="form.priority"
            type="number"
            :min="descriptor.priorityMin ?? undefined"
            :max="descriptor.priorityMax ?? undefined"
            class="field font-mono text-base sm:text-sm"
          />
        </label>
      </div>

      <div v-if="descriptor.showToken" class="block space-y-1">
        <label for="notif-channel-token" class="micro-label block">
          {{ descriptor.tokenLabel }}
          <span v-if="editing && editFlags.has_token" class="text-ok ml-1">(Configured)</span>
        </label>
        <div class="relative">
          <input
            id="notif-channel-token"
            v-model="form.token"
            :type="showSecrets ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm pr-10"
            :placeholder="editFlags.has_token ? '•••••••• (leave blank to keep)' : ''"
            autocomplete="off"
          />
          <button
            type="button"
            class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted hover:text-fg"
            :aria-label="showSecrets ? 'Hide secrets' : 'Show secrets'"
            :aria-pressed="showSecrets"
            @click="showSecrets = !showSecrets"
          >
            <EyeOff v-if="showSecrets" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
        <p v-if="descriptor.tokenHint" class="text-[11px] text-muted">{{ descriptor.tokenHint }}</p>
      </div>

      <div v-if="descriptor.showUserKey" class="block space-y-1">
        <label for="notif-pushover-user-key" class="micro-label block">
          User Key
          <span v-if="editing && editFlags.has_user_key" class="text-ok ml-1">(Configured)</span>
        </label>
        <div class="relative">
          <input
            id="notif-pushover-user-key"
            v-model="form.user_key"
            :type="showSecrets ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm pr-10"
            :placeholder="editFlags.has_user_key ? '•••••••• (leave blank to keep)' : ''"
            autocomplete="off"
          />
          <button
            type="button"
            class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted hover:text-fg"
            :aria-label="showSecrets ? 'Hide secrets' : 'Show secrets'"
            :aria-pressed="showSecrets"
            @click="showSecrets = !showSecrets"
          >
            <EyeOff v-if="showSecrets" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
      </div>

      <label v-if="descriptor.showChatId" class="block space-y-1">
        <span class="micro-label">Chat ID</span>
        <input v-model="form.chat_id" type="text" class="field font-mono text-base sm:text-sm" />
      </label>

      <div v-if="descriptor.showSigningSecret" class="block space-y-1">
        <label for="notif-webhook-signing-secret" class="micro-label block">
          HMAC Signing Secret (optional)
          <span v-if="editing && editFlags.has_signing_secret" class="text-ok ml-1">(Configured)</span>
        </label>
        <div class="relative">
          <input
            id="notif-webhook-signing-secret"
            v-model="form.signing_secret"
            :type="showSecrets ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm pr-10"
            :placeholder="editFlags.has_signing_secret ? '•••••••• (leave blank to keep)' : ''"
            autocomplete="off"
          />
          <button
            type="button"
            class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted hover:text-fg"
            :aria-label="showSecrets ? 'Hide secrets' : 'Show secrets'"
            :aria-pressed="showSecrets"
            @click="showSecrets = !showSecrets"
          >
            <EyeOff v-if="showSecrets" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
      </div>

      <div v-if="descriptor.showAppriseUrls" class="block space-y-1">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <label for="notif-apprise-urls" class="micro-label block">
            Stateless Notification URLs (encrypted)
            <span v-if="editing && editFlags.has_apprise_urls" class="text-ok ml-1">(Configured)</span>
          </label>
          <div class="flex items-center gap-3">
            <label
              v-if="editing && editFlags.has_apprise_urls"
              class="inline-flex items-center gap-1 text-[11px] text-muted cursor-pointer"
            >
              <input
                id="notif-clear-apprise-urls"
                v-model="clearAppriseUrls"
                type="checkbox"
                class="rounded border-border"
              />
              <span>Clear saved</span>
            </label>
            <button
              type="button"
              class="inline-flex items-center gap-1 text-[11px] font-mono text-muted hover:text-fg disabled:opacity-40"
              :disabled="clearAppriseUrls"
              :aria-label="showSecrets ? 'Hide secrets' : 'Show secrets'"
              :aria-pressed="showSecrets"
              @click="showSecrets = !showSecrets"
            >
              <EyeOff v-if="showSecrets" class="h-3.5 w-3.5" />
              <Eye v-else class="h-3.5 w-3.5" />
              <span>{{ showSecrets ? 'Hide' : 'Show' }}</span>
            </button>
          </div>
        </div>
        <textarea
          v-if="showSecrets"
          id="notif-apprise-urls"
          v-model="form.apprise_urls"
          rows="3"
          :disabled="clearAppriseUrls"
          class="field font-mono text-base sm:text-sm"
          :placeholder="
            editFlags.has_apprise_urls
              ? 'Leave blank to keep existing URLs'
              : 'slack://TokenA/TokenB/TokenC\nmailto://user:pass@example.com'
          "
          autocomplete="off"
        />
        <input
          v-else
          id="notif-apprise-urls"
          v-model="form.apprise_urls"
          type="password"
          :disabled="clearAppriseUrls"
          class="field font-mono text-base sm:text-sm"
          :placeholder="
            editFlags.has_apprise_urls
              ? '•••••••• (leave blank to keep)'
              : 'slack://TokenA/TokenB/TokenC, discord://...'
          "
          autocomplete="off"
        />
        <p class="text-[11px] text-muted">
          Comma- or newline-separated Apprise service URLs for stateless <code>/notify</code>. Leave
          blank if using a stateful Config Key below.
        </p>
      </div>

      <div
        v-if="descriptor.showAppriseConfigKey || descriptor.showAppriseTags"
        class="grid grid-cols-1 sm:grid-cols-2 gap-3"
      >
        <div v-if="descriptor.showAppriseConfigKey" class="block space-y-1">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <label for="notif-apprise-config-key" class="micro-label block">
              Stateful Config Key (optional)
              <span v-if="editing && editFlags.has_apprise_config_key" class="text-ok ml-1">(Configured)</span>
            </label>
            <label
              v-if="editing && editFlags.has_apprise_config_key"
              class="inline-flex items-center gap-1 text-[11px] text-muted cursor-pointer"
            >
              <input
                id="notif-clear-apprise-config-key"
                v-model="clearAppriseConfigKey"
                type="checkbox"
                class="rounded border-border"
              />
              <span>Clear saved</span>
            </label>
          </div>
          <div class="relative">
            <input
              id="notif-apprise-config-key"
              v-model="form.apprise_config_key"
              :type="showSecrets ? 'text' : 'password'"
              :disabled="clearAppriseConfigKey"
              class="field font-mono text-base sm:text-sm pr-10"
              :placeholder="
                editFlags.has_apprise_config_key ? '•••••••• (leave blank to keep)' : 'apprise-key'
              "
              autocomplete="off"
            />
            <button
              type="button"
              class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted hover:text-fg disabled:opacity-40"
              :disabled="clearAppriseConfigKey"
              :aria-label="showSecrets ? 'Hide secrets' : 'Show secrets'"
              :aria-pressed="showSecrets"
              @click="showSecrets = !showSecrets"
            >
              <EyeOff v-if="showSecrets" class="h-4 w-4" />
              <Eye v-else class="h-4 w-4" />
            </button>
          </div>
        </div>

        <label v-if="descriptor.showAppriseTags" class="block space-y-1">
          <span class="micro-label">Stateful Tags (optional)</span>
          <input
            v-model="form.apprise_tags"
            type="text"
            class="field font-mono text-base sm:text-sm"
            placeholder="alerts,media"
          />
        </label>
      </div>

      <label v-if="descriptor.showAppriseFormat" class="block space-y-1">
        <span class="micro-label">Message Format</span>
        <select v-model="form.apprise_format" class="field text-base sm:text-sm">
          <option value="text">Plain Text</option>
          <option value="markdown">Markdown</option>
        </select>
      </label>

      <template v-if="descriptor.showScriptPath">
        <label class="block space-y-1">
          <span class="micro-label">Executable Script Path</span>
          <input
            v-model="form.script_path"
            type="text"
            class="field font-mono text-base sm:text-sm"
            placeholder="/usr/local/bin/marquee-notify.sh"
            required
          />
          <p class="text-[11px] text-muted">
            Absolute path to a non-symlink executable outside Marquee&apos;s data directory. Executed
            directly (no shell).
          </p>
        </label>

        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <label v-if="descriptor.showScriptArgs" class="block space-y-1 sm:col-span-2">
            <span class="micro-label">Arguments (one per line, optional)</span>
            <textarea
              v-model="form.script_args_text"
              rows="2"
              class="field font-mono text-base sm:text-sm"
              placeholder="--notify&#10;--verbose"
            />
          </label>
          <label v-if="descriptor.showScriptTimeout" class="block space-y-1">
            <span class="micro-label">Timeout (seconds)</span>
            <input
              id="notif-script-timeout"
              v-model="form.timeout_secs"
              type="number"
              min="1"
              max="120"
              class="field font-mono text-base sm:text-sm"
              placeholder="30"
            />
          </label>
        </div>

        <div class="border border-border bg-obi rounded-ui px-3 py-2 text-[11px] text-muted space-y-1">
          <p class="font-semibold text-fg">
            Admin-Only Local Hook · Environment &amp; Stdin Contract
          </p>
          <p>
            Host secrets are cleared (<code>env_clear</code>). Scripts receive structured variables
            (<code>MARQUEE_EVENT_TYPE</code>, <code>MARQUEE_TITLE</code>, <code>MARQUEE_MESSAGE</code>,
            <code>MARQUEE_FILE_PATH</code>, <code>MARQUEE_MEDIA_TITLE</code>,
            <code>MARQUEE_TMDB_ID</code>, <code>MARQUEE_RELEASE_TITLE</code>,
            <code>MARQUEE_QUALITY</code>) plus the full JSON payload on <code>stdin</code>.
          </p>
        </div>
      </template>

      <template v-if="descriptor.showRecipients">
        <label class="block space-y-1">
          <span class="micro-label">Recipient Email Addresses</span>
          <textarea
            v-model="form.recipients_text"
            rows="2"
            class="field font-mono text-base sm:text-sm"
            placeholder="admin@example.com, alerts@example.com"
            required
          />
          <p class="text-[11px] text-muted">
            Comma or newline-separated addresses (up to 20). Uses the shared Outbound Email (SMTP)
            configuration above.
          </p>
        </label>
      </template>

      <div class="pt-1 border-t border-border space-y-2">
        <span class="micro-label">EVENT TRIGGERS &amp; OPTIONS</span>
        <div class="grid grid-cols-2 gap-2">
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.enabled" type="checkbox" class="accent-[var(--accent)]" />
            <span>Enabled</span>
          </label>
          <label
            v-if="descriptor.showTlsOption"
            class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer"
          >
            <input v-model="form.allow_insecure_tls" type="checkbox" class="accent-[var(--accent)]" />
            <span>Allow Self-Signed TLS</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_grab" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Grab</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_import" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Import</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_upgrade" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Upgrade</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_rename" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Rename</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_delete" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Delete</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_download_failed" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Download Failed</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_health_issue" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Health Issue</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_request_pending" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Request Pending</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_request_approved" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Request Approved</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_request_declined" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Request Declined</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.on_request_available" type="checkbox" class="accent-[var(--accent)]" />
            <span>On Request Available</span>
          </label>
        </div>
      </div>
    </form>

    <template #footer>
      <button
        type="button"
        class="btn mr-auto"
        :disabled="testingModal || blockedByAdminRequirement"
        @click="handleModalTest"
      >
        <Loader2 v-if="testingModal" class="h-3.5 w-3.5 animate-spin" />
        <FlaskConical v-else class="h-3.5 w-3.5" />
        <span>Test</span>
      </button>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
      <button
        type="button"
        class="btn btn-primary"
        :disabled="saving || blockedByAdminRequirement"
        @click="save"
      >
        Save
      </button>
    </template>
  </ArchitecturalModal>
</template>

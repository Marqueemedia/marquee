<script setup lang="ts">
/**
 * Descriptor-driven modal for creating, editing, and testing notification channels.
 * Owns local form state, secret visibility toggle, unsaved test execution, and save submission;
 * delegates channel list state and deletion orchestration to `NotificationsSettingsView.vue`.
 * Props: `open` controls visibility, `editing` populates existing channel settings.
 * RBAC: requires `system.settings`; `custom_script` additionally requires an interactive `Admin` session.
 */
import { computed, reactive, ref, watch } from 'vue';
import { CheckCircle2, Eye, EyeOff, FlaskConical, Loader2, ShieldAlert } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import ChannelSecretField from '@/components/settings/ChannelSecretField.vue';
import {
  createNotificationChannel,
  testUnsavedNotificationChannel,
  updateNotificationChannel,
  type NotificationChannelResponse,
  type NotificationChannelType,
  type SaveNotificationChannelBody,
} from '@/api/integrations';
import type { TagResponse } from '@/api/tags';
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
    tags?: TagResponse[];
  }>(),
  { editing: null, tags: () => [] },
);

const emit = defineEmits<{
  close: [];
  saved: [channel: NotificationChannelResponse];
}>();

const auth = useAuthStore();
const isAdmin = computed(() => Boolean(auth.principal?.roles?.includes('Admin')));

const formEl = ref<HTMLFormElement | null>(null);
const saving = ref(false);
const testingModal = ref(false);
const modalError = ref('');
const modalFeedback = ref('');
const showSecrets = ref(false);
const clearAppriseUrls = ref(false);
const clearAppriseConfigKey = ref(false);

type TriggerKey =
  | 'on_grab'
  | 'on_import'
  | 'on_upgrade'
  | 'on_rename'
  | 'on_delete'
  | 'on_download_failed'
  | 'on_health_issue'
  | 'on_request_pending'
  | 'on_request_approved'
  | 'on_request_declined'
  | 'on_request_available'
  | 'on_issue_created'
  | 'on_issue_resolved';

const EVENT_TRIGGERS: Array<{ key: TriggerKey; label: string }> = [
  { key: 'on_grab', label: 'On Grab' },
  { key: 'on_import', label: 'On Import' },
  { key: 'on_upgrade', label: 'On Upgrade' },
  { key: 'on_rename', label: 'On Rename' },
  { key: 'on_delete', label: 'On Delete' },
  { key: 'on_download_failed', label: 'On Download Failed' },
  { key: 'on_health_issue', label: 'On Health Issue' },
  { key: 'on_request_pending', label: 'On Request Pending' },
  { key: 'on_request_approved', label: 'On Request Approved' },
  { key: 'on_request_declined', label: 'On Request Declined' },
  { key: 'on_request_available', label: 'On Request Available' },
  { key: 'on_issue_created', label: 'On Issue Created' },
  { key: 'on_issue_resolved', label: 'On Issue Resolved' },
];

function defaultFormState() {
  return {
    name: '',
    channel_type: 'discord' as NotificationChannelType,
    enabled: true,
    allow_insecure_tls: false,
    include_mobile_deep_links: false,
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
    on_issue_created: true,
    on_issue_resolved: false,
    tag_ids: [] as string[],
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
  };
}

const form = reactive(defaultFormState());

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
  () => form.channel_type,
  () => {
    clearAppriseUrls.value = false;
    clearAppriseConfigKey.value = false;
  },
);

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
      Object.assign(form, defaultFormState(), {
        name: c.name,
        channel_type: c.channel_type,
        enabled: c.enabled,
        allow_insecure_tls: c.allow_insecure_tls,
        include_mobile_deep_links: Boolean(c.config.include_mobile_deep_links),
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
        on_issue_created: c.on_issue_created,
        on_issue_resolved: c.on_issue_resolved,
        tag_ids: (c.tag_ids ?? []).map((id) => String(id)),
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
      });
    } else {
      Object.assign(form, defaultFormState());
    }
  },
  { immediate: true },
);

function buildPayload(): SaveNotificationChannelBody {
  const desc = descriptor.value;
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

  const webhookUrl = desc.showWebhookUrlSecret ? form.webhook_url.trim() || null : null;
  const token = desc.showToken ? form.token.trim() || null : null;
  const userKey = desc.showUserKey ? form.user_key.trim() || null : null;
  const signingSecret = desc.showSigningSecret ? form.signing_secret.trim() || null : null;
  const appriseUrls: string | null = desc.showAppriseUrls
    ? clearAppriseUrls.value
      ? ''
      : form.apprise_urls.trim() || null
    : null;
  const appriseConfigKey: string | null = desc.showAppriseConfigKey
    ? clearAppriseConfigKey.value
      ? ''
      : form.apprise_config_key.trim() || null
    : null;

  const hasSecrets =
    webhookUrl !== null ||
    token !== null ||
    userKey !== null ||
    signingSecret !== null ||
    appriseUrls !== null ||
    appriseConfigKey !== null;

  return {
    name: form.name.trim(),
    channel_type: form.channel_type,
    enabled: form.enabled,
    allow_insecure_tls: desc.showTlsOption ? form.allow_insecure_tls : false,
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
    on_issue_created: form.on_issue_created,
    on_issue_resolved: form.on_issue_resolved,
    tag_ids: form.tag_ids,
    config: {
      url: desc.urlMode !== 'none' ? form.url.trim() || null : null,
      username: desc.showUsername ? form.username.trim() || null : null,
      chat_id: desc.showChatId ? form.chat_id.trim() || null : null,
      priority:
        desc.showPriority && priorityNum != null && Number.isFinite(priorityNum)
          ? Math.trunc(priorityNum)
          : null,
      apprise_tags: desc.showAppriseTags ? form.apprise_tags.trim() || null : null,
      apprise_format: desc.showAppriseFormat ? form.apprise_format || 'text' : null,
      script_path: desc.showScriptPath ? form.script_path.trim() || null : null,
      script_args: desc.showScriptArgs && scriptArgs.length > 0 ? scriptArgs : null,
      timeout_secs:
        desc.showScriptTimeout && timeoutNum != null && Number.isFinite(timeoutNum)
          ? Math.trunc(timeoutNum)
          : null,
      recipients: desc.showRecipients && recipients.length > 0 ? recipients : null,
      include_mobile_deep_links: desc.showMobileDeepLinks
        ? form.include_mobile_deep_links
        : false,
    },
    secrets: hasSecrets
      ? {
          webhook_url: webhookUrl,
          token,
          user_key: userKey,
          signing_secret: signingSecret,
          apprise_urls: appriseUrls,
          apprise_config_key: appriseConfigKey,
        }
      : null,
  };
}

async function handleModalTest(): Promise<void> {
  if (blockedByAdminRequirement.value) return;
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

function requestSave(): void {
  if (blockedByAdminRequirement.value) return;
  if (
    formEl.value &&
    typeof formEl.value.reportValidity === 'function' &&
    !formEl.value.reportValidity()
  ) {
    return;
  }
  void save();
}

async function save(): Promise<void> {
  if (blockedByAdminRequirement.value) return;
  if (!form.name.trim()) {
    modalError.value = 'Channel name is required.';
    return;
  }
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
    <form id="notif-channel-form" ref="formEl" class="space-y-3" @submit.prevent="save">
      <p v-if="modalError" class="alert alert-err" role="alert">{{ modalError }}</p>
      <div
        v-if="modalFeedback"
        class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
        role="status"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0" />
        <span class="min-w-0 break-words">{{ modalFeedback }}</span>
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

      <ChannelSecretField
        v-if="descriptor.showWebhookUrlSecret"
        id="notif-discord-webhook-url"
        v-model="form.webhook_url"
        v-model:show-secrets="showSecrets"
        :label="descriptor.webhookUrlLabel"
        :configured="Boolean(editing && editFlags.has_webhook_url)"
        :placeholder="descriptor.webhookUrlPlaceholder"
      />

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
            autocomplete="off"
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

      <ChannelSecretField
        v-if="descriptor.showToken"
        id="notif-channel-token"
        v-model="form.token"
        v-model:show-secrets="showSecrets"
        :label="descriptor.tokenLabel"
        :configured="Boolean(editing && editFlags.has_token)"
        :hint="descriptor.tokenHint"
      />

      <ChannelSecretField
        v-if="descriptor.showUserKey"
        id="notif-pushover-user-key"
        v-model="form.user_key"
        v-model:show-secrets="showSecrets"
        label="User Key"
        :configured="Boolean(editing && editFlags.has_user_key)"
      />

      <label v-if="descriptor.showChatId" class="block space-y-1">
        <span class="micro-label">Chat ID</span>
        <input v-model="form.chat_id" type="text" class="field font-mono text-base sm:text-sm" />
      </label>

      <ChannelSecretField
        v-if="descriptor.showSigningSecret"
        id="notif-webhook-signing-secret"
        v-model="form.signing_secret"
        v-model:show-secrets="showSecrets"
        label="HMAC Signing Secret (optional)"
        :configured="Boolean(editing && editFlags.has_signing_secret)"
      />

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
              class="inline-flex items-center gap-1 px-1.5 py-0.5 text-[11px] font-mono text-muted hover:text-fg disabled:opacity-40"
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
          id="notif-apprise-urls"
          v-model="form.apprise_urls"
          rows="3"
          :disabled="clearAppriseUrls"
          class="field font-mono text-base sm:text-sm"
          :class="{ 'field-masked-textarea': !showSecrets }"
          :placeholder="
            editFlags.has_apprise_urls
              ? 'Leave blank to keep existing URLs'
              : 'slack://TokenA/TokenB/TokenC\nmailto://user:pass@example.com'
          "
          autocomplete="off"
          spellcheck="false"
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
        <ChannelSecretField
          v-if="descriptor.showAppriseConfigKey"
          id="notif-apprise-config-key"
          v-model="form.apprise_config_key"
          v-model:show-secrets="showSecrets"
          v-model:clear-value="clearAppriseConfigKey"
          label="Stateful Config Key (optional)"
          :configured="Boolean(editing && editFlags.has_apprise_config_key)"
          placeholder="apprise-key"
          clearable
          clear-id="notif-clear-apprise-config-key"
        />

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

      <div v-if="tags.length > 0" class="pt-1 border-t border-border space-y-1.5">
        <span class="micro-label">APPLY TO TAGS (OPTIONAL)</span>
        <p class="text-[11px] text-muted">
          Leave empty to receive alerts for all media items, or select tags to filter media-scoped notifications.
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
          <label
            v-if="descriptor.showMobileDeepLinks"
            class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer"
          >
            <input
              v-model="form.include_mobile_deep_links"
              type="checkbox"
              class="accent-[var(--accent)]"
            />
            <span>Include marquee:// Mobile Deep Links</span>
          </label>
          <label
            v-for="trig in EVENT_TRIGGERS"
            :key="trig.key"
            class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer"
          >
            <input v-model="form[trig.key]" type="checkbox" class="accent-[var(--accent)]" />
            <span>{{ trig.label }}</span>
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
        @click="requestSave"
      >
        Save
      </button>
    </template>
  </ArchitecturalModal>
</template>

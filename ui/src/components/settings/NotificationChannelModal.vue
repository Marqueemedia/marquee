<script setup lang="ts">
/**
 * Descriptor-driven modal for creating, editing, and testing notification channels.
 * Owns local form state, secret visibility toggle, unsaved test execution, and save submission;
 * delegates channel list state and deletion orchestration to `NotificationsSettingsView.vue`.
 */
import { computed, reactive, ref, watch } from 'vue';
import { CheckCircle2, Eye, EyeOff, FlaskConical, Loader2 } from 'lucide-vue-next';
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

const saving = ref(false);
const testingModal = ref(false);
const modalError = ref('');
const modalFeedback = ref('');
const showSecrets = ref(false);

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
  url: '',
  username: '',
  chat_id: '',
  priority: '' as string | number,
  webhook_url: '',
  token: '',
  user_key: '',
  signing_secret: '',
});

const descriptor = computed(
  () => NOTIFICATION_CHANNEL_PROVIDERS[form.channel_type] ?? NOTIFICATION_CHANNEL_PROVIDERS.webhook,
);

const editFlags = computed(() => ({
  has_webhook_url: Boolean(props.editing?.has_webhook_url),
  has_token: Boolean(props.editing?.has_token),
  has_user_key: Boolean(props.editing?.has_user_key),
  has_signing_secret: Boolean(props.editing?.has_signing_secret),
}));

watch(
  () => [props.open, props.editing] as const,
  ([isOpen, c]) => {
    if (!isOpen) return;
    modalError.value = '';
    modalFeedback.value = '';
    showSecrets.value = false;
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
        url: c.config.url ?? '',
        username: c.config.username ?? '',
        chat_id: c.config.chat_id ?? '',
        priority: c.config.priority != null ? String(c.config.priority) : '',
        webhook_url: '',
        token: '',
        user_key: '',
        signing_secret: '',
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
        url: '',
        username: '',
        chat_id: '',
        priority: '' as string | number,
        webhook_url: '',
        token: '',
        user_key: '',
        signing_secret: '',
      });
    }
  },
  { immediate: true },
);

function buildPayload(): SaveNotificationChannelBody {
  const priorityStr = String(form.priority ?? '').trim();
  const priorityNum = priorityStr ? Number(priorityStr) : null;
  const secrets =
    form.webhook_url.trim() ||
    form.token.trim() ||
    form.user_key.trim() ||
    form.signing_secret.trim()
      ? {
          webhook_url: form.webhook_url.trim() || null,
          token: form.token.trim() || null,
          user_key: form.user_key.trim() || null,
          signing_secret: form.signing_secret.trim() || null,
        }
      : null;

  return {
    name: form.name.trim(),
    channel_type: form.channel_type,
    enabled: form.enabled,
    allow_insecure_tls: form.allow_insecure_tls,
    on_grab: form.on_grab,
    on_import: form.on_import,
    on_upgrade: form.on_upgrade,
    on_rename: form.on_rename,
    on_delete: form.on_delete,
    on_download_failed: form.on_download_failed,
    on_health_issue: form.on_health_issue,
    config: {
      url: form.url.trim() || null,
      username: form.username.trim() || null,
      chat_id: form.chat_id.trim() || null,
      priority:
        priorityNum != null && Number.isFinite(priorityNum) ? Math.trunc(priorityNum) : null,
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
              {{ provider.label }}
            </option>
          </select>
        </label>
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

      <div class="pt-1 border-t border-border space-y-2">
        <span class="micro-label">EVENT TRIGGERS &amp; OPTIONS</span>
        <div class="grid grid-cols-2 gap-2">
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.enabled" type="checkbox" class="accent-[var(--accent)]" />
            <span>Enabled</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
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
        </div>
      </div>
    </form>

    <template #footer>
      <button type="button" class="btn mr-auto" :disabled="testingModal" @click="handleModalTest">
        <Loader2 v-if="testingModal" class="h-3.5 w-3.5 animate-spin" />
        <FlaskConical v-else class="h-3.5 w-3.5" />
        <span>Test</span>
      </button>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
      <button type="button" class="btn btn-primary" :disabled="saving" @click="save">Save</button>
    </template>
  </ArchitecturalModal>
</template>

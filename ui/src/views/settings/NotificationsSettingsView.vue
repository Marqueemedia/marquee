<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue';
import {
  CheckCircle2,
  Eye,
  EyeOff,
  FlaskConical,
  Loader2,
  Pencil,
  Plus,
  Power,
  Trash2,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createNotificationChannel,
  deleteNotificationChannel,
  listNotificationChannels,
  testNotificationChannel,
  testUnsavedNotificationChannel,
  updateNotificationChannel,
  type NotificationChannelResponse,
  type NotificationChannelType,
  type SaveNotificationChannelBody,
} from '@/api/integrations';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';

const loading = ref(true);
const error = ref('');
const feedback = ref('');
const channels = ref<NotificationChannelResponse[]>([]);
const testingId = ref<string | null>(null);
const togglingId = ref<string | null>(null);

const modalOpen = ref(false);
const editId = ref<string | null>(null);
const editFlags = reactive({
  has_webhook_url: false,
  has_token: false,
  has_user_key: false,
  has_signing_secret: false,
});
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

const deleteTarget = ref<NotificationChannelResponse | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function requestDelete(c: NotificationChannelResponse): void {
  deleteError.value = null;
  deleteTarget.value = c;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

async function load(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    channels.value = await listNotificationChannels();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load notification channels.';
  } finally {
    loading.value = false;
  }
}

function openCreate(): void {
  editId.value = null;
  editFlags.has_webhook_url = false;
  editFlags.has_token = false;
  editFlags.has_user_key = false;
  editFlags.has_signing_secret = false;
  modalError.value = '';
  modalFeedback.value = '';
  showSecrets.value = false;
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
  modalOpen.value = true;
}

function openEdit(c: NotificationChannelResponse): void {
  editId.value = String(c.id);
  editFlags.has_webhook_url = c.has_webhook_url;
  editFlags.has_token = c.has_token;
  editFlags.has_user_key = c.has_user_key;
  editFlags.has_signing_secret = c.has_signing_secret;
  modalError.value = '';
  modalFeedback.value = '';
  showSecrets.value = false;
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
  modalOpen.value = true;
}

function buildPayload(): SaveNotificationChannelBody {
  const priorityStr = String(form.priority ?? '').trim();
  const priorityNum = priorityStr ? Number(priorityStr) : null;
  const secrets =
    form.webhook_url.trim() || form.token.trim() || form.user_key.trim() || form.signing_secret.trim()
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
      priority: priorityNum != null && Number.isFinite(priorityNum) ? Math.trunc(priorityNum) : null,
    },
    secrets,
  };
}

async function save(): Promise<void> {
  if (!form.name.trim()) return;
  saving.value = true;
  modalError.value = '';
  try {
    const body = buildPayload();
    if (editId.value) await updateNotificationChannel(editId.value, body);
    else await createNotificationChannel(body);
    modalOpen.value = false;
    feedback.value = `Saved notification channel "${form.name.trim()}".`;
    await load();
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to save notification channel.';
  } finally {
    saving.value = false;
  }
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
      id: editId.value ?? null,
    });
    modalFeedback.value = 'Test notification delivered successfully.';
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Test notification failed.';
  } finally {
    testingModal.value = false;
  }
}

async function handleTest(c: NotificationChannelResponse): Promise<void> {
  testingId.value = String(c.id);
  error.value = '';
  feedback.value = '';
  try {
    await testNotificationChannel(String(c.id));
    feedback.value = `Test notification sent to "${c.name}".`;
    await load();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : `Test failed for "${c.name}".`;
  } finally {
    testingId.value = null;
  }
}

async function toggleEnabled(c: NotificationChannelResponse): Promise<void> {
  togglingId.value = String(c.id);
  error.value = '';
  try {
    await updateNotificationChannel(String(c.id), {
      name: c.name,
      channel_type: c.channel_type,
      enabled: !c.enabled,
      allow_insecure_tls: c.allow_insecure_tls,
      on_grab: c.on_grab,
      on_import: c.on_import,
      on_upgrade: c.on_upgrade,
      on_rename: c.on_rename,
      on_delete: c.on_delete,
      on_download_failed: c.on_download_failed,
      on_health_issue: c.on_health_issue,
      config: c.config,
      secrets: null,
    });
    await load();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to toggle channel.';
  } finally {
    togglingId.value = null;
  }
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    await deleteNotificationChannel(String(deleteTarget.value.id));
    closeDeleteModal();
    await load();
  } catch (err) {
    deleteError.value =
      err instanceof ApiClientError ? err.message : 'Failed to delete notification channel.';
  } finally {
    deleting.value = false;
  }
}

function activeTriggerCount(c: NotificationChannelResponse): number {
  return [
    c.on_grab,
    c.on_import,
    c.on_upgrade,
    c.on_rename,
    c.on_delete,
    c.on_download_failed,
    c.on_health_issue,
  ].filter(Boolean).length;
}

onMounted(() => void load());
</script>

<template>
  <div class="space-y-4 max-w-5xl min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-sm text-muted">
        Send alerts to Discord, ntfy, Gotify, Pushover, Telegram, or custom HTTP webhooks on acquisition and health events.
      </p>
      <button type="button" class="btn btn-primary shrink-0" @click="openCreate">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Channel</span>
      </button>
    </div>

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading channels…</div>
    <div
      v-else-if="channels.length === 0"
      class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
    >
      No notification channels configured.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="c in channels"
        :key="String(c.id)"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
        :class="{ 'opacity-65': !c.enabled }"
      >
        <div class="min-w-0 space-y-0.5">
          <div class="flex flex-wrap items-center gap-2">
            <span class="text-sm font-semibold text-fg">{{ c.name }}</span>
            <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-muted rounded-chip">
              {{ c.channel_type }}
            </span>
            <span
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase rounded-chip"
              :class="c.enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted border border-border'"
            >
              {{ c.enabled ? 'Enabled' : 'Disabled' }}
            </span>
            <span class="font-mono text-[11px] text-muted">
              {{ activeTriggerCount(c) }} triggers
            </span>
          </div>
          <div v-if="c.last_sent_at" class="font-mono text-[11px] text-muted">
            Last sent {{ formatRelative(c.last_sent_at) }}
            <template v-if="c.last_status"> · {{ c.last_status }}</template>
          </div>
          <div v-if="c.last_error" class="font-mono text-[11px] text-err break-words">{{ c.last_error }}</div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="btn btn-sm"
            :aria-label="c.enabled ? 'Disable channel' : 'Enable channel'"
            :title="c.enabled ? 'Disable channel' : 'Enable channel'"
            :disabled="togglingId === String(c.id)"
            @click="toggleEnabled(c)"
          >
            <Power class="h-3.5 w-3.5" :class="c.enabled ? 'text-ok' : 'text-muted'" />
          </button>
          <button type="button" class="btn btn-sm" :disabled="testingId === String(c.id)" @click="handleTest(c)">
            <Loader2 v-if="testingId === String(c.id)" class="h-3.5 w-3.5 animate-spin" />
            <FlaskConical v-else class="h-3.5 w-3.5" />
            <span>Test</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :aria-label="`Edit notification channel ${c.name}`"
            title="Edit channel"
            @click="openEdit(c)"
          >
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            class="btn btn-sm text-err"
            :aria-label="`Delete notification channel ${c.name}`"
            title="Delete channel"
            @click="requestDelete(c)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <ArchitecturalModal
      :open="modalOpen"
      :title="editId ? 'Edit Notification Channel' : 'Add Notification Channel'"
      size="md"
      :busy="saving"
      @close="modalOpen = false"
    >
      <form class="space-y-3" @submit.prevent="save">
        <p v-if="modalError" class="alert alert-err" role="alert">{{ modalError }}</p>
        <div
          v-if="modalFeedback"
          class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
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
              <option value="discord">Discord</option>
              <option value="ntfy">ntfy</option>
              <option value="gotify">Gotify</option>
              <option value="pushover">Pushover</option>
              <option value="telegram">Telegram</option>
              <option value="webhook">Custom Webhook</option>
            </select>
          </label>
        </div>

        <div v-if="form.channel_type === 'discord'" class="block space-y-1">
          <label for="notif-discord-webhook-url" class="micro-label block">
            Discord Webhook URL
            <span v-if="editId && editFlags.has_webhook_url" class="text-ok ml-1">(Configured)</span>
          </label>
          <div class="relative">
            <input
              id="notif-discord-webhook-url"
              v-model="form.webhook_url"
              :type="showSecrets ? 'text' : 'password'"
              class="field font-mono text-base sm:text-sm pr-10"
              :placeholder="editFlags.has_webhook_url ? '•••••••• (leave blank to keep)' : 'https://discord.com/api/webhooks/...'"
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

        <label
          v-if="form.channel_type !== 'discord'"
          class="block space-y-1"
        >
          <span class="micro-label">
            {{ form.channel_type === 'pushover' || form.channel_type === 'telegram' ? 'Custom API Base URL (optional)' : 'Endpoint URL' }}
          </span>
          <input
            v-model="form.url"
            type="url"
            class="field font-mono text-base sm:text-sm"
            :placeholder="form.channel_type === 'ntfy' ? 'https://ntfy.sh/my-topic' : 'https://...'"
          />
        </label>

        <div
          v-if="form.channel_type === 'discord' || form.channel_type === 'ntfy'"
          class="grid grid-cols-1 sm:grid-cols-2 gap-3"
        >
          <label class="block space-y-1">
            <span class="micro-label">Username (optional)</span>
            <input v-model="form.username" type="text" class="field text-base sm:text-sm" placeholder="Marquee" />
          </label>
          <label v-if="form.channel_type === 'ntfy'" class="block space-y-1">
            <span class="micro-label">Priority (1-5, optional)</span>
            <input v-model="form.priority" type="number" min="1" max="5" class="field font-mono text-base sm:text-sm" />
          </label>
        </div>

        <label
          v-if="form.channel_type === 'gotify' || form.channel_type === 'pushover'"
          class="block space-y-1"
        >
          <span class="micro-label">Priority (optional)</span>
          <input v-model="form.priority" type="number" class="field font-mono text-base sm:text-sm" />
        </label>

        <div
          v-if="form.channel_type === 'ntfy' || form.channel_type === 'gotify' || form.channel_type === 'pushover' || form.channel_type === 'telegram'"
          class="block space-y-1"
        >
          <label for="notif-channel-token" class="micro-label block">
            Token / API Key
            <span v-if="editId && editFlags.has_token" class="text-ok ml-1">(Configured)</span>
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
        </div>

        <div v-if="form.channel_type === 'pushover'" class="block space-y-1">
          <label for="notif-pushover-user-key" class="micro-label block">
            User Key
            <span v-if="editId && editFlags.has_user_key" class="text-ok ml-1">(Configured)</span>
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

        <label v-if="form.channel_type === 'telegram'" class="block space-y-1">
          <span class="micro-label">Chat ID</span>
          <input v-model="form.chat_id" type="text" class="field font-mono text-base sm:text-sm" />
        </label>

        <div v-if="form.channel_type === 'webhook'" class="block space-y-1">
          <label for="notif-webhook-signing-secret" class="micro-label block">
            HMAC Signing Secret (optional)
            <span v-if="editId && editFlags.has_signing_secret" class="text-ok ml-1">(Configured)</span>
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
        <button type="button" class="btn" @click="modalOpen = false">Cancel</button>
        <button type="button" class="btn btn-primary" :disabled="saving" @click="save">Save</button>
      </template>
    </ArchitecturalModal>

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Delete Notification Channel"
      :message="deleteTarget ? `Delete '${deleteTarget.name}'?` : null"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>

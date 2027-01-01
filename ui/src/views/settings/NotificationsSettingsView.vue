<script setup lang="ts">
/**
 * Settings view managing outbound SMTP settings and notification channel targets
 * (Discord, Email, ntfy, Gotify, Pushover, Telegram, Apprise, Webhook, Custom Script).
 * Separates Channels and SMTP Email into URL-synced tabs; requires `system.settings` (with
 * `custom_script` gated on `Admin`).
 */
import { computed, onMounted, ref } from 'vue';
import { CheckCircle2, FlaskConical, Loader2, Pencil, Plus, Power, Trash2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import MobilePushSettingsCard from '@/components/settings/MobilePushSettingsCard.vue';
import NotificationChannelModal from '@/components/settings/NotificationChannelModal.vue';
import SmtpSettingsCard from '@/components/settings/SmtpSettingsCard.vue';
import {
  deleteNotificationChannel,
  listNotificationChannels,
  testNotificationChannel,
  updateNotificationChannel,
  type NotificationChannelResponse,
} from '@/api/integrations';
import { listTags, type TagResponse } from '@/api/tags';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';
import { NOTIFICATION_CHANNEL_PROVIDERS } from '@/lib/integrationDescriptors';
import { useAuthStore } from '@/stores/auth';

const auth = useAuthStore();
const isAdmin = computed(() => Boolean(auth.principal?.roles?.includes('Admin')));

const NOTIFICATION_TAB_IDS = ['channels', 'smtp', 'mobile'] as const;
const activeTab = useSettingsTab<'channels' | 'smtp' | 'mobile'>(
  () => NOTIFICATION_TAB_IDS,
  'channels',
);

function canManageChannel(c: NotificationChannelResponse): boolean {
  return c.channel_type !== 'custom_script' || isAdmin.value;
}

const loading = ref(true);
const error = ref('');
const feedback = ref('');
const channels = ref<NotificationChannelResponse[]>([]);
const tags = ref<TagResponse[]>([]);
const tabs = computed(() => [
  { id: 'channels', label: 'Channels', count: channels.value.length },
  { id: 'smtp', label: 'SMTP Email' },
  { id: 'mobile', label: 'Mobile Push' },
]);
const tagNameMap = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const t of tags.value) map[String(t.id)] = t.name;
  return map;
});
const testingId = ref<string | null>(null);
const togglingId = ref<string | null>(null);

const modalOpen = ref(false);
const editingChannel = ref<NotificationChannelResponse | null>(null);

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
    const [ch, tagList] = await Promise.all([
      listNotificationChannels(),
      listTags().catch(() => [] as TagResponse[]),
    ]);
    channels.value = ch;
    tags.value = tagList;
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to load notification channels.';
  } finally {
    loading.value = false;
  }
}

function openCreate(): void {
  editingChannel.value = null;
  modalOpen.value = true;
}

function openEdit(c: NotificationChannelResponse): void {
  editingChannel.value = c;
  modalOpen.value = true;
}

async function handleSaved(channel: NotificationChannelResponse): Promise<void> {
  feedback.value = `Saved notification channel "${channel.name}".`;
  await load();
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
      on_request_pending: c.on_request_pending,
      on_request_approved: c.on_request_approved,
      on_request_declined: c.on_request_declined,
      on_request_available: c.on_request_available,
      on_issue_created: c.on_issue_created,
      on_issue_resolved: c.on_issue_resolved,
      tag_ids: c.tag_ids ?? [],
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
    c.on_request_pending,
    c.on_request_approved,
    c.on_request_declined,
    c.on_request_available,
    c.on_issue_created,
    c.on_issue_resolved,
  ].filter(Boolean).length;
}

onMounted(() => void load());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Configure outbound SMTP email delivery (used by Email alerts and user invites) and alert channels for Discord, ntfy, Gotify, Pushover, Telegram, Apprise, webhooks, and scripts.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Notification sections" />

    <SmtpSettingsCard v-if="activeTab === 'smtp'" />

    <MobilePushSettingsCard v-else-if="activeTab === 'mobile'" />

    <div v-else class="space-y-4 min-w-0">
      <div class="flex flex-wrap items-center justify-end gap-2">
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
        <span class="min-w-0 break-words">{{ feedback }}</span>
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
              <span class="text-sm font-semibold text-fg break-words">{{ c.name }}</span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-muted rounded-chip">
                {{ NOTIFICATION_CHANNEL_PROVIDERS[c.channel_type]?.label ?? c.channel_type }}
              </span>
              <span
                v-if="c.channel_type === 'custom_script'"
                class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-warn/40 bg-warn-soft text-warn rounded-chip"
              >
                Admin only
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
            <div v-if="c.tag_ids && c.tag_ids.length > 0" class="flex flex-wrap gap-1 pt-0.5">
              <span
                v-for="tid in c.tag_ids"
                :key="String(tid)"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-fg rounded-chip"
              >
                #{{ tagNameMap[String(tid)] ?? tid }}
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
              :title="!canManageChannel(c) ? 'Admin session required' : c.enabled ? 'Disable channel' : 'Enable channel'"
              :disabled="togglingId === String(c.id) || !canManageChannel(c)"
              @click="toggleEnabled(c)"
            >
              <Power class="h-3.5 w-3.5" :class="c.enabled ? 'text-ok' : 'text-muted'" />
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :title="!canManageChannel(c) ? 'Admin session required' : 'Send test notification'"
              :disabled="testingId === String(c.id) || !canManageChannel(c)"
              @click="handleTest(c)"
            >
              <Loader2 v-if="testingId === String(c.id)" class="h-3.5 w-3.5 animate-spin" />
              <FlaskConical v-else class="h-3.5 w-3.5" />
              <span>Test</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :aria-label="`Edit notification channel ${c.name}`"
              :title="!canManageChannel(c) ? 'Admin session required' : 'Edit channel'"
              :disabled="!canManageChannel(c)"
              @click="openEdit(c)"
            >
              <Pencil class="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              class="btn btn-sm text-err"
              :aria-label="`Delete notification channel ${c.name}`"
              :title="!canManageChannel(c) ? 'Admin session required' : 'Delete channel'"
              :disabled="!canManageChannel(c)"
              @click="requestDelete(c)"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>

      <NotificationChannelModal
        :open="modalOpen"
        :editing="editingChannel"
        :tags="tags"
        @close="modalOpen = false"
        @saved="handleSaved"
      />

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
  </div>
</template>

<script setup lang="ts">
/**
 * Signed-in user profile and self-service security view (`/account/profile`).
 *
 * Uses `useAuthStore`, `usePreferencesStore`, and `/api/v1/security/*` APIs to orchestrate
 * password changes, active session management, personal API keys, request email notification
 * opt-out preferences, and Plex/MDBList/Trakt watchlist account links.
 * Accessible to any authenticated user; session/API-key/watchlist mutations require a cookie session.
 */
import { computed, onMounted, ref } from 'vue';
import { RouterLink, useRouter } from 'vue-router';
import { useI18n } from 'vue-i18n';
import { CheckCircle2, Mail, Palette, Sparkles, Users } from 'lucide-vue-next';
import ActiveSessionsCard from '@/components/account/ActiveSessionsCard.vue';
import ChangePasswordCard from '@/components/account/ChangePasswordCard.vue';
import MobilePushAccountCard from '@/components/account/MobilePushAccountCard.vue';
import MyListsSection from '@/components/account/MyListsSection.vue';
import PairDeviceModal from '@/components/account/PairDeviceModal.vue';
import PersonalApiKeysCard from '@/components/account/PersonalApiKeysCard.vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import {
  deleteApiKey,
  listApiKeys,
  listSessions,
  revokeOtherSessions,
  revokeSession,
  type ApiKeyResponse,
  type SessionResponse,
} from '@/api/security';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { usePreferencesStore } from '@/stores/preferences';

const { t } = useI18n();
const auth = useAuthStore();
const prefs = usePreferencesStore();
const router = useRouter();

const apiKeys = ref<ApiKeyResponse[]>([]);
const sessions = ref<SessionResponse[]>([]);
const loading = ref(true);
const errorMsg = ref('');
const feedbackMsg = ref('');

const pendingDeleteKey = ref<ApiKeyResponse | null>(null);
const pendingRevokeSession = ref<SessionResponse | null>(null);
const confirmRevokeOthers = ref(false);
const showPairDeviceModal = ref(false);
const mobilePushRefreshKey = ref(0);
const modalError = ref<string | null>(null);
const busyAction = ref(false);

const otherSessionsCount = computed(() => sessions.value.filter((s) => !s.is_current).length);
const showLocalPasswordCard = computed(() => auth.providers?.local_enabled === true);

async function loadProfileSecurity(): Promise<void> {
  loading.value = true;
  errorMsg.value = '';
  try {
    const [keysRes, sessRes] = await Promise.allSettled([listApiKeys(), listSessions()]);
    const errs: string[] = [];
    if (keysRes.status === 'fulfilled') {
      apiKeys.value = keysRes.value;
    } else {
      errs.push(
        keysRes.reason instanceof ApiClientError
          ? keysRes.reason.message
          : 'Unable to load API keys.',
      );
    }
    if (sessRes.status === 'fulfilled') {
      sessions.value = sessRes.value;
    } else {
      errs.push(
        sessRes.reason instanceof ApiClientError
          ? sessRes.reason.message
          : 'Unable to load active sessions.',
      );
    }
    if (errs.length > 0) {
      errorMsg.value = errs.join(' ');
    }
  } finally {
    loading.value = false;
  }
}

async function confirmDeleteKey(): Promise<void> {
  if (!pendingDeleteKey.value) return;
  busyAction.value = true;
  modalError.value = null;
  try {
    const id = String(pendingDeleteKey.value.id);
    await deleteApiKey(id);
    apiKeys.value = apiKeys.value.filter((k) => String(k.id) !== id);
    pendingDeleteKey.value = null;
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to delete API key.';
  } finally {
    busyAction.value = false;
  }
}

async function confirmRevokeSession(): Promise<void> {
  if (!pendingRevokeSession.value) return;
  const target = pendingRevokeSession.value;
  busyAction.value = true;
  modalError.value = null;
  try {
    const id = String(target.id);
    await revokeSession(id);
    sessions.value = sessions.value.filter((s) => String(s.id) !== id);
    mobilePushRefreshKey.value += 1;
    pendingRevokeSession.value = null;
    if (target.is_current) {
      await auth.logout();
      void router.replace({ path: '/login', query: { logged_out: '1' } });
    }
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to revoke session.';
  } finally {
    busyAction.value = false;
  }
}

async function handleRevokeOtherSessions(): Promise<void> {
  busyAction.value = true;
  modalError.value = null;
  feedbackMsg.value = '';
  try {
    const res = await revokeOtherSessions();
    confirmRevokeOthers.value = false;
    feedbackMsg.value = `Revoked ${res.revoked} other session(s).`;
    mobilePushRefreshKey.value += 1;
    await loadProfileSecurity();
  } catch (err) {
    modalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to revoke other sessions.';
  } finally {
    busyAction.value = false;
  }
}

async function onPasswordUpdated(message: string): Promise<void> {
  feedbackMsg.value = message;
  await loadProfileSecurity();
}

const emailNotificationsEnabled = computed(
  () => prefs.getSection<boolean>('email_notifications_enabled') !== false,
);
const savingEmailPref = ref(false);

async function toggleEmailNotifications(ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement;
  const checked = input.checked;
  const previous = prefs.getSection<boolean>('email_notifications_enabled');
  savingEmailPref.value = true;
  errorMsg.value = '';
  feedbackMsg.value = '';
  try {
    const ok = await prefs.setSection('email_notifications_enabled', checked, true);
    if (ok) {
      feedbackMsg.value = checked
        ? 'Email notifications for request updates enabled.'
        : 'Email notifications for request updates disabled.';
    } else {
      prefs.restoreSection('email_notifications_enabled', previous);
      input.checked = previous !== false;
      errorMsg.value = 'Unable to save email notification preference.';
    }
  } finally {
    savingEmailPref.value = false;
  }
}

const shareMatchmakerEnabled = computed(
  () => prefs.getSection<boolean>('share_watch_profile_in_household') !== false,
);
const savingMatchmakerPref = ref(false);

async function toggleMatchmakerSharing(ev: Event): Promise<void> {
  const input = ev.target as HTMLInputElement;
  const checked = input.checked;
  const previous = prefs.getSection<boolean>('share_watch_profile_in_household');
  savingMatchmakerPref.value = true;
  errorMsg.value = '';
  feedbackMsg.value = '';
  try {
    const ok = await prefs.setSection('share_watch_profile_in_household', checked, true);
    if (ok) {
      feedbackMsg.value = checked
        ? t('account.profile.matchmakerPrivacy.savedOn')
        : t('account.profile.matchmakerPrivacy.savedOff');
    } else {
      prefs.restoreSection('share_watch_profile_in_household', previous);
      input.checked = previous !== false;
      errorMsg.value = t('account.profile.matchmakerPrivacy.saveFailed');
    }
  } finally {
    savingMatchmakerPref.value = false;
  }
}

onMounted(() => {
  void auth.loadProviders();
  void prefs.load();
  void loadProfileSecurity();
});
</script>

<template>
  <div class="space-y-6 min-w-0">
    <div
      v-if="feedbackMsg"
      role="status"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft px-3.5 py-2.5 text-xs font-mono text-ok rounded-ui"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedbackMsg }}</span>
    </div>
    <div
      v-if="errorMsg"
      role="alert"
      class="border border-err/50 bg-err-soft px-3.5 py-2.5 text-xs text-err rounded-ui"
    >
      {{ errorMsg }}
    </div>

    <!-- Identity & Roles -->
    <section class="border border-border bg-card rounded-ui overflow-hidden">
      <div class="flex flex-wrap items-center justify-between gap-3 border-b border-border bg-obi px-4 py-3">
        <div class="flex items-center gap-3 min-w-0">
          <div
            class="flex h-10 w-10 shrink-0 items-center justify-center bg-accent text-sm font-semibold text-accent-fg font-mono rounded-ui"
          >
            {{ auth.initials }}
          </div>
          <div class="min-w-0">
            <h2 class="truncate text-sm font-semibold text-fg">
              {{ auth.principal?.username ?? 'Account' }}
            </h2>
            <p class="truncate text-xs text-muted">
              {{ auth.principal?.email || 'No email configured' }}
            </p>
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <RouterLink
            to="/account/rewind"
            class="inline-flex h-9 items-center gap-1.5 border border-border bg-card px-3 text-xs font-medium text-fg hover:border-border-strong rounded-ui"
          >
            <Sparkles class="h-3.5 w-3.5 text-muted" />
            Marquee Rewind
          </RouterLink>
          <RouterLink
            to="/account/appearance"
            class="inline-flex h-9 items-center gap-1.5 border border-border bg-card px-3 text-xs font-medium text-fg hover:border-border-strong rounded-ui"
          >
            <Palette class="h-3.5 w-3.5 text-muted" />
            Appearance &amp; Theme
          </RouterLink>
        </div>
      </div>

      <div class="grid gap-4 p-4 sm:grid-cols-2">
        <div class="space-y-1.5 min-w-0">
          <div class="font-mono text-[10px] uppercase tracking-wider text-muted">Roles</div>
          <div class="flex flex-wrap gap-1.5">
            <span
              v-for="role in auth.principal?.roles ?? []"
              :key="role"
              class="border border-border bg-chip px-2 py-0.5 font-mono text-[11px] font-medium text-fg rounded-ui"
            >
              {{ role }}
            </span>
            <span v-if="!auth.principal?.roles?.length" class="text-xs text-muted">None</span>
          </div>
        </div>

        <div class="space-y-1.5 min-w-0">
          <div class="font-mono text-[10px] uppercase tracking-wider text-muted">
            Effective Permissions ({{ auth.principal?.permissions?.length ?? 0 }})
          </div>
          <div class="flex flex-wrap gap-1">
            <span
              v-for="perm in auth.principal?.permissions ?? []"
              :key="perm"
              class="border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted rounded-ui"
            >
              {{ perm }}
            </span>
          </div>
        </div>
      </div>
    </section>

    <!-- Email Notification Preferences -->
    <section class="border border-border bg-card rounded-ui overflow-hidden">
      <div class="flex items-center gap-2 border-b border-border bg-obi px-4 py-2.5">
        <Mail class="h-3.5 w-3.5 text-muted shrink-0" />
        <h3 class="micro-label">EMAIL NOTIFICATIONS</h3>
      </div>
      <div class="p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3">
        <div class="space-y-0.5 min-w-0">
          <div class="text-xs font-medium text-fg">Request status updates</div>
          <p class="text-xs text-muted break-words">
            <template v-if="auth.principal?.email">
              Receive an email at
              <strong class="font-mono text-fg break-all">{{ auth.principal.email }}</strong>
              when your media requests are approved, declined, or become available.
            </template>
            <template v-else>
              No email address is currently configured on your account. Once an email address is
              added, this setting controls whether you receive request status emails.
            </template>
          </p>
        </div>
        <label class="inline-flex items-center gap-2 text-xs font-medium text-fg cursor-pointer select-none shrink-0">
          <input
            type="checkbox"
            :checked="emailNotificationsEnabled"
            :disabled="savingEmailPref"
            class="rounded border-border accent-accent"
            aria-label="Receive email notifications for request updates"
            @change="toggleEmailNotifications"
          />
          <span>{{ emailNotificationsEnabled ? 'Enabled' : 'Disabled' }}</span>
        </label>
      </div>
    </section>

    <MobilePushAccountCard :key="mobilePushRefreshKey" />

    <!-- Household Matchmaker Privacy -->
    <section class="border border-border bg-card rounded-ui overflow-hidden">
      <div class="flex items-center gap-2 border-b border-border bg-obi px-4 py-2.5">
        <Users class="h-3.5 w-3.5 text-muted shrink-0" />
        <h3 class="micro-label">{{ t('account.profile.matchmakerPrivacy.heading') }}</h3>
      </div>
      <div class="p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3">
        <div class="space-y-0.5 min-w-0">
          <div class="text-xs font-medium text-fg">{{ t('account.profile.matchmakerPrivacy.label') }}</div>
          <p class="text-xs text-muted break-words">
            {{ t('account.profile.matchmakerPrivacy.desc') }}
          </p>
        </div>
        <label class="inline-flex items-center gap-2 text-xs font-medium text-fg cursor-pointer select-none shrink-0">
          <input
            type="checkbox"
            :checked="shareMatchmakerEnabled"
            :disabled="savingMatchmakerPref"
            class="rounded border-border accent-accent"
            :aria-label="t('account.profile.matchmakerPrivacy.label')"
            @change="toggleMatchmakerSharing"
          />
          <span>
            {{
              shareMatchmakerEnabled
                ? t('account.profile.matchmakerPrivacy.enabled')
                : t('account.profile.matchmakerPrivacy.disabled')
            }}
          </span>
        </label>
      </div>
    </section>

    <MyListsSection
      @feedback="(msg) => { errorMsg = ''; feedbackMsg = msg; }"
      @error="(msg) => { feedbackMsg = ''; errorMsg = msg; }"
    />

    <ChangePasswordCard
      v-if="showLocalPasswordCard"
      @updated="onPasswordUpdated"
      @error="(msg) => (errorMsg = msg)"
    />

    <PersonalApiKeysCard
      :api-keys="apiKeys"
      :loading="loading"
      @created="(key) => (apiKeys = [key, ...apiKeys])"
      @updated="(updated) => (apiKeys = apiKeys.map((k) => (String(k.id) === String(updated.id) ? updated : k)))"
      @revoke="(k) => { modalError = null; pendingDeleteKey = k; }"
      @error="(msg) => (errorMsg = msg)"
    />

    <ActiveSessionsCard
      :sessions="sessions"
      :other-sessions-count="otherSessionsCount"
      :loading="loading"
      @pair-device="showPairDeviceModal = true"
      @revoke="(s) => { modalError = null; pendingRevokeSession = s; }"
      @revoke-others="modalError = null; confirmRevokeOthers = true"
    />

    <PairDeviceModal
      :open="showPairDeviceModal"
      @close="showPairDeviceModal = false; void loadProfileSecurity()"
      @paired="(msg) => { feedbackMsg = msg; errorMsg = ''; void loadProfileSecurity(); }"
    />

    <ConfirmModal
      :open="pendingDeleteKey !== null"
      title="Revoke API Key"
      :message="`Revoke API key '${pendingDeleteKey?.name ?? ''}'? Integrations using it will immediately lose access.`"
      confirm-label="Revoke Key"
      danger
      :busy="busyAction"
      :error="modalError"
      @close="pendingDeleteKey = null; modalError = null"
      @confirm="confirmDeleteKey"
    />

    <ConfirmModal
      :open="pendingRevokeSession !== null"
      title="Revoke Session"
      :message="
        pendingRevokeSession?.is_current
          ? 'Revoke your current browser session? You will be signed out immediately.'
          : 'Revoke this active session? That device will be signed out immediately.'
      "
      confirm-label="Revoke Session"
      danger
      :busy="busyAction"
      :error="modalError"
      @close="pendingRevokeSession = null; modalError = null"
      @confirm="confirmRevokeSession"
    />

    <ConfirmModal
      :open="confirmRevokeOthers"
      title="Revoke All Other Sessions"
      :message="`Sign out ${otherSessionsCount} other active session(s)? Your current browser session will remain signed in.`"
      confirm-label="Revoke Others"
      danger
      :busy="busyAction"
      :error="modalError"
      @close="confirmRevokeOthers = false; modalError = null"
      @confirm="handleRevokeOtherSessions"
    />
  </div>
</template>

<script setup lang="ts">
/**
 * Authentication & External Auth settings view (Local, OIDC, Plex, Jellyfin, Forward-Auth).
 * Delegates form state, dirty tracking, and rollback-safe saves to `useAuthSettings`.
 * Requires `system.settings` and `system.users` (interactive session) to mutate authentication
 * provider configurations.
 */
import { onBeforeUnmount, onMounted, ref } from 'vue';
import { onBeforeRouteLeave } from 'vue-router';
import { CheckCircle2, Loader2, RotateCcw, Save } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import JellyfinAuthTab from '@/components/settings/auth/JellyfinAuthTab.vue';
import LocalAuthTab from '@/components/settings/auth/LocalAuthTab.vue';
import PlexAuthModal from '@/components/settings/auth/PlexAuthModal.vue';
import PlexAuthTab from '@/components/settings/auth/PlexAuthTab.vue';
import SsoAuthTab from '@/components/settings/auth/SsoAuthTab.vue';
import SsoProviderModal from '@/components/settings/auth/SsoProviderModal.vue';
import { useAuthSettings } from '@/components/settings/auth/useAuthSettings';

const plexTabRef = ref<InstanceType<typeof PlexAuthTab> | null>(null);
const plexModalRef = ref<InstanceType<typeof PlexAuthModal> | null>(null);
const jellyfinTabRef = ref<InstanceType<typeof JellyfinAuthTab> | null>(null);

const {
  canEditAuthSettings,
  canManageExternalUsers,
  canManageUsers,
  activeTab,
  loading,
  saving,
  error,
  modalSaveError,
  feedback,
  hasOidcSecret,
  trustedProxiesConfigured,
  confirmDisableLocal,
  initialJellyfinServerId,
  jellyfinEmbyServers,
  form,
  isDirty,
  oidcRedirectUri,
  roleOptions,
  anyExternalEnabled,
  oidcConfigured,
  forwardConfigured,
  tabs,
  plexModalOpen,
  plexModalMode,
  plexModalMachineId,
  plexServerNames,
  pendingRemovePlexMachineId,
  removePlexError,
  ssoModalOpen,
  ssoModalMode,
  ssoModalKind,
  pendingRemoveSso,
  removeSsoError,
  pendingRevokeUser,
  busyRevokeId,
  revokeUserError,
  load,
  save,
  requestRevokeUser,
  closeRevokeModal,
  confirmRevokeUser,
  openAddSsoModal,
  openEditSsoModal,
  handleSaveOidc,
  handleSaveForward,
  requestRemoveSso,
  closeRemoveSsoModal,
  handleToggleSso,
  confirmRemoveSso,
  openAddPlexModal,
  openEditPlexModal,
  openPlexUsersModal,
  handlePlexServerDiscovered,
  handleSavePlex,
  handleTogglePlex,
  requestRemovePlexServer,
  closeRemovePlexModal,
  confirmRemovePlexServer,
} = useAuthSettings({
  reloadPlexTab: () => plexTabRef.value?.reloadUsers(),
  reloadPlexModal: () => plexModalRef.value?.reloadUsers(),
  reloadJellyfinTab: () => jellyfinTabRef.value?.reloadUsers(),
});

const leaveConfirmOpen = ref(false);
let resolveLeaveConfirm: ((allow: boolean) => void) | null = null;

function settleLeaveConfirm(allow: boolean): void {
  const resolve = resolveLeaveConfirm;
  resolveLeaveConfirm = null;
  leaveConfirmOpen.value = false;
  resolve?.(allow);
}

onBeforeRouteLeave(() => {
  if (!isDirty.value) return true;
  if (resolveLeaveConfirm) {
    resolveLeaveConfirm(false);
    resolveLeaveConfirm = null;
  }
  leaveConfirmOpen.value = true;
  return new Promise<boolean>((resolve) => {
    resolveLeaveConfirm = resolve;
  });
});

onBeforeUnmount(() => {
  if (resolveLeaveConfirm) {
    resolveLeaveConfirm(false);
    resolveLeaveConfirm = null;
  }
});

onMounted(() => void load());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <div class="flex flex-wrap items-start justify-between gap-2">
      <p class="text-sm text-muted">
        Configure local login, OIDC SSO, Plex, Jellyfin / Emby, and Reverse Proxy Forward-Auth.
      </p>
      <span
        v-if="isDirty"
        class="inline-flex items-center gap-1.5 rounded-chip border border-warn/40 bg-warn-soft px-2.5 py-1 font-mono text-[11px] font-semibold text-warn"
      >
        Unsaved changes
      </span>
    </div>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Authentication providers" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading auth settings…</div>

    <form v-else class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="() => save()">
      <div class="p-4 sm:p-5 space-y-5">
        <LocalAuthTab
          v-if="activeTab === 'local'"
          v-model:confirm-disable-local="confirmDisableLocal"
          :form="form"
          :any-external-enabled="anyExternalEnabled"
          :can-manage-users="canManageUsers"
          @select-tab="activeTab = $event"
        />

        <SsoAuthTab
          v-else-if="activeTab === 'sso'"
          :form="form"
          :oidc-configured="oidcConfigured"
          :forward-configured="forwardConfigured"
          :has-oidc-secret="hasOidcSecret"
          :trusted-proxies-configured="trustedProxiesConfigured"
          :busy="saving || !canManageUsers"
          @add="openAddSsoModal"
          @edit="openEditSsoModal"
          @toggle="handleToggleSso"
          @remove="requestRemoveSso"
        />

        <PlexAuthTab
          v-else-if="activeTab === 'plex'"
          ref="plexTabRef"
          :form="form"
          :can-edit-settings="canEditAuthSettings"
          :can-manage-users="canManageExternalUsers"
          :busy="saving || !canEditAuthSettings"
          :busy-revoke-id="busyRevokeId"
          :server-names="plexServerNames"
          @add="openAddPlexModal"
          @edit="openEditPlexModal"
          @view-users="openPlexUsersModal"
          @toggle="handleTogglePlex"
          @remove="requestRemovePlexServer"
          @revoke="(extId, label) => requestRevokeUser('plex', extId, label)"
        />

        <JellyfinAuthTab
          v-else
          ref="jellyfinTabRef"
          :form="form"
          :role-options="roleOptions"
          :can-edit-settings="canEditAuthSettings"
          :can-manage-users="canManageExternalUsers"
          :jellyfin-emby-servers="jellyfinEmbyServers"
          :initial-server-id="initialJellyfinServerId"
          :busy-revoke-id="busyRevokeId"
          @feedback="feedback = $event"
          @error="error = $event"
          @revoke="(extId, label) => requestRevokeUser('jellyfin', extId, label)"
        />
      </div>

      <footer
        v-if="(activeTab !== 'sso' && activeTab !== 'plex') || isDirty"
        class="border-t border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2"
      >
        <button
          v-if="isDirty"
          type="button"
          class="btn btn-sm"
          :disabled="saving"
          @click="load"
        >
          <RotateCcw class="h-3.5 w-3.5" />
          <span>Discard</span>
        </button>
        <div v-else class="text-[11px] font-mono text-muted">
          {{
            canManageUsers
              ? 'Changes apply immediately after saving.'
              : 'Read-only: modifying authentication settings requires an interactive Admin session with system.users.'
          }}
        </div>
        <button type="submit" class="btn btn-primary" :disabled="saving || !canManageUsers">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Auth Settings</span>
        </button>
      </footer>
    </form>

    <SsoProviderModal
      :open="ssoModalOpen"
      :mode="ssoModalMode"
      :initial-kind="ssoModalKind"
      :oidc-configured="oidcConfigured"
      :forward-configured="forwardConfigured"
      :form="form"
      :oidc-redirect-uri="oidcRedirectUri"
      :has-oidc-secret="hasOidcSecret"
      :trusted-proxies-configured="trustedProxiesConfigured"
      :role-options="roleOptions"
      :saving="saving"
      :save-error="modalSaveError"
      @close="ssoModalOpen = false"
      @save-oidc="handleSaveOidc"
      @save-forward="handleSaveForward"
    />

    <PlexAuthModal
      ref="plexModalRef"
      :open="plexModalOpen"
      :mode="plexModalMode"
      :target-machine-id="plexModalMachineId"
      :target-server-name="plexModalMachineId ? plexServerNames[plexModalMachineId] ?? null : null"
      :form="form"
      :role-options="roleOptions"
      :can-manage-users="canManageExternalUsers"
      :saving="saving"
      :save-error="modalSaveError"
      :busy-revoke-id="busyRevokeId"
      @close="plexModalOpen = false"
      @save="handleSavePlex"
      @revoke="(extId, label) => requestRevokeUser('plex', extId, label)"
      @users-changed="plexTabRef?.reloadUsers()"
      @server-discovered="handlePlexServerDiscovered"
    />

    <ConfirmModal
      :open="Boolean(pendingRemovePlexMachineId)"
      title="Remove Plex Auth Server?"
      :message="
        pendingRemovePlexMachineId
          ? `Remove Plex server '${plexServerNames[pendingRemovePlexMachineId] || pendingRemovePlexMachineId}' from allowed Plex authentication servers?`
          : null
      "
      confirm-label="Remove Server"
      danger
      :busy="saving"
      :error="removePlexError"
      @close="closeRemovePlexModal"
      @confirm="confirmRemovePlexServer"
    />

    <ConfirmModal
      :open="Boolean(pendingRemoveSso)"
      title="Remove OIDC / SSO Provider?"
      :message="
        pendingRemoveSso === 'oidc'
          ? 'This will disable OIDC / SSO and clear its issuer URL, client ID, client secret, and group mappings.'
          : 'This will disable Reverse Proxy Forward-Auth and reset its header configuration and group mappings.'
      "
      confirm-label="Remove Provider"
      danger
      :busy="saving"
      :error="removeSsoError"
      @close="closeRemoveSsoModal"
      @confirm="confirmRemoveSso"
    />

    <ConfirmModal
      :open="Boolean(pendingRevokeUser)"
      title="Revoke External User Access"
      :message="
        pendingRevokeUser
          ? `Revoke ${pendingRevokeUser.provider === 'plex' ? 'Plex' : 'Jellyfin / Emby'} sign-in access for '${pendingRevokeUser.label}'?`
          : null
      "
      confirm-label="Revoke Access"
      danger
      :busy="Boolean(busyRevokeId)"
      :error="revokeUserError"
      @close="closeRevokeModal"
      @confirm="confirmRevokeUser"
    />

    <ConfirmModal
      :open="leaveConfirmOpen"
      title="Leave Without Saving?"
      message="You have unsaved authentication changes. Leaving this page will discard those changes."
      confirm-label="Leave Without Saving"
      cancel-label="Stay"
      danger
      @close="settleLeaveConfirm(false)"
      @confirm="settleLeaveConfirm(true)"
    />
  </div>
</template>

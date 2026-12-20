<script setup lang="ts">
/**
 * Admin Requests Settings view orchestrating global defaults, role policies, per-user
 * requester overrides, shareable invites, and bulk Plex user import modals.
 * Requires `requests.manage` (and `users.manage` for user creation/editing).
 */
import { computed, onMounted, reactive, ref } from 'vue';
import { RouterLink } from 'vue-router';
import { AlertCircle, CheckCircle2, Loader2, Shield } from 'lucide-vue-next';
import PageTabs from '@/components/primitives/PageTabs.vue';
import AddRequesterUserModal from '@/components/settings/requests/AddRequesterUserModal.vue';
import BulkPlexImportModal from '@/components/settings/requests/BulkPlexImportModal.vue';
import InvitesModal from '@/components/settings/requests/InvitesModal.vue';
import RequestDefaultsAndRolesTab, {
  type GeneralRequestDefaultsForm,
} from '@/components/settings/requests/RequestDefaultsAndRolesTab.vue';
import RequesterUsersTab from '@/components/settings/requests/RequesterUsersTab.vue';
import RolePolicyEditorModal from '@/components/settings/requests/RolePolicyEditorModal.vue';
import UserRequestPolicyModal from '@/components/settings/requests/UserRequestPolicyModal.vue';
import { isPrivilegedRole } from '@/components/settings/requests/policyHelpers';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import {
  grantExternalAuthUser,
  listPlexAuthUsers,
  type ExternalServerUserResponse,
} from '@/api/settings';
import {
  getRequestSettings,
  listInvites,
  listRoleRequestPolicies,
  listUserRequestPolicies,
  updateRequestSettings,
  type RoleRequestPolicyResponse,
  type UserRequestPolicyResponse,
} from '@/api/requests';
import { errorMessage } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

type TabKey = 'users' | 'defaults';

const auth = useAuthStore();
const canViewSystemSettings = computed(() => auth.hasPermission('system.settings'));
const canViewSettings = computed(
  () => canViewSystemSettings.value || auth.hasPermission('requests.manage'),
);
const canEditSettings = computed(() => canViewSystemSettings.value && auth.canWrite);
const canEditPolicies = computed(
  () => auth.hasPermission('system.users') || auth.hasPermission('requests.manage'),
);
const canWritePolicies = computed(() => canEditPolicies.value && auth.canWrite);
const canManageIamUsers = computed(() => auth.hasPermission('system.users') && auth.canWrite);

const activeTab = ref<TabKey>('users');
const loading = ref(true);
const loadError = ref('');
const feedback = ref('');
const actionError = ref('');

const profiles = ref<QualityProfileResponse[]>([]);
const rolePolicies = ref<RoleRequestPolicyResponse[]>([]);
const userPolicies = ref<UserRequestPolicyResponse[]>([]);
const activeInvitesCount = ref(0);

// Discovered Plex server users (persisted from Plex Auth / Bulk Plex Import)
const plexServerUsers = ref<ExternalServerUserResponse[]>([]);
const loadingPlexUsers = ref(false);
const plexRoleSelection = reactive<Record<string, string>>({});
const importingPlexId = ref<string | null>(null);

// Global defaults form
const savingGeneral = ref(false);
const generalForm = reactive<GeneralRequestDefaultsForm>({
  enabled: true,
  movie_limit: 0,
  movie_window_days: 7,
  tv_limit: 0,
  tv_window_days: 7,
  tv_quota_mode: 'series',
  allow_requester_note: true,
  auto_search_on_approve: true,
  plex_watchlist_sync_enabled: false,
  plex_watchlist_sync_interval_secs: 1800,
});

// Modals
const plexImportOpen = ref(false);
const invitesOpen = ref(false);
const inviteTargetPlexUser = ref<ExternalServerUserResponse | null>(null);
const addUserOpen = ref(false);
const editingRole = ref<RoleRequestPolicyResponse | null>(null);
const editingUser = ref<UserRequestPolicyResponse | null>(null);

function openInvitesModal(target: ExternalServerUserResponse | null = null): void {
  inviteTargetPlexUser.value = target;
  invitesOpen.value = true;
}

const requesterRolePolicies = computed(() =>
  rolePolicies.value.filter(
    (rp) => !isPrivilegedRole(rp) && rp.permissions.includes('requests.create'),
  ),
);

const requesterRoleNames = computed(() => {
  const names = requesterRolePolicies.value.map((r) => r.role_name);
  return names.length > 0 ? names : ['Requester'];
});

const unlinkedPlexUsers = computed(() =>
  plexServerUsers.value.filter((u) => !u.linked_user_id),
);

const privilegedRoleIds = computed(() => {
  const s = new Set<string>();
  for (const rp of rolePolicies.value) {
    if (isPrivilegedRole(rp)) s.add(String(rp.role_id));
  }
  return s;
});

const privilegedRoleNames = computed(() => {
  const s = new Set<string>(['Admin', 'Moderator']);
  for (const rp of rolePolicies.value) {
    if (isPrivilegedRole(rp)) s.add(rp.role_name);
  }
  return s;
});

const requesterUsers = computed(() =>
  userPolicies.value.filter(
    (u) =>
      !u.role_ids.some((id) => privilegedRoleIds.value.has(String(id))) &&
      !u.roles.some((r) => privilegedRoleNames.value.has(r)),
  ),
);

const hiddenStaffCount = computed(() =>
  Math.max(0, userPolicies.value.length - requesterUsers.value.length),
);

const tabs = computed(() => [
  { id: 'users', label: 'Requester Users', count: requesterUsers.value.length || undefined },
  {
    id: 'defaults',
    label: 'Defaults & Roles',
    count: requesterRolePolicies.value.length || undefined,
  },
]);

const profileNameMap = computed(() => {
  const m = new Map<string, string>();
  for (const p of profiles.value) {
    m.set(String(p.id), p.name);
  }
  return m;
});

const rolePolicyById = computed(() => {
  const m = new Map<string, RoleRequestPolicyResponse>();
  for (const rp of rolePolicies.value) {
    m.set(String(rp.role_id), rp);
  }
  return m;
});

async function loadPlexUsers(): Promise<void> {
  if (!canManageIamUsers.value || !canViewSystemSettings.value) {
    plexServerUsers.value = [];
    return;
  }
  loadingPlexUsers.value = true;
  try {
    const res = await listPlexAuthUsers({});
    plexServerUsers.value = res.server_users ?? [];
    const defaultRole = requesterRoleNames.value.includes('Requester')
      ? 'Requester'
      : requesterRoleNames.value[0] ?? 'Requester';
    for (const u of plexServerUsers.value) {
      if (
        !plexRoleSelection[u.external_id] ||
        !requesterRoleNames.value.includes(plexRoleSelection[u.external_id]!)
      ) {
        plexRoleSelection[u.external_id] = defaultRole;
      }
    }
  } catch {
    plexServerUsers.value = [];
  } finally {
    loadingPlexUsers.value = false;
  }
}

async function importDiscoveredPlexUser(u: ExternalServerUserResponse): Promise<void> {
  if (importingPlexId.value) return;
  importingPlexId.value = u.external_id;
  actionError.value = '';
  feedback.value = '';
  try {
    const selected = plexRoleSelection[u.external_id];
    const role =
      selected && requesterRoleNames.value.includes(selected)
        ? selected
        : requesterRoleNames.value[0] ?? 'Requester';
    await grantExternalAuthUser('plex', {
      external_id: u.external_id,
      external_username: u.username,
      external_email: u.email ?? null,
      mode: 'create',
      role,
    });
    feedback.value = `Imported Plex user "${u.username}" as ${role}.`;
    await loadAll();
  } catch (err) {
    actionError.value = errorMessage(err, `Failed to import Plex user "${u.username}".`);
  } finally {
    importingPlexId.value = null;
  }
}

async function loadAll(): Promise<void> {
  loading.value = true;
  loadError.value = '';
  try {
    const [cfgRes, profRes, rolesRes, usersRes, invitesRes] = await Promise.allSettled([
      canViewSettings.value ? getRequestSettings() : Promise.resolve(null),
      listQualityProfiles(),
      canEditPolicies.value ? listRoleRequestPolicies() : Promise.resolve([]),
      canEditPolicies.value ? listUserRequestPolicies() : Promise.resolve([]),
      canEditPolicies.value ? listInvites() : Promise.resolve([]),
    ]);

    if (cfgRes.status === 'fulfilled' && cfgRes.value) {
      const cfg = cfgRes.value;
      generalForm.enabled = cfg.enabled;
      generalForm.movie_limit = cfg.movie_limit;
      generalForm.movie_window_days = cfg.movie_window_days;
      generalForm.tv_limit = cfg.tv_limit;
      generalForm.tv_window_days = cfg.tv_window_days;
      generalForm.tv_quota_mode = cfg.tv_quota_mode;
      generalForm.allow_requester_note = cfg.allow_requester_note;
      generalForm.auto_search_on_approve = cfg.auto_search_on_approve;
      generalForm.plex_watchlist_sync_enabled = cfg.plex_watchlist_sync_enabled;
      generalForm.plex_watchlist_sync_interval_secs = cfg.plex_watchlist_sync_interval_secs;
    } else if (cfgRes.status === 'rejected') {
      loadError.value = errorMessage(cfgRes.reason, 'Failed to load request settings.');
    }

    if (profRes.status === 'fulfilled') profiles.value = profRes.value;
    if (rolesRes.status === 'fulfilled') rolePolicies.value = rolesRes.value;
    if (usersRes.status === 'fulfilled') userPolicies.value = usersRes.value;
    if (invitesRes.status === 'fulfilled') {
      activeInvitesCount.value = invitesRes.value.filter((i) => i.status === 'active').length;
    }
  } finally {
    loading.value = false;
  }
  void loadPlexUsers();
}

async function saveGeneral(): Promise<void> {
  if (savingGeneral.value) return;
  savingGeneral.value = true;
  actionError.value = '';
  feedback.value = '';
  try {
    await updateRequestSettings({
      enabled: generalForm.enabled,
      movie_limit: Math.max(0, Math.trunc(Number(generalForm.movie_limit) || 0)),
      movie_window_days: Math.max(
        1,
        Math.min(365, Math.trunc(Number(generalForm.movie_window_days) || 7)),
      ),
      tv_limit: Math.max(0, Math.trunc(Number(generalForm.tv_limit) || 0)),
      tv_window_days: Math.max(
        1,
        Math.min(365, Math.trunc(Number(generalForm.tv_window_days) || 7)),
      ),
      tv_quota_mode: generalForm.tv_quota_mode,
      allow_requester_note: generalForm.allow_requester_note,
      auto_search_on_approve: generalForm.auto_search_on_approve,
      plex_watchlist_sync_enabled: generalForm.plex_watchlist_sync_enabled,
      plex_watchlist_sync_interval_secs: Math.max(
        300,
        Math.trunc(Number(generalForm.plex_watchlist_sync_interval_secs) || 1800),
      ),
    });
    feedback.value = 'Global request defaults saved.';
    await loadAll();
  } catch (err) {
    actionError.value = errorMessage(err, 'Failed to save request defaults.');
  } finally {
    savingGeneral.value = false;
  }
}

async function onUserCreated(message: string): Promise<void> {
  addUserOpen.value = false;
  actionError.value = '';
  feedback.value = message;
  await loadAll();
}

async function onUserCreatePartialError(message: string): Promise<void> {
  addUserOpen.value = false;
  feedback.value = '';
  actionError.value = message;
  await loadAll();
}

async function onRolePolicySaved(roleName: string): Promise<void> {
  editingRole.value = null;
  actionError.value = '';
  feedback.value = `Updated request policy for role "${roleName}".`;
  await loadAll();
}

async function onUserPolicySaved(username: string): Promise<void> {
  editingUser.value = null;
  actionError.value = '';
  feedback.value = `Updated request access for "${username}".`;
  await loadAll();
}

async function onPlexUsersImported(count: number): Promise<void> {
  feedback.value = `Imported ${count} Plex user(s).`;
  await loadAll();
}

onMounted(() => void loadAll());
</script>

<template>
  <div class="space-y-4 max-w-5xl min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-sm text-muted">
        Manage requester accounts, Plex imports, shareable invite links, allowed quality profiles, and rolling quotas.
      </p>
      <RouterLink
        to="/settings/iam"
        class="inline-flex items-center gap-1.5 text-xs font-medium text-accent hover:underline shrink-0"
      >
        <Shield class="h-3.5 w-3.5" />
        <span>Advanced IAM &amp; RBAC →</span>
      </RouterLink>
    </div>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Request settings tabs" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <div
      v-if="actionError || loadError"
      class="flex items-start gap-2 border border-err/40 bg-err-soft text-err px-3.5 py-2 rounded-ui text-xs"
      role="alert"
    >
      <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
      <span>{{ actionError || loadError }}</span>
    </div>

    <div v-if="loading" class="py-12 flex items-center justify-center gap-2 text-xs font-mono text-muted">
      <Loader2 class="h-4 w-4 animate-spin" />
      <span>Loading request configuration…</span>
    </div>

    <RequesterUsersTab
      v-else-if="activeTab === 'users'"
      :requester-users="requesterUsers"
      :hidden-staff-count="hiddenStaffCount"
      :role-policy-by-id="rolePolicyById"
      :profile-name-map="profileNameMap"
      :active-invites-count="activeInvitesCount"
      :unlinked-plex-users="unlinkedPlexUsers"
      :requester-role-names="requesterRoleNames"
      :plex-role-selection="plexRoleSelection"
      :loading-plex-users="loadingPlexUsers"
      :importing-plex-id="importingPlexId"
      :can-manage-iam-users="canManageIamUsers"
      :can-view-system-settings="canViewSystemSettings"
      :can-edit-policies="canEditPolicies"
      :can-write-policies="canWritePolicies"
      @open-add-user="addUserOpen = true"
      @open-plex-import="plexImportOpen = true"
      @open-invites="openInvitesModal"
      @edit-user="editingUser = $event"
      @refresh-plex="loadPlexUsers"
      @import-plex-user="importDiscoveredPlexUser"
      @update-plex-role="(id, role) => (plexRoleSelection[id] = role)"
    />

    <RequestDefaultsAndRolesTab
      v-else
      :form="generalForm"
      :requester-role-policies="requesterRolePolicies"
      :profile-name-map="profileNameMap"
      :saving-general="savingGeneral"
      :can-edit-settings="canEditSettings"
      :can-write-policies="canWritePolicies"
      @save-general="saveGeneral"
      @edit-role="editingRole = $event"
    />

    <AddRequesterUserModal
      :open="addUserOpen"
      :profiles="profiles"
      :requester-role-policies="requesterRolePolicies"
      :role-policy-by-id="rolePolicyById"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="addUserOpen = false"
      @created="onUserCreated"
      @partial-error="onUserCreatePartialError"
    />

    <RolePolicyEditorModal
      :role="editingRole"
      :profiles="profiles"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="editingRole = null"
      @saved="onRolePolicySaved"
    />

    <UserRequestPolicyModal
      :user="editingUser"
      :profiles="profiles"
      :role-policy-by-id="rolePolicyById"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="editingUser = null"
      @saved="onUserPolicySaved"
    />

    <BulkPlexImportModal
      :open="plexImportOpen"
      :profiles="profiles"
      :role-policies="requesterRolePolicies"
      :tv-quota-mode="generalForm.tv_quota_mode"
      @close="plexImportOpen = false"
      @imported="onPlexUsersImported"
    />

    <InvitesModal
      :open="invitesOpen"
      :profiles="profiles"
      :role-policies="requesterRolePolicies"
      :tv-quota-mode="generalForm.tv_quota_mode"
      :plex-users="unlinkedPlexUsers"
      :initial-target-plex-user="inviteTargetPlexUser"
      @close="invitesOpen = false; inviteTargetPlexUser = null"
      @changed="(cnt) => (activeInvitesCount = cnt)"
    />
  </div>
</template>

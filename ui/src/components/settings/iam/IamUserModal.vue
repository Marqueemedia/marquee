<script setup lang="ts">
/**
 * Create / Edit User modal for `/settings/iam`.
 * Owns credential inputs, manual & IdP role badges, per-user overrides (normalizing `'deny'` on
 * Admin promotion), external identity unlinking, and `userSessionsSeq`-guarded session revocation.
 */
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import { AlertTriangle, Eye, EyeOff, Laptop, Link2Off } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { getCurrentUser } from '@/api/auth';
import {
  createUser,
  listUserSessionsAdmin,
  revokeUserIdentityAdmin,
  setUserOverrides,
  updateUser,
  type PermissionEffect,
  type RoleResponse,
  type UserIdentityResponse,
  type UserResponse,
  type UserSessionResponse,
} from '@/api/iam';
import { revokeSession } from '@/api/security';
import {
  loginIdentities,
  MANUAL_ROLE_SOURCES,
  PERMISSION_META,
} from '@/components/settings/iam/permissions';
import { ApiClientError } from '@/lib/api';
import { formatDateTime } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';

const props = defineProps<{
  open: boolean;
  user: UserResponse | null;
  roles: RoleResponse[];
  isSelf: boolean;
  isActorAdmin?: boolean;
  canAssignRole: (role: RoleResponse) => boolean;
  canGrantPermission: (perm: string) => boolean;
}>();

const emit = defineEmits<{
  close: [];
  saved: [message: string];
  identitiesChanged: [];
}>();

const auth = useAuthStore();
const userEditId = ref<string | null>(null);
const saving = ref(false);
const modalError = ref('');
const showPassword = ref(false);
const userSessions = ref<UserSessionResponse[]>([]);
const loadingSessions = ref(false);
const busySessionId = ref<string | null>(null);
const busyIdentityId = ref<string | null>(null);
const initialRoleIds = ref<string[]>([]);
const initialOverrides = ref<Record<string, PermissionEffect | 'default'>>({});
let userSessionsSeq = 0;

const form = reactive({
  username: '',
  email: '',
  password: '',
  disabled: false,
  role_ids: [] as string[],
  overrides: {} as Record<string, PermissionEffect | 'default'>,
});

const idpRoles = computed(() =>
  (props.user?.role_assignments ?? []).filter((a) => !MANUAL_ROLE_SOURCES.has(a.source)),
);

const editingUserIsAdmin = computed(() => {
  const adminRole = props.roles.find((r) => r.name === 'Admin');
  if (adminRole && form.role_ids.includes(String(adminRole.id))) return true;
  return idpRoles.value.some((a) => a.role_name === 'Admin');
});

watch(editingUserIsAdmin, (isAdmin) => {
  if (!isAdmin) return;
  for (const key of Object.keys(form.overrides)) {
    if (form.overrides[key] === 'deny') {
      form.overrides[key] = 'default';
    }
  }
});

function resetOverridesMap(u?: UserResponse | null): void {
  const map: Record<string, PermissionEffect | 'default'> = {};
  for (const p of PERMISSION_META) {
    map[p.key] = 'default';
  }
  if (u?.overrides) {
    for (const ov of u.overrides) {
      map[ov.permission] = ov.effect;
    }
  }
  form.overrides = map;
}

function pickDefaultNewUserRoleId(): string[] {
  const preferredOrder = ['Viewer', 'Requester', 'User'];
  for (const name of preferredOrder) {
    const found = props.roles.find((r) => r.name === name && props.canAssignRole(r));
    if (found) return [String(found.id)];
  }
  const nonAdmin = props.roles.find((r) => r.name !== 'Admin' && props.canAssignRole(r));
  return nonAdmin ? [String(nonAdmin.id)] : [];
}

async function loadSessions(userId: string): Promise<void> {
  const seq = ++userSessionsSeq;
  loadingSessions.value = true;
  try {
    const list = await listUserSessionsAdmin(userId);
    if (seq !== userSessionsSeq || !props.open || userEditId.value !== userId) return;
    userSessions.value = list;
  } catch {
    if (seq !== userSessionsSeq || !props.open || userEditId.value !== userId) return;
    userSessions.value = [];
  } finally {
    if (seq === userSessionsSeq) {
      loadingSessions.value = false;
    }
  }
}

watch(
  () => [props.open, props.user?.id] as const,
  ([open]) => {
    userSessionsSeq += 1;
    userSessions.value = [];
    loadingSessions.value = false;
    modalError.value = '';
    showPassword.value = false;
    if (!open) {
      userEditId.value = null;
      return;
    }
    const u = props.user;
    if (u) {
      userEditId.value = String(u.id);
      form.username = u.username;
      form.email = u.email ?? '';
      form.password = '';
      form.disabled = u.disabled;
      const assignments = u.role_assignments ?? [];
      if (assignments.length > 0) {
        form.role_ids = Array.from(
          new Set(
            assignments
              .filter((a) => MANUAL_ROLE_SOURCES.has(a.source))
              .map((a) => String(a.role_id)),
          ),
        );
      } else {
        form.role_ids = props.roles
          .filter((r) => u.roles.includes(r.name))
          .map((r) => String(r.id));
      }
      initialRoleIds.value = [...form.role_ids];
      resetOverridesMap(u);
      initialOverrides.value = { ...form.overrides };
      void loadSessions(String(u.id));
    } else {
      userEditId.value = null;
      form.username = '';
      form.email = '';
      form.password = '';
      form.disabled = false;
      form.role_ids = pickDefaultNewUserRoleId();
      initialRoleIds.value = [];
      resetOverridesMap(null);
      initialOverrides.value = { ...form.overrides };
    }
  },
  { immediate: true },
);

onBeforeUnmount(() => {
  userSessionsSeq += 1;
});

function toggleRoleId(r: RoleResponse): void {
  if ((props.isSelf && !props.isActorAdmin) || !props.canAssignRole(r)) return;
  const id = String(r.id);
  const idx = form.role_ids.indexOf(id);
  if (idx >= 0) form.role_ids.splice(idx, 1);
  else form.role_ids.push(id);
}

async function handleRevokeSession(sessionId: string): Promise<void> {
  if (!userEditId.value) return;
  busySessionId.value = sessionId;
  modalError.value = '';
  try {
    await revokeSession(sessionId);
    userSessions.value = userSessions.value.filter((s) => s.id !== sessionId);
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to revoke session.';
  } finally {
    busySessionId.value = null;
  }
}

async function handleUnlinkIdentity(ident: UserIdentityResponse): Promise<void> {
  if (!userEditId.value) return;
  busyIdentityId.value = String(ident.id);
  modalError.value = '';
  try {
    await revokeUserIdentityAdmin(userEditId.value, String(ident.id));
    emit('identitiesChanged');
  } catch (err) {
    modalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to unlink external identity.';
  } finally {
    busyIdentityId.value = null;
  }
}

async function saveUser(): Promise<void> {
  if (saving.value) return;
  if (!form.username.trim()) {
    modalError.value = 'Username is required.';
    return;
  }
  saving.value = true;
  modalError.value = '';
  const editedSelf = props.isSelf;
  let userPersisted = false;
  try {
    let targetUserId = userEditId.value;
    if (targetUserId) {
      const rolesChanged =
        [...form.role_ids].sort().join(',') !== [...initialRoleIds.value].sort().join(',');
      await updateUser(targetUserId, {
        username: form.username.trim(),
        email: form.email.trim() || null,
        password: form.password.trim() || undefined,
        disabled: editedSelf ? false : form.disabled,
        role_ids: rolesChanged ? form.role_ids : undefined,
      });
      userPersisted = true;
    } else {
      const created = await createUser({
        username: form.username.trim(),
        email: form.email.trim() || null,
        password: form.password.trim() || null,
        disabled: form.disabled,
        role_ids: form.role_ids,
      });
      targetUserId = String(created.id);
      userEditId.value = targetUserId;
      userPersisted = true;
    }

    const overridesChanged = PERMISSION_META.some(
      (p) => form.overrides[p.key] !== initialOverrides.value[p.key],
    );
    if (overridesChanged) {
      const overrideList = Object.entries(form.overrides)
        .filter(([, eff]) => eff === 'grant' || eff === 'deny')
        .map(([permission, effect]) => ({ permission, effect: effect as PermissionEffect }));
      await setUserOverrides(targetUserId, { overrides: overrideList });
    }

    if (editedSelf) {
      try {
        const refreshed = await getCurrentUser();
        auth.syncPrincipal(refreshed);
      } catch {
        // Keep current principal if refresh fails
      }
    }

    emit('saved', `Saved user "${form.username.trim()}".`);
    emit('close');
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to save user.';
    if (userPersisted) {
      emit('identitiesChanged');
    }
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="userEditId ? 'Edit User & Access' : 'Add User'"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="iam-user-form" class="space-y-4" @submit.prevent="saveUser">
      <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>
      <div
        v-if="isSelf"
        class="flex items-start gap-2 rounded-ui border border-warn/40 bg-warn-soft p-3 text-xs text-warn"
        role="status"
      >
        <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
        <span>You are editing your own account. Disabling yourself is blocked to prevent self-lockout.<template v-if="!isActorAdmin"> Non-Admin users cannot change their own role assignments or permission overrides.</template></span>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Username</span>
          <input v-model="form.username" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Email</span>
          <input v-model="form.email" type="email" class="field text-base sm:text-sm" />
        </label>
      </div>

      <label class="block space-y-1">
        <span class="micro-label">Password {{ userEditId ? '(leave blank to keep)' : '' }}</span>
        <div class="relative">
          <input
            v-model="form.password"
            :type="showPassword ? 'text' : 'password'"
            class="field text-base sm:text-sm pr-10"
            autocomplete="new-password"
          />
          <button
            type="button"
            class="absolute right-2.5 top-1/2 -translate-y-1/2 text-muted hover:text-fg"
            :aria-label="showPassword ? 'Hide password' : 'Show password'"
            :aria-pressed="showPassword"
            @click="showPassword = !showPassword"
          >
            <EyeOff v-if="showPassword" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
      </label>

      <div class="space-y-1.5">
        <span class="micro-label">Manual Roles</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="r in roles"
            :key="String(r.id)"
            type="button"
            class="px-2.5 py-1 text-xs font-mono border rounded-chip cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed"
            :class="form.role_ids.includes(String(r.id)) ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-bg text-muted'"
            :disabled="(isSelf && !isActorAdmin) || !canAssignRole(r)"
            :title="isSelf && !isActorAdmin ? 'Non-Admin users cannot modify their own role assignments' : !canAssignRole(r) ? 'Requires holding all permissions in this role (or Admin for system roles)' : r.name"
            @click="toggleRoleId(r)"
          >
            {{ r.name }}
          </button>
        </div>
        <div v-if="idpRoles.length > 0" class="flex flex-wrap items-center gap-1.5 pt-1 text-[11px] text-muted">
          <span class="font-mono uppercase text-[10px]">Synced via IdP:</span>
          <span
            v-for="a in idpRoles"
            :key="`${a.role_id}-${a.source}`"
            class="px-2 py-0.5 font-mono text-[10px] border border-accent/40 bg-obi text-fg rounded-chip"
            title="Managed automatically by your identity provider group mappings"
          >
            {{ a.role_name }} ({{ a.source }})
          </span>
        </div>
      </div>

      <div class="space-y-2 border-t border-border pt-3">
        <div class="micro-label">PER-USER PERMISSION OVERRIDES</div>
        <p class="text-xs text-muted">
          Override role permissions for this user. <strong>Deny</strong> always takes precedence over role grants.
        </p>
        <div class="divide-y divide-border border border-border rounded-ui bg-bg max-h-56 overflow-y-auto">
          <div
            v-for="p in PERMISSION_META"
            :key="p.key"
            class="px-3 py-2 flex items-center justify-between gap-2 text-xs"
          >
            <div class="min-w-0">
              <div class="font-medium text-fg">{{ p.label }}</div>
              <div class="font-mono text-[10px] text-muted">{{ p.key }}</div>
            </div>
            <select
              v-model="form.overrides[p.key]"
              class="field w-auto max-w-full text-base sm:text-xs py-1"
              :disabled="(isSelf && !isActorAdmin) || !canGrantPermission(p.key)"
              :title="isSelf && !isActorAdmin ? 'Non-Admin users cannot modify their own permission overrides' : !canGrantPermission(p.key) ? 'Requires holding this permission' : p.label"
              :aria-label="`Override for ${p.label}`"
            >
              <option value="default">Inherit Role</option>
              <option value="grant">Allow</option>
              <option value="deny" :disabled="editingUserIsAdmin">Deny</option>
            </select>
          </div>
        </div>
      </div>

      <div
        v-if="user && loginIdentities(user).length > 0"
        class="space-y-2 border-t border-border pt-3"
      >
        <div class="micro-label">LINKED EXTERNAL IDENTITIES</div>
        <div class="divide-y divide-border border border-border rounded-ui bg-bg">
          <div
            v-for="ident in loginIdentities(user)"
            :key="String(ident.id)"
            class="px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs"
          >
            <div class="min-w-0 flex-1 space-y-0.5">
              <div class="flex items-center gap-2">
                <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 text-accent rounded-chip">
                  {{ ident.provider }}
                </span>
                <span class="font-mono text-fg truncate">{{ ident.provider_subject }}</span>
              </div>
              <div v-if="ident.provider_issuer" class="font-mono text-[10px] text-muted truncate">
                Issuer: {{ ident.provider_issuer }}
              </div>
            </div>
            <button
              type="button"
              class="btn btn-sm text-err shrink-0"
              :disabled="busyIdentityId === String(ident.id)"
              @click="handleUnlinkIdentity(ident)"
            >
              <Link2Off class="h-3.5 w-3.5" />
              <span>Unlink</span>
            </button>
          </div>
        </div>
      </div>

      <div v-if="userEditId" class="space-y-2 border-t border-border pt-3">
        <div class="flex items-center gap-1.5 micro-label">
          <Laptop class="h-3.5 w-3.5 text-muted" />
          <span>ACTIVE SESSIONS ({{ userSessions.length }})</span>
        </div>
        <div v-if="loadingSessions" class="text-xs font-mono text-muted">
          Loading sessions…
        </div>
        <div v-else-if="userSessions.length === 0" class="text-xs text-muted">
          No active sessions for this user.
        </div>
        <div v-else class="divide-y divide-border border border-border rounded-ui bg-bg max-h-48 overflow-y-auto">
          <div
            v-for="s in userSessions"
            :key="s.id"
            class="px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs"
          >
            <div class="min-w-0 space-y-0.5 font-mono">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="text-fg truncate">{{ s.user_agent || 'Browser session' }}</span>
                <span
                  v-if="s.auth_provider"
                  class="px-1.5 py-0.5 text-[10px] uppercase border border-border bg-obi text-muted rounded-chip"
                >
                  {{ s.auth_provider }}
                </span>
              </div>
              <div class="text-[10px] text-muted">
                IP {{ s.ip_address || 'unknown' }} · Expires {{ formatDateTime(s.expires_at) }}
              </div>
            </div>
            <button
              type="button"
              class="btn btn-sm text-err shrink-0"
              :disabled="busySessionId === s.id"
              @click="handleRevokeSession(s.id)"
            >
              Revoke
            </button>
          </div>
        </div>
      </div>

      <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
        <input
          v-model="form.disabled"
          type="checkbox"
          :disabled="isSelf"
          class="accent-[var(--accent)]"
        />
        <span>Disable account</span>
      </label>
    </form>
    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
      <button type="submit" form="iam-user-form" class="btn btn-primary" :disabled="saving">Save</button>
    </template>
  </ArchitecturalModal>
</template>

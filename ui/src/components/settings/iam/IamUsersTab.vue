<script setup lang="ts">
/**
 * Unified Users tab panel for `/settings/users` (`system.users` view).
 *
 * Renders filterable user rows with role provenance, login identities, override counts,
 * optional inline request-quota/profile summaries, anti-escalation-gated Edit/Delete buttons,
 * Invites / Bulk Plex Import triggers, and discovered Plex server users.
 */
import { computed, ref } from 'vue';
import {
  BookmarkCheck,
  Download,
  Link2,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Trash2,
  UserPlus,
  Zap,
} from 'lucide-vue-next';
import type { UserResponse } from '@/api/iam';
import type { RoleRequestPolicyResponse, UserRequestPolicyResponse } from '@/api/requests';
import type { ExternalServerUserResponse } from '@/api/settings';
import { loginIdentities, roleSourceBadge } from '@/components/settings/iam/permissions';
import {
  formatLiveBucket,
  summarizeEffectiveProfiles,
  type EffectiveProfilesSummary,
} from '@/components/settings/requests/policyHelpers';

const props = withDefaults(
  defineProps<{
    users: UserResponse[];
    isSelfUser: (userId: string) => boolean;
    canManageUser: (user: UserResponse) => boolean;
    canEditUserRequestPolicy?: (user: UserResponse) => boolean;
    canWriteIam?: boolean;
    userPolicyById?: Map<string, UserRequestPolicyResponse>;
    rolePolicyById?: Map<string, RoleRequestPolicyResponse>;
    profileNameMap?: Map<string, string>;
    canEditPolicies?: boolean;
    canWritePolicies?: boolean;
    canImportPlex?: boolean;
    activeInvitesCount?: number;
    unlinkedPlexUsers?: ExternalServerUserResponse[];
    requesterRoleNames?: string[];
    plexRoleSelection?: Record<string, string>;
    loadingPlexUsers?: boolean;
    importingPlexId?: string | null;
  }>(),
  {
    canWriteIam: true,
  },
);

const emit = defineEmits<{
  create: [];
  edit: [user: UserResponse];
  delete: [user: UserResponse];
  'open-invites': [target: ExternalServerUserResponse | null];
  'open-plex-import': [];
  'open-jellyfin-import': [];
  'edit-request-policy': [policy: UserRequestPolicyResponse];
  'refresh-plex': [];
  'import-plex-user': [user: ExternalServerUserResponse];
  'update-plex-role': [externalId: string, role: string];
}>();

const userSearch = ref('');

const filteredUsers = computed(() => {
  const q = userSearch.value.trim().toLowerCase();
  if (!q) return props.users;
  return props.users.filter((u) => {
    const hay = [
      u.username,
      u.email ?? '',
      ...u.roles,
      ...loginIdentities(u).map((i) => `${i.provider} ${i.provider_subject}`),
    ]
      .join(' ')
      .toLowerCase();
    return hay.includes(q);
  });
});

function policyFor(userId: string): UserRequestPolicyResponse | null {
  return props.userPolicyById?.get(String(userId)) ?? null;
}

function profilesFor(policy: UserRequestPolicyResponse): EffectiveProfilesSummary {
  if (!props.rolePolicyById || !props.profileNameMap) {
    return { unrestricted: false, items: [] };
  }
  return summarizeEffectiveProfiles(policy, props.rolePolicyById, props.profileNameMap);
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="relative flex-1 min-w-0 max-w-xs">
        <Search class="h-3.5 w-3.5 text-muted absolute left-2.5 top-1/2 -translate-y-1/2" />
        <input
          v-model="userSearch"
          type="search"
          aria-label="Search users"
          placeholder="Filter users, email, role…"
          class="field pl-8 text-base sm:text-sm"
        />
      </div>
      <div class="flex flex-wrap items-center gap-2 shrink-0">
        <button
          v-if="canImportPlex"
          type="button"
          class="btn btn-sm"
          @click="emit('open-plex-import')"
        >
          <Download class="h-3.5 w-3.5" />
          <span>Import from Plex</span>
        </button>
        <button
          v-if="canImportPlex"
          type="button"
          class="btn btn-sm"
          @click="emit('open-jellyfin-import')"
        >
          <Download class="h-3.5 w-3.5" />
          <span>Import from Jellyfin / Emby</span>
        </button>
        <button
          v-if="canEditPolicies"
          type="button"
          class="btn btn-sm"
          @click="emit('open-invites', null)"
        >
          <Link2 class="h-3.5 w-3.5" />
          <span>Invites</span>
          <span
            v-if="activeInvitesCount && activeInvitesCount > 0"
            class="rounded-full bg-accent/15 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-accent leading-none"
          >
            {{ activeInvitesCount }}
          </span>
        </button>
        <button
          type="button"
          class="btn btn-primary btn-sm"
          :disabled="!canWriteIam"
          :title="!canWriteIam ? 'Disabled in Read-Only Safe Mode' : undefined"
          @click="emit('create')"
        >
          <Plus class="h-3.5 w-3.5" />
          <span>Add User</span>
        </button>
      </div>
    </div>

    <div class="divide-y divide-border border border-border rounded-ui bg-card">
      <div v-if="filteredUsers.length === 0" class="py-8 text-center text-xs font-mono text-muted">
        No users match "{{ userSearch }}".
      </div>
      <div
        v-for="u in filteredUsers"
        :key="u.id"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
      >
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <span class="text-sm font-semibold text-fg">{{ u.username }}</span>
            <span
              v-if="isSelfUser(u.id)"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-ok/40 bg-ok-soft text-ok rounded-chip"
            >
              You
            </span>
            <span
              v-for="role in u.roles"
              :key="role"
              class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-fg rounded-chip"
              :title="roleSourceBadge(u, role) ? `Synced via ${roleSourceBadge(u, role)}` : 'Assigned manually'"
            >
              <span>{{ role }}</span>
              <span v-if="roleSourceBadge(u, role)" class="text-[9px] uppercase text-accent">
                ({{ roleSourceBadge(u, role) }})
              </span>
            </span>
            <span
              v-for="ident in loginIdentities(u)"
              :key="String(ident.id)"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 bg-bg text-accent rounded-chip"
              :title="ident.provider_issuer ? `${ident.provider} (${ident.provider_issuer})` : ident.provider"
            >
              {{ ident.provider }}
            </span>
            <span
              v-if="u.overrides.length > 0"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip"
            >
              {{ u.overrides.length }} override{{ u.overrides.length === 1 ? '' : 's' }}
            </span>
            <span v-if="u.disabled" class="px-1.5 py-0.5 font-mono text-[10px] bg-err-soft text-err rounded-chip">
              Disabled
            </span>
          </div>
          <div v-if="u.email" class="font-mono text-xs text-muted truncate">{{ u.email }}</div>
          <div
            v-if="policyFor(u.id) && !u.roles.includes('Admin')"
            class="flex flex-wrap items-center gap-1.5 pt-0.5 font-mono text-[10px] text-muted"
          >
            <span class="px-1.5 py-0.5 rounded-chip border border-border bg-bg">
              Movies: {{ formatLiveBucket(policyFor(u.id)!.quota_usage.movie) }}
            </span>
            <span class="px-1.5 py-0.5 rounded-chip border border-border bg-bg">
              TV: {{ formatLiveBucket(policyFor(u.id)!.quota_usage.tv) }}
            </span>
            <template v-if="profilesFor(policyFor(u.id)!).unrestricted">
              <span class="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-chip border border-ok/30 bg-ok-soft text-ok">
                All Profiles
              </span>
            </template>
            <span
              v-for="item in profilesFor(policyFor(u.id)!).items.slice(0, 3)"
              :key="item.key"
              class="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-chip border"
              :class="item.auto ? 'border-ok/40 bg-ok-soft text-ok' : 'border-border bg-bg text-fg'"
            >
              <span>{{ item.label }}</span>
              <Zap v-if="item.auto" class="h-2.5 w-2.5 shrink-0" />
            </span>
            <span
              v-if="policyFor(u.id)!.plex_watchlist_connected"
              class="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-chip border border-accent/40 bg-accent/10 text-accent"
            >
              <BookmarkCheck class="h-2.5 w-2.5" />
              Plex Watchlist
            </span>
          </div>
        </div>
        <div class="flex flex-wrap items-center gap-1.5 shrink-0">
          <button
            v-if="
              canWritePolicies &&
              policyFor(u.id) &&
              !u.roles.includes('Admin') &&
              (canEditUserRequestPolicy ? canEditUserRequestPolicy(u) : true)
            "
            type="button"
            class="btn btn-sm"
            :title="`Edit request policy for ${u.username}`"
            @click="emit('edit-request-policy', policyFor(u.id)!)"
          >
            <span>Request Policy</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="!canWriteIam || !canManageUser(u)"
            :title="!canWriteIam ? 'Disabled in Read-Only Safe Mode' : !canManageUser(u) ? 'Requires holding all permissions of this user (or Admin)' : `Edit user ${u.username}`"
            @click="emit('edit', u)"
          >
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
          <button
            type="button"
            class="btn btn-sm text-err"
            :disabled="!canWriteIam || isSelfUser(u.id) || !canManageUser(u)"
            :title="
              !canWriteIam
                ? 'Disabled in Read-Only Safe Mode'
                : isSelfUser(u.id)
                  ? 'You cannot delete your own active account'
                  : !canManageUser(u)
                    ? 'Requires holding all permissions of this user (or Admin)'
                    : `Delete user ${u.username}`
            "
            :aria-label="`Delete user ${u.username}`"
            @click="emit('delete', u)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <!-- Discovered Plex Server Users (when Plex Auth is configured) -->
    <div
      v-if="canImportPlex && unlinkedPlexUsers && unlinkedPlexUsers.length > 0"
      class="border border-border rounded-ui bg-card overflow-hidden"
    >
      <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2">
        <span class="micro-label">DISCOVERED PLEX SERVER USERS ({{ unlinkedPlexUsers.length }})</span>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="loadingPlexUsers"
          @click="emit('refresh-plex')"
        >
          <Loader2 v-if="loadingPlexUsers" class="h-3 w-3 animate-spin" />
          <RefreshCw v-else class="h-3 w-3" />
          <span>Refresh</span>
        </button>
      </header>
      <div class="divide-y divide-border">
        <div
          v-for="pu in unlinkedPlexUsers"
          :key="pu.external_id"
          class="px-4 py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs"
        >
          <div class="min-w-0">
            <div class="font-semibold text-fg truncate">{{ pu.username }}</div>
            <div v-if="pu.email" class="font-mono text-[11px] text-muted truncate">{{ pu.email }}</div>
          </div>
          <div class="flex flex-wrap items-center gap-2 shrink-0">
            <select
              :value="plexRoleSelection?.[pu.external_id] ?? requesterRoleNames?.[0] ?? 'Requester'"
              :aria-label="`Role for Plex user ${pu.username}`"
              class="field w-auto text-base sm:text-xs"
              @change="emit('update-plex-role', pu.external_id, ($event.target as HTMLSelectElement).value)"
            >
              <option v-for="rName in requesterRoleNames ?? ['Requester']" :key="rName" :value="rName">
                {{ rName }}
              </option>
            </select>
            <button
              type="button"
              class="btn btn-sm"
              @click="emit('open-invites', pu)"
            >
              <Link2 class="h-3 w-3" />
              <span>Invite</span>
            </button>
            <button
              type="button"
              class="btn btn-sm btn-primary"
              :disabled="importingPlexId === pu.external_id"
              @click="emit('import-plex-user', pu)"
            >
              <Loader2 v-if="importingPlexId === pu.external_id" class="h-3 w-3 animate-spin" />
              <UserPlus v-else class="h-3 w-3" />
              <span>Import</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>

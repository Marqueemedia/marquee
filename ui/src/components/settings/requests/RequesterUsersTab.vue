<script setup lang="ts">
/**
 * Requests Settings tab listing Marquee users with effective request quotas, granted
 * profiles, and quick actions to edit overrides or bulk-import Plex users.
 */
import { computed, ref } from 'vue';
import {
  AlertTriangle,
  BookmarkCheck,
  Download,
  Link2,
  Loader2,
  Pencil,
  RefreshCw,
  UserPlus,
  Users,
  Zap,
} from 'lucide-vue-next';
import type { RoleRequestPolicyResponse, UserRequestPolicyResponse } from '@/api/requests';
import type { ExternalServerUserResponse } from '@/api/settings';
import {
  authProviderLabel,
  formatLiveBucket,
  summarizeEffectiveProfiles,
  type EffectiveProfilesSummary,
} from './policyHelpers';

const props = defineProps<{
  requesterUsers: UserRequestPolicyResponse[];
  hiddenStaffCount: number;
  rolePolicyById: Map<string, RoleRequestPolicyResponse>;
  profileNameMap: Map<string, string>;
  activeInvitesCount: number;
  unlinkedPlexUsers: ExternalServerUserResponse[];
  requesterRoleNames: string[];
  plexRoleSelection: Record<string, string>;
  loadingPlexUsers: boolean;
  importingPlexId: string | null;
  canManageIamUsers: boolean;
  canViewSystemSettings: boolean;
  canEditPolicies: boolean;
  canWritePolicies: boolean;
}>();

const emit = defineEmits<{
  'open-add-user': [];
  'open-plex-import': [];
  'open-jellyfin-import': [];
  'open-invites': [target: ExternalServerUserResponse | null];
  'edit-user': [user: UserRequestPolicyResponse];
  'refresh-plex': [];
  'import-plex-user': [user: ExternalServerUserResponse];
  'update-plex-role': [externalId: string, role: string];
}>();

const userSearch = ref('');

const filteredUsers = computed(() => {
  const q = userSearch.value.trim().toLowerCase();
  if (!q) return props.requesterUsers;
  return props.requesterUsers.filter(
    (u) =>
      u.username.toLowerCase().includes(q) ||
      (u.email ?? '').toLowerCase().includes(q) ||
      u.roles.some((r) => r.toLowerCase().includes(q)) ||
      u.auth_providers.some((p) => p.toLowerCase().includes(q)),
  );
});

const effectiveProfilesByUserId = computed(() => {
  const m = new Map<string, EffectiveProfilesSummary>();
  for (const u of filteredUsers.value) {
    m.set(
      String(u.user_id),
      summarizeEffectiveProfiles(u, props.rolePolicyById, props.profileNameMap),
    );
  }
  return m;
});

function profilesFor(u: UserRequestPolicyResponse): EffectiveProfilesSummary {
  return (
    effectiveProfilesByUserId.value.get(String(u.user_id)) ?? {
      unrestricted: false,
      items: [],
    }
  );
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <input
        v-model="userSearch"
        type="search"
        aria-label="Filter users"
        placeholder="Search users, roles, or Plex…"
        class="field w-full sm:w-64 text-base sm:text-sm"
      />

      <div class="flex flex-wrap items-center gap-2">
        <button
          v-if="canManageIamUsers"
          type="button"
          class="btn btn-sm"
          @click="emit('open-add-user')"
        >
          <UserPlus class="h-3.5 w-3.5" />
          <span>Add User</span>
        </button>

        <button
          v-if="canManageIamUsers && canViewSystemSettings"
          type="button"
          class="btn btn-sm"
          @click="emit('open-plex-import')"
        >
          <Download class="h-3.5 w-3.5" />
          <span>Import from Plex</span>
        </button>
        <button
          v-if="canManageIamUsers && canViewSystemSettings"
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
          class="btn btn-primary btn-sm"
          @click="emit('open-invites', null)"
        >
          <Link2 class="h-3.5 w-3.5" />
          <span>Invites</span>
          <span
            v-if="activeInvitesCount > 0"
            class="rounded-chip bg-white/20 px-1.5 py-0.2 font-mono text-[10px] tabular-nums"
          >
            {{ activeInvitesCount }}
          </span>
        </button>
      </div>
    </div>

    <div
      v-if="filteredUsers.length === 0"
      class="rounded-ui border border-dashed border-border bg-card p-8 text-center text-xs text-muted"
    >
      {{
        userSearch.trim()
          ? 'No requester users match your search.'
          : 'No requester users yet. Add a requester, import friends from Plex, or create an invite link.'
      }}
    </div>

    <div v-else class="divide-y divide-border rounded-ui border border-border bg-card">
      <div
        v-for="u in filteredUsers"
        :key="String(u.user_id)"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-3"
      >
        <div class="min-w-0 space-y-1.5">
          <div class="flex flex-wrap items-center gap-1.5">
            <Users class="h-3.5 w-3.5 text-accent shrink-0" />
            <span class="text-sm font-semibold text-fg">{{ u.username }}</span>
            <span
              v-if="u.disabled"
              class="rounded-chip border border-err/40 bg-err-soft px-1.5 py-0.5 font-mono text-[10px] text-err"
            >
              Disabled
            </span>
            <span
              v-for="r in u.roles"
              :key="r"
              class="rounded-chip border border-accent/30 bg-accent-soft px-1.5 py-0.5 font-mono text-[10px] font-medium text-accent"
            >
              {{ r }}
            </span>
            <span
              v-for="prov in u.auth_providers"
              :key="prov"
              class="rounded-chip border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted"
            >
              {{ authProviderLabel(prov) }}
            </span>
            <span
              v-if="u.plex_token_stale"
              class="inline-flex items-center gap-1 rounded-chip border border-warn/40 bg-warn-soft px-1.5 py-0.5 font-mono text-[10px] text-warn"
            >
              <AlertTriangle class="h-2.5 w-2.5" />
              <span>Plex Reconnect Needed</span>
            </span>
            <span
              v-else-if="u.plex_watchlist_connected"
              class="inline-flex items-center gap-1 rounded-chip border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok"
            >
              <BookmarkCheck class="h-2.5 w-2.5" />
              <span>Plex Watchlist</span>
            </span>
          </div>

          <!-- Effective Allowed Profiles -->
          <div class="flex flex-wrap items-center gap-1">
            <span
              v-if="profilesFor(u).unrestricted"
              class="rounded-chip border border-ok/30 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok"
            >
              All Quality Profiles (Auto-Approve)
            </span>
            <template v-else-if="profilesFor(u).items.length > 0">
              <span
                v-for="p in profilesFor(u).items.slice(0, 5)"
                :key="p.key"
                class="inline-flex items-center gap-1 rounded-chip border px-1.5 py-0.5 font-mono text-[10px]"
                :class="p.auto ? 'border-ok/40 bg-ok-soft text-ok' : 'border-border bg-bg text-fg'"
              >
                <span>{{ p.label }}</span>
                <Zap v-if="p.auto" class="h-2.5 w-2.5 shrink-0" />
              </span>
              <span
                v-if="profilesFor(u).items.length > 5"
                class="font-mono text-[10px] text-muted"
              >
                +{{ profilesFor(u).items.length - 5 }} more
              </span>
            </template>
            <span v-else class="font-mono text-[11px] text-muted">
              No requestable profiles assigned
            </span>
          </div>

          <!-- Live Quota Usage & Auto-Request -->
          <div class="flex flex-wrap items-center gap-2 text-[11px] font-mono text-muted">
            <span>Movies: {{ formatLiveBucket(u.quota_usage.movie) }}</span>
            <span>·</span>
            <span>TV: {{ formatLiveBucket(u.quota_usage.tv) }}</span>
            <template v-if="u.plex_auto_request_movies || u.plex_auto_request_tv">
              <span>·</span>
              <span class="text-accent">
                Auto-request:
                {{
                  [u.plex_auto_request_movies ? 'Movies' : null, u.plex_auto_request_tv ? 'TV' : null]
                    .filter(Boolean)
                    .join(' & ')
                }}
              </span>
            </template>
          </div>
        </div>

        <button
          v-if="canWritePolicies"
          type="button"
          class="btn btn-sm shrink-0 self-start sm:self-center"
          @click="emit('edit-user', u)"
        >
          <Pencil class="h-3 w-3" />
          <span>Edit Access</span>
        </button>
      </div>
    </div>

    <!-- Discovered Plex Server Users (persisted from Settings -> Auth / Import from Plex) -->
    <div
      v-if="canManageIamUsers && canViewSystemSettings && unlinkedPlexUsers.length > 0"
      data-requests-plex-users
      class="space-y-2 pt-2"
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <span class="micro-label">DISCOVERED PLEX SERVER USERS</span>
          <span class="px-1.5 py-0.5 font-mono text-[10px] tabular-nums border border-border bg-obi text-muted rounded-chip">
            {{ unlinkedPlexUsers.length }}
          </span>
        </div>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="loadingPlexUsers"
          @click="emit('refresh-plex')"
        >
          <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loadingPlexUsers }" />
          <span>Refresh Plex</span>
        </button>
      </div>

      <div class="divide-y divide-border border border-border rounded-ui bg-card">
        <div
          v-for="pu in unlinkedPlexUsers"
          :key="pu.external_id"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 min-w-0"
        >
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-2">
              <span class="text-sm font-semibold text-fg">{{ pu.username }}</span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 bg-bg text-accent rounded-chip">
                Plex
              </span>
              <span
                v-if="pu.is_owner"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-ok/40 bg-ok-soft text-ok rounded-chip"
              >
                Owner
              </span>
            </div>
            <div v-if="pu.email" class="font-mono text-xs text-muted">{{ pu.email }}</div>
          </div>

          <div class="flex flex-wrap items-center gap-2 shrink-0">
            <select
              v-if="requesterRoleNames.length > 1"
              :value="plexRoleSelection[pu.external_id]"
              :aria-label="`Requester role for Plex user ${pu.username}`"
              class="field w-36 text-base sm:text-xs"
              @change="emit('update-plex-role', pu.external_id, ($event.target as HTMLSelectElement).value)"
            >
              <option v-for="rn in requesterRoleNames" :key="rn" :value="rn">
                {{ rn }}
              </option>
            </select>
            <span
              v-else
              class="rounded-chip border border-accent/30 bg-accent-soft px-2 py-0.5 font-mono text-[10px] font-medium text-accent"
            >
              {{ requesterRoleNames[0] }}
            </span>
            <button
              v-if="canEditPolicies"
              type="button"
              class="btn btn-sm"
              @click="emit('open-invites', pu)"
            >
              <Link2 class="h-3.5 w-3.5" />
              <span>Invite</span>
            </button>
            <button
              type="button"
              class="btn btn-sm btn-primary"
              :disabled="importingPlexId === pu.external_id"
              @click="emit('import-plex-user', pu)"
            >
              <Loader2 v-if="importingPlexId === pu.external_id" class="h-3.5 w-3.5 animate-spin" />
              <UserPlus v-else class="h-3.5 w-3.5" />
              <span>Import</span>
            </button>
          </div>
        </div>
      </div>
    </div>

    <p
      v-if="hiddenStaffCount > 0"
      class="text-[11px] text-muted"
    >
      {{ hiddenStaffCount }} admin / staff {{ hiddenStaffCount === 1 ? 'account is' : 'accounts are' }} managed by instance administrators.
    </p>
  </section>
</template>

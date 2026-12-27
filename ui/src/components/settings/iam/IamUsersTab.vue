<script setup lang="ts">
/**
 * Users tab panel for `/settings/iam`.
 * Renders filterable user rows with role provenance, login identities, override counts, and
 * anti-escalation-gated Edit/Delete buttons.
 */
import { computed, ref } from 'vue';
import { Pencil, Plus, Search, Trash2 } from 'lucide-vue-next';
import type { UserResponse } from '@/api/iam';
import { loginIdentities, roleSourceBadge } from '@/components/settings/iam/permissions';

const props = defineProps<{
  users: UserResponse[];
  isSelfUser: (userId: string) => boolean;
  canManageUser: (user: UserResponse) => boolean;
}>();

const emit = defineEmits<{
  create: [];
  edit: [user: UserResponse];
  delete: [user: UserResponse];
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
      <button type="button" class="btn btn-primary shrink-0" @click="emit('create')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add User</span>
      </button>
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
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="!canManageUser(u)"
            :title="!canManageUser(u) ? 'Requires holding all permissions of this user (or Admin)' : `Edit user ${u.username}`"
            @click="emit('edit', u)"
          >
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
          <button
            type="button"
            class="btn btn-sm text-err"
            :disabled="isSelfUser(u.id) || !canManageUser(u)"
            :title="
              isSelfUser(u.id)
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
  </section>
</template>

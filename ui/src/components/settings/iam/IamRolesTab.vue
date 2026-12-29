<script setup lang="ts">
/**
 * Unified Roles & Request Policies tab panel for `/settings/users`.
 * Lists system and custom RBAC roles with inline request quota/profile summaries,
 * Clone/Edit/Delete controls, and Request Policy editing.
 */
import { Copy, Pencil, Plus, Shield, Trash2, Zap } from 'lucide-vue-next';
import type { RoleResponse } from '@/api/iam';
import type { RoleRequestPolicyResponse } from '@/api/requests';
import { isBuiltInRole, permLabel } from '@/components/settings/iam/permissions';
import {
  formatQuotaSummary,
  summarizeRoleGrants,
} from '@/components/settings/requests/policyHelpers';

const props = withDefaults(
  defineProps<{
    roles: RoleResponse[];
    rolePolicyById?: Map<string, RoleRequestPolicyResponse>;
    profileNameMap?: Map<string, string>;
    canWriteIam?: boolean;
    canManageRole?: (role: RoleResponse) => boolean;
    canEditRolePolicy?: (policy: RoleRequestPolicyResponse) => boolean;
    canWritePolicies?: boolean;
  }>(),
  {
    canWriteIam: true,
  },
);

const emit = defineEmits<{
  create: [];
  clone: [role: RoleResponse];
  edit: [role: RoleResponse];
  delete: [role: RoleResponse];
  'edit-policy': [policy: RoleRequestPolicyResponse];
}>();

function policyFor(roleId: number | string): RoleRequestPolicyResponse | null {
  return props.rolePolicyById?.get(String(roleId)) ?? null;
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex justify-end">
      <button
        type="button"
        class="btn btn-primary"
        :disabled="!canWriteIam"
        :title="!canWriteIam ? 'Disabled in Read-Only Safe Mode' : undefined"
        @click="emit('create')"
      >
        <Plus class="h-3.5 w-3.5" />
        <span>Add Role</span>
      </button>
    </div>
    <div class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="r in roles"
        :key="String(r.id)"
        class="p-3.5 space-y-2.5 min-w-0"
      >
        <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0">
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-2">
              <Shield class="h-3.5 w-3.5 text-accent" />
              <span class="text-sm font-semibold text-fg">{{ r.name }}</span>
              <span
                v-if="isBuiltInRole(r)"
                class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-obi border border-border text-muted rounded-chip"
              >
                System
              </span>
            </div>
            <p v-if="r.description" class="text-xs text-muted">{{ r.description }}</p>
            <div class="flex flex-wrap gap-1">
              <span
                v-for="perm in r.permissions"
                :key="perm"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-muted rounded-chip"
                :title="perm"
              >
                {{ permLabel(perm) }}
              </span>
            </div>
          </div>
          <div class="flex flex-wrap items-center gap-1.5 shrink-0">
            <button
              v-if="
                canWritePolicies &&
                policyFor(r.id) &&
                r.name !== 'Admin' &&
                r.permissions.includes('requests.create') &&
                (canEditRolePolicy ? canEditRolePolicy(policyFor(r.id)!) : true)
              "
              type="button"
              class="btn btn-sm"
              @click="emit('edit-policy', policyFor(r.id)!)"
            >
              <Pencil class="h-3 w-3" />
              <span>Edit Policy</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="!canWriteIam"
              :title="!canWriteIam ? 'Disabled in Read-Only Safe Mode' : 'Clone role'"
              @click="emit('clone', r)"
            >
              <Copy class="h-3.5 w-3.5" />
              <span>Clone</span>
            </button>
            <template v-if="!isBuiltInRole(r)">
              <button
                type="button"
                class="btn btn-sm"
                :disabled="!canWriteIam || (canManageRole ? !canManageRole(r) : false)"
                :title="!canWriteIam ? 'Disabled in Read-Only Safe Mode' : canManageRole && !canManageRole(r) ? 'Cannot edit a role you hold or lacking permissions' : `Edit role ${r.name}`"
                :aria-label="`Edit role ${r.name}`"
                @click="emit('edit', r)"
              >
                <Pencil class="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                class="btn btn-sm text-err"
                :disabled="!canWriteIam || (canManageRole ? !canManageRole(r) : false)"
                :title="!canWriteIam ? 'Disabled in Read-Only Safe Mode' : canManageRole && !canManageRole(r) ? 'Cannot delete a role you hold or lacking permissions' : `Delete role ${r.name}`"
                :aria-label="`Delete role ${r.name}`"
                @click="emit('delete', r)"
              >
                <Trash2 class="h-3.5 w-3.5" />
              </button>
            </template>
          </div>
        </div>

        <div
          v-if="policyFor(r.id) && (r.name === 'Admin' || r.permissions.includes('requests.create'))"
          class="flex flex-wrap items-center gap-2 pt-2 border-t border-border text-[11px] font-mono text-muted"
        >
          <span class="uppercase text-[10px] tracking-wide">Request Policy:</span>
          <template v-if="r.name === 'Admin'">
            <span class="rounded-chip border border-ok/30 bg-ok-soft px-1.5 py-0.5 text-[10px] text-ok">
              All Quality Profiles (Auto-Approve)
            </span>
          </template>
          <template v-else>
            <span>
              Movies: {{ formatQuotaSummary(policyFor(r.id)!.quota.movie_limit, policyFor(r.id)!.quota.movie_window_days) }}
              · TV: {{ formatQuotaSummary(policyFor(r.id)!.quota.tv_limit, policyFor(r.id)!.quota.tv_window_days) }}
            </span>
            <template v-if="profileNameMap && policyFor(r.id)!.profile_grants.length > 0">
              <span
                v-for="g in summarizeRoleGrants(policyFor(r.id)!.profile_grants, profileNameMap)"
                :key="g.key"
                class="inline-flex items-center gap-1 rounded-chip border px-1.5 py-0.5 text-[10px]"
                :class="g.auto ? 'border-ok/40 bg-ok-soft text-ok' : 'border-border bg-bg text-fg'"
              >
                <span>{{ g.label }}</span>
                <Zap v-if="g.auto" class="h-2.5 w-2.5 shrink-0" />
              </span>
            </template>
          </template>
        </div>
      </div>
    </div>
  </section>
</template>

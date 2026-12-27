<script setup lang="ts">
/**
 * Roles & Permissions tab panel for `/settings/iam`.
 * Lists system and custom RBAC roles with Clone, Edit, and Delete controls.
 */
import { Copy, Pencil, Plus, Shield, Trash2 } from 'lucide-vue-next';
import type { RoleResponse } from '@/api/iam';
import { isBuiltInRole, permLabel } from '@/components/settings/iam/permissions';

defineProps<{
  roles: RoleResponse[];
}>();

const emit = defineEmits<{
  create: [];
  clone: [role: RoleResponse];
  edit: [role: RoleResponse];
  delete: [role: RoleResponse];
}>();
</script>

<template>
  <section class="space-y-3">
    <div class="flex justify-end">
      <button type="button" class="btn btn-primary" @click="emit('create')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Role</span>
      </button>
    </div>
    <div class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="r in roles"
        :key="String(r.id)"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
      >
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
        <div class="flex items-center gap-1.5 shrink-0">
          <button type="button" class="btn btn-sm" title="Clone role" @click="emit('clone', r)">
            <Copy class="h-3.5 w-3.5" />
            <span>Clone</span>
          </button>
          <template v-if="!isBuiltInRole(r)">
            <button
              type="button"
              class="btn btn-sm"
              :aria-label="`Edit role ${r.name}`"
              @click="emit('edit', r)"
            >
              <Pencil class="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              class="btn btn-sm text-err"
              :aria-label="`Delete role ${r.name}`"
              @click="emit('delete', r)"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </template>
        </div>
      </div>
    </div>
  </section>
</template>

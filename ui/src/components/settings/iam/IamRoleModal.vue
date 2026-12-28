<script setup lang="ts">
/**
 * Create / Clone / Edit custom RBAC role modal for `/settings/iam`.
 * Enforces anti-escalation by disabling permission checkboxes the signed-in actor cannot grant.
 */
import { reactive, ref, watch } from 'vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { createRole, updateRole, type RoleResponse } from '@/api/iam';
import { PERM_GROUPS, PERMISSION_META } from '@/components/settings/iam/permissions';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  open: boolean;
  editingRole: RoleResponse | null;
  cloneFrom: RoleResponse | null;
  canGrantPermission: (perm: string) => boolean;
}>();

const emit = defineEmits<{
  close: [];
  saved: [message: string];
}>();

const saving = ref(false);
const modalError = ref('');
const form = reactive({
  name: '',
  description: '',
  permissions: [] as string[],
});

watch(
  () => [props.open, props.editingRole?.id, props.cloneFrom?.id] as const,
  ([open]) => {
    modalError.value = '';
    if (!open) return;
    if (props.editingRole) {
      form.name = props.editingRole.name;
      form.description = props.editingRole.description ?? '';
      form.permissions = [...props.editingRole.permissions];
    } else if (props.cloneFrom) {
      form.name = `${props.cloneFrom.name} (Copy)`;
      form.description = props.cloneFrom.description ?? '';
      form.permissions = props.cloneFrom.permissions.filter((p) => props.canGrantPermission(p));
    } else {
      form.name = '';
      form.description = '';
      form.permissions = props.canGrantPermission('library.view') ? ['library.view'] : [];
    }
  },
  { immediate: true },
);

function togglePerm(p: string): void {
  if (!props.canGrantPermission(p)) return;
  const idx = form.permissions.indexOf(p);
  if (idx >= 0) form.permissions.splice(idx, 1);
  else form.permissions.push(p);
}

async function saveRole(): Promise<void> {
  if (saving.value) return;
  if (!form.name.trim()) {
    modalError.value = 'Role name is required.';
    return;
  }
  saving.value = true;
  modalError.value = '';
  const body = {
    name: form.name.trim(),
    description: form.description.trim() || null,
    permissions: form.permissions,
  };
  try {
    if (props.editingRole) await updateRole(String(props.editingRole.id), body);
    else await createRole(body);
    emit('saved', `Saved role "${body.name}".`);
    emit('close');
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to save role.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editingRole ? 'Edit Role' : 'Add Role'"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="iam-role-form" class="space-y-4" @submit.prevent="saveRole">
      <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Role Name</span>
          <input v-model="form.name" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Description</span>
          <input v-model="form.description" type="text" class="field text-base sm:text-sm" />
        </label>
      </div>

      <div class="space-y-3">
        <div v-for="group in PERM_GROUPS" :key="group" class="space-y-1.5">
          <span class="micro-label">{{ group }}</span>
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
            <label
              v-for="p in PERMISSION_META.filter((m) => m.group === group)"
              :key="p.key"
              class="flex items-start gap-2 border border-border bg-bg rounded-ui p-2.5"
              :class="canGrantPermission(p.key) ? 'cursor-pointer' : 'opacity-50 cursor-not-allowed'"
            >
              <input
                type="checkbox"
                class="accent-[var(--accent)] mt-0.5"
                :checked="form.permissions.includes(p.key)"
                :disabled="!canGrantPermission(p.key)"
                @change="togglePerm(p.key)"
              />
              <span class="min-w-0">
                <span class="block text-xs font-medium text-fg">{{ p.label }}</span>
                <span class="block text-[11px] text-muted">{{ p.description }}</span>
              </span>
            </label>
          </div>
        </div>
      </div>
    </form>
    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
      <button type="submit" form="iam-role-form" class="btn btn-primary" :disabled="saving">Save</button>
    </template>
  </ArchitecturalModal>
</template>

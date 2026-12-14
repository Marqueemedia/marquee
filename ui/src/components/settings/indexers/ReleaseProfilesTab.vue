<script setup lang="ts">
import { reactive, ref } from 'vue';
import { Pencil, Plus, Trash2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createReleaseProfile,
  updateReleaseProfile,
  type ReleaseProfileResponse,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';

defineProps<{
  releaseProfiles: ReleaseProfileResponse[];
}>();

const emit = defineEmits<{
  delete: [rp: ReleaseProfileResponse];
  saved: [message: string];
}>();

const modalOpen = ref(false);
const editId = ref<string | null>(null);
const saving = ref(false);
const modalError = ref('');
const form = reactive({ name: '', enabled: true, requiredText: '', ignoredText: '' });

function openCreate(): void {
  editId.value = null;
  modalError.value = '';
  form.name = '';
  form.enabled = true;
  form.requiredText = '';
  form.ignoredText = '';
  modalOpen.value = true;
}

function openEdit(rp: ReleaseProfileResponse): void {
  editId.value = String(rp.id);
  modalError.value = '';
  form.name = rp.name;
  form.enabled = rp.enabled;
  form.requiredText = rp.required.join('\n');
  form.ignoredText = rp.ignored.join('\n');
  modalOpen.value = true;
}

async function save(): Promise<void> {
  if (!form.name.trim()) {
    modalError.value = 'Release profile name is required.';
    return;
  }
  saving.value = true;
  modalError.value = '';
  const split = (s: string) => s.split('\n').map((x) => x.trim()).filter(Boolean);
  const body = {
    name: form.name.trim(),
    enabled: form.enabled,
    required: split(form.requiredText),
    ignored: split(form.ignoredText),
  };
  try {
    if (editId.value) await updateReleaseProfile(editId.value, body);
    else await createReleaseProfile(body);
    modalOpen.value = false;
    emit('saved', `Saved release profile "${body.name}".`);
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to save release profile.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex justify-end">
      <button type="button" class="btn btn-primary" @click="openCreate">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Release Profile</span>
      </button>
    </div>
    <div class="divide-y divide-border border border-border rounded-ui bg-card">
      <div v-if="releaseProfiles.length === 0" class="py-10 text-center text-xs font-mono text-muted">
        No release profiles configured.
      </div>
      <div v-for="rp in releaseProfiles" :key="String(rp.id)" class="p-3.5 flex items-center justify-between gap-2">
        <div class="min-w-0">
          <div class="text-sm font-semibold text-fg">{{ rp.name }}</div>
          <div class="font-mono text-xs text-muted">{{ rp.required.length }} required · {{ rp.ignored.length }} ignored</div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button type="button" class="btn btn-sm" aria-label="Edit release profile" @click="openEdit(rp)">
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button type="button" class="btn btn-sm text-err" aria-label="Delete release profile" @click="emit('delete', rp)">
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <ArchitecturalModal
      :open="modalOpen"
      :title="editId ? 'Edit Release Profile' : 'Add Release Profile'"
      size="md"
      :busy="saving"
      @close="modalOpen = false"
    >
      <form id="release-profile-form" class="space-y-3" @submit.prevent="save">
        <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>
        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input v-model="form.name" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.enabled" type="checkbox" class="accent-[var(--accent)]" />
          <span>Enabled</span>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Must Contain (one pattern per line)</span>
          <textarea v-model="form.requiredText" rows="3" class="field font-mono text-base sm:text-sm" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Must Not Contain (one pattern per line)</span>
          <textarea v-model="form.ignoredText" rows="3" class="field font-mono text-base sm:text-sm" />
        </label>
      </form>
      <template #footer>
        <button type="button" class="btn" :disabled="saving" @click="modalOpen = false">Cancel</button>
        <button type="submit" form="release-profile-form" class="btn btn-primary" :disabled="saving">Save</button>
      </template>
    </ArchitecturalModal>
  </section>
</template>

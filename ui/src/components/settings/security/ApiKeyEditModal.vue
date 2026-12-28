<script setup lang="ts">
/**
 * Shared Edit API Key modal used by both `/settings/security` and `/account/profile`.
 *
 * Validates key name, restricted scope selection, and explicit UTC expiration date parsing
 * before calling `updateApiKey`.
 */
import { computed, reactive, ref, watch } from 'vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { updateApiKey, type ApiKeyResponse } from '@/api/security';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  apiKey: ApiKeyResponse | null;
  availableScopes: string[];
}>();

const emit = defineEmits<{
  close: [];
  saved: [key: ApiKeyResponse];
}>();

const saving = ref(false);
const error = ref('');
const form = reactive({
  name: '',
  scopeMode: 'restricted' as 'full' | 'restricted',
  scopes: [] as string[],
  expiresAt: '',
  initialExpiresAt: '',
});

const visibleScopes = computed(() => {
  const merged = new Set<string>(props.availableScopes);
  for (const s of form.scopes) merged.add(s);
  return Array.from(merged).sort();
});

watch(
  () => props.apiKey,
  (k) => {
    error.value = '';
    if (!k) return;
    form.name = k.name;
    form.scopeMode = k.scopes && k.scopes.length > 0 ? 'restricted' : 'full';
    form.scopes = [...(k.scopes ?? [])];
    const datePart = k.expires_at ? k.expires_at.slice(0, 10) : '';
    form.expiresAt = datePart;
    form.initialExpiresAt = datePart;
  },
  { immediate: true },
);

function toggleScope(scope: string): void {
  const idx = form.scopes.indexOf(scope);
  if (idx >= 0) form.scopes.splice(idx, 1);
  else form.scopes.push(scope);
}

async function handleSave(): Promise<void> {
  if (saving.value || !props.apiKey) return;
  const name = form.name.trim();
  if (!name) {
    error.value = 'API key name is required.';
    return;
  }
  if (form.scopeMode === 'restricted' && form.scopes.length === 0) {
    error.value = 'Select at least one permission scope for a restricted API key.';
    return;
  }
  const expiresChanged = form.expiresAt.trim() !== form.initialExpiresAt.trim();
  let expiresIso: string | null = null;
  if (expiresChanged && form.expiresAt.trim()) {
    const parsed = new Date(`${form.expiresAt.trim()}T23:59:59Z`);
    if (Number.isNaN(parsed.getTime())) {
      error.value = 'Enter a valid expiration date.';
      return;
    }
    expiresIso = parsed.toISOString();
  }

  saving.value = true;
  error.value = '';
  try {
    const updated = await updateApiKey(String(props.apiKey.id), {
      name,
      scopes: form.scopeMode === 'restricted' ? [...form.scopes] : null,
      ...(expiresChanged ? { expires_at: expiresIso } : {}),
    });
    emit('saved', updated);
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to update API key.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="apiKey !== null"
    title="Edit API Key"
    size="md"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="shared-edit-api-key-form" class="space-y-4" @submit.prevent="handleSave">
      <p v-if="error" class="alert alert-err text-xs" role="alert">{{ error }}</p>
      <label class="block space-y-1">
        <span class="micro-label">Key Name</span>
        <input v-model="form.name" type="text" class="field text-base sm:text-sm" maxlength="128" required />
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Expiration Date (optional, UTC)</span>
        <input v-model="form.expiresAt" type="date" class="field text-base sm:text-sm font-mono" />
      </label>
      <div class="flex flex-wrap items-center gap-4 text-xs">
        <label class="inline-flex items-center gap-1.5 cursor-pointer">
          <input v-model="form.scopeMode" type="radio" value="restricted" class="accent-[var(--accent)]" />
          <span>Restricted Scopes</span>
        </label>
        <label class="inline-flex items-center gap-1.5 cursor-pointer">
          <input v-model="form.scopeMode" type="radio" value="full" class="accent-[var(--accent)]" />
          <span>Full Account Access</span>
        </label>
      </div>
      <div
        v-if="form.scopeMode === 'restricted' && visibleScopes.length > 0"
        class="border border-border bg-bg rounded-ui p-3 grid grid-cols-1 sm:grid-cols-2 gap-2"
      >
        <label
          v-for="scope in visibleScopes"
          :key="scope"
          class="inline-flex items-center gap-2 text-xs font-mono text-fg cursor-pointer"
        >
          <input
            type="checkbox"
            class="accent-[var(--accent)]"
            :checked="form.scopes.includes(scope)"
            :disabled="!availableScopes.includes(scope) && !form.scopes.includes(scope)"
            @change="toggleScope(scope)"
          />
          <span>
            {{ scope }}
            <span v-if="!availableScopes.includes(scope)" class="text-[10px] text-warn">(uncheck to remove)</span>
          </span>
        </label>
      </div>
    </form>
    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
      <button type="submit" form="shared-edit-api-key-form" class="btn btn-primary" :disabled="saving">
        Save Changes
      </button>
    </template>
  </ArchitecturalModal>
</template>

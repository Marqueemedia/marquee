<script setup lang="ts">
/**
 * First-class entity tags settings view (`/settings/tags`).
 *
 * Uses `useAuthStore` and `TagsTab` to create, rename, and delete reusable tags shared across
 * libraries, targets, indexers, and routing rules.
 * Route requires `system.settings` or `library.manage`; deletions require `library.delete`.
 */
import { computed, onMounted, ref } from 'vue';
import { CheckCircle2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import TagsTab from '@/components/settings/libraries/TagsTab.vue';
import { deleteTag, listTags, type TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

const auth = useAuthStore();
const canManage = computed(() => auth.hasPermission('library.manage'));
const canDelete = computed(() => auth.hasPermission('library.delete'));

const loading = ref(true);
const error = ref('');
const feedback = ref('');
const tags = ref<TagResponse[]>([]);

const deleteTarget = ref<TagResponse | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

async function loadTags(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    tags.value = await listTags();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load tags.';
  } finally {
    loading.value = false;
  }
}

function requestDelete(tag: TagResponse): void {
  if (!canDelete.value) return;
  deleteError.value = null;
  deleteTarget.value = tag;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value || !canDelete.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    const label = deleteTarget.value.name;
    await deleteTag(String(deleteTarget.value.id));
    closeDeleteModal();
    feedback.value = `Deleted tag "${label}".`;
    await loadTags();
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Failed to delete tag.';
  } finally {
    deleting.value = false;
  }
}

async function onTagCreated(): Promise<void> {
  feedback.value = 'Tag created.';
  await loadTags();
}

onMounted(() => void loadTags());
</script>

<template>
  <div class="space-y-4 max-w-5xl min-w-0">
    <p class="text-sm text-muted">
      Create and manage cross-cutting tags used by libraries, routing rules, indexers, download clients, delay profiles, and individual titles.
    </p>

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading && tags.length === 0" class="py-12 text-center text-xs font-mono text-muted">
      Loading tags…
    </div>

    <TagsTab
      v-else
      :tags="tags"
      :can-manage="canManage"
      :can-delete="canDelete"
      @created="onTagCreated"
      @delete="requestDelete"
      @error="(msg) => (error = msg)"
    />

    <div
      v-if="!loading && tags.length === 0"
      class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
    >
      No tags created yet. Add a tag above to organize titles, routing rules, indexers, and delay profiles.
    </div>

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Delete Tag"
      :message="
        deleteTarget
          ? `Delete tag '${deleteTarget.name}'? It will be unassigned from any matching titles and rules.`
          : null
      "
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>

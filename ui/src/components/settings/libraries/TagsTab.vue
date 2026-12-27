<script setup lang="ts">
import { ref } from 'vue';
import { Plus, Tag, Trash2 } from 'lucide-vue-next';
import { createTag, type TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  tags: TagResponse[];
  canManage: boolean;
  canDelete: boolean;
}>();

const emit = defineEmits<{
  created: [];
  delete: [tag: TagResponse];
  error: [message: string];
}>();

const newTagName = ref('');
const savingTag = ref(false);

async function handleCreateTag(): Promise<void> {
  if (!props.canManage) return;
  const name = newTagName.value.trim();
  if (!name) return;
  savingTag.value = true;
  emit('error', '');
  try {
    await createTag({ name });
    newTagName.value = '';
    emit('created');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to create tag.');
  } finally {
    savingTag.value = false;
  }
}
</script>

<template>
  <section class="space-y-4">
    <form v-if="canManage" class="flex gap-2 max-w-md" @submit.prevent="handleCreateTag">
      <input
        v-model="newTagName" aria-label="New tag name"
        type="text"
        class="field text-base sm:text-sm flex-1"
        placeholder="New tag name (e.g. 4k, kid tv shows, anime-bd)"
      />
      <button type="submit" class="btn btn-primary" :disabled="savingTag">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Tag</span>
      </button>
    </form>

    <div class="flex flex-wrap gap-2">
      <div
        v-for="tag in tags"
        :key="String(tag.id)"
        class="inline-flex items-center gap-2 px-3 py-1.5 border border-border bg-card rounded-ui font-mono text-xs"
      >
        <Tag class="h-3 w-3 text-accent" />
        <span class="text-fg">{{ tag.name }}</span>
        <span class="text-muted tabular-nums">({{ tag.total_usages }})</span>
        <button
          v-if="canDelete"
          type="button"
          class="text-subtle hover:text-err cursor-pointer"
          :aria-label="`Delete tag ${tag.name}`"
          @click="emit('delete', tag)"
        >
          <Trash2 class="h-3 w-3" />
        </button>
      </div>
    </div>
  </section>
</template>

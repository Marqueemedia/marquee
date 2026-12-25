<script setup lang="ts">
/**
 * Release profile management tab (must-contain / must-not-contain terms).
 *
 * Preserves and exposes `media_type`, `indexer_id`, and `tag_ids` on create/edit/toggle
 * so editing a profile never silently clears its indexer or tag scope.
 */
import { computed, reactive, ref } from 'vue';
import { Pencil, Plus, Power, Trash2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import type { IndexerResponse } from '@/api/acquisition';
import {
  createReleaseProfile,
  updateReleaseProfile,
  type ReleaseProfileResponse,
  type RuleMediaScope,
} from '@/api/quality';
import type { TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  releaseProfiles: ReleaseProfileResponse[];
  indexers: IndexerResponse[];
  tags: TagResponse[];
  tagNameMap: Record<string, string>;
}>();

const emit = defineEmits<{
  delete: [rp: ReleaseProfileResponse];
  saved: [message: string];
}>();

const modalOpen = ref(false);
const editId = ref<string | null>(null);
const saving = ref(false);
const togglingId = ref<string | null>(null);
const modalError = ref('');

const indexerNameMap = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const idx of props.indexers) map[String(idx.id)] = idx.name;
  return map;
});

const form = reactive({
  name: '',
  enabled: true,
  media_type: 'any' as RuleMediaScope,
  indexer_id: '',
  tag_ids: [] as string[],
  requiredText: '',
  ignoredText: '',
});

function toggleTag(tagId: string): void {
  const idx = form.tag_ids.indexOf(tagId);
  if (idx >= 0) form.tag_ids.splice(idx, 1);
  else form.tag_ids.push(tagId);
}

function openCreate(): void {
  editId.value = null;
  modalError.value = '';
  form.name = '';
  form.enabled = true;
  form.media_type = 'any';
  form.indexer_id = '';
  form.tag_ids = [];
  form.requiredText = '';
  form.ignoredText = '';
  modalOpen.value = true;
}

function openEdit(rp: ReleaseProfileResponse): void {
  editId.value = String(rp.id);
  modalError.value = '';
  form.name = rp.name;
  form.enabled = rp.enabled;
  form.media_type = (rp.media_type ?? 'any') as RuleMediaScope;
  form.indexer_id = rp.indexer_id != null ? String(rp.indexer_id) : '';
  form.tag_ids = (rp.tag_ids ?? []).map((id) => String(id));
  form.requiredText = rp.required.join('\n');
  form.ignoredText = rp.ignored.join('\n');
  modalOpen.value = true;
}

async function toggleEnabled(rp: ReleaseProfileResponse): Promise<void> {
  togglingId.value = String(rp.id);
  try {
    await updateReleaseProfile(String(rp.id), {
      name: rp.name,
      enabled: !rp.enabled,
      media_type: (rp.media_type ?? 'any') as RuleMediaScope,
      required: rp.required,
      ignored: rp.ignored,
      indexer_id: rp.indexer_id ?? null,
      tag_ids: rp.tag_ids ?? [],
    });
    emit('saved', `${!rp.enabled ? 'Enabled' : 'Disabled'} release profile "${rp.name}".`);
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to toggle release profile.';
  } finally {
    togglingId.value = null;
  }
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
    media_type: form.media_type,
    required: split(form.requiredText),
    ignored: split(form.ignoredText),
    indexer_id: form.indexer_id ? form.indexer_id : null,
    tag_ids: form.tag_ids,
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
      <div
        v-for="rp in releaseProfiles"
        :key="String(rp.id)"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
        :class="!rp.enabled ? 'opacity-65' : ''"
      >
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="text-sm font-semibold text-fg">{{ rp.name }}</span>
            <span
              v-if="rp.media_type && rp.media_type !== 'any'"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 bg-accent-soft text-accent rounded-chip"
            >
              {{ rp.media_type }}
            </span>
            <span
              v-if="rp.indexer_id != null"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-fg rounded-chip"
            >
              {{ indexerNameMap[String(rp.indexer_id)] ?? `Indexer #${rp.indexer_id}` }}
            </span>
            <span
              v-if="!rp.enabled"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-warn-soft text-warn rounded-chip"
            >
              Disabled
            </span>
          </div>
          <div class="font-mono text-xs text-muted">{{ rp.required.length }} required · {{ rp.ignored.length }} ignored</div>
          <div v-if="rp.tag_ids && rp.tag_ids.length > 0" class="flex flex-wrap gap-1 pt-0.5">
            <span
              v-for="tid in rp.tag_ids"
              :key="String(tid)"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-fg rounded-chip"
            >
              #{{ tagNameMap[String(tid)] ?? tid }}
            </span>
          </div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="btn btn-sm"
            :aria-label="rp.enabled ? 'Disable release profile' : 'Enable release profile'"
            :disabled="togglingId === String(rp.id)"
            @click="toggleEnabled(rp)"
          >
            <Power class="h-3.5 w-3.5" :class="rp.enabled ? 'text-ok' : 'text-muted'" />
          </button>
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
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Media Type Scope</span>
            <select v-model="form.media_type" class="field text-base sm:text-sm">
              <option value="any">All Media Types</option>
              <option value="movie">Movies Only</option>
              <option value="series">Series Only</option>
              <option value="anime">Anime Only</option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Indexer Scope (optional)</span>
            <select v-model="form.indexer_id" class="field text-base sm:text-sm">
              <option value="">All Indexers</option>
              <option v-for="idx in indexers" :key="String(idx.id)" :value="String(idx.id)">
                {{ idx.name }}
              </option>
            </select>
          </label>
        </div>
        <div v-if="tags.length > 0" class="space-y-1.5">
          <span class="micro-label">Apply to Tags (optional)</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="tag in tags"
              :key="String(tag.id)"
              type="button"
              class="px-2 py-1 text-xs font-mono border rounded-chip transition-colors cursor-pointer"
              :class="
                form.tag_ids.includes(String(tag.id))
                  ? 'border-accent bg-accent text-accent-fg'
                  : 'border-border bg-bg text-muted hover:text-fg'
              "
              @click="toggleTag(String(tag.id))"
            >
              #{{ tag.name }}
            </button>
          </div>
        </div>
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

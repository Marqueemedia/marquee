<script setup lang="ts">
import { Play, Plus, Trash2 } from 'lucide-vue-next';
import { reactive, ref } from 'vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createSyncSource,
  deleteSyncSource,
  runSyncSource,
  updateSyncSource,
  type ProfileSyncSourceResponse,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';

const props = defineProps<{
  syncSources: ProfileSyncSourceResponse[];
  defaultKind: 'profilarr' | 'trash';
  defaultRepoUrl: string;
  defaultBranch: string;
  defaultMediaType: string;
}>();

const emit = defineEmits<{
  reload: [];
  notify: [message: string];
  error: [message: string];
}>();

const modalOpen = ref(false);
const modalError = ref('');
const saving = ref(false);
const togglingId = ref<string | null>(null);
const deleteTarget = ref<ProfileSyncSourceResponse | null>(null);
const deleting = ref(false);

const form = reactive({
  name: 'Dictionarry (Profilarr)',
  kind: 'profilarr',
  media_type: 'movie',
  repo_url: 'https://github.com/Dictionarry-Hub/database',
  branch: 'main',
  enabled: true,
});

function openAddSync(): void {
  form.name = props.defaultKind === 'profilarr' ? 'Dictionarry (Profilarr)' : 'TRaSH Guides';
  form.kind = props.defaultKind;
  form.repo_url = props.defaultRepoUrl;
  form.branch = props.defaultBranch;
  form.media_type = props.defaultMediaType;
  form.enabled = true;
  modalError.value = '';
  modalOpen.value = true;
}

async function saveSync(): Promise<void> {
  if (!form.name.trim() || !form.repo_url.trim()) {
    modalError.value = 'Name and repository URL are required.';
    return;
  }
  saving.value = true;
  modalError.value = '';
  try {
    await createSyncSource({
      name: form.name.trim(),
      kind: form.kind,
      media_type: form.media_type,
      repo_url: form.repo_url.trim(),
      branch: form.branch.trim() || 'main',
      enabled: form.enabled,
    });
    modalOpen.value = false;
    emit('notify', `Saved sync source "${form.name.trim()}".`);
    emit('reload');
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to create sync source.';
  } finally {
    saving.value = false;
  }
}

async function toggleEnabled(s: ProfileSyncSourceResponse): Promise<void> {
  togglingId.value = String(s.id);
  try {
    await updateSyncSource(String(s.id), {
      name: s.name,
      kind: s.kind,
      repo_url: s.repo_url,
      branch: s.branch,
      media_type: s.media_type,
      enabled: !s.enabled,
    });
    emit('notify', `${!s.enabled ? 'Enabled' : 'Paused'} auto-sync for "${s.name}".`);
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to update sync source.');
  } finally {
    togglingId.value = null;
  }
}

async function handleRun(s: ProfileSyncSourceResponse): Promise<void> {
  try {
    const res = await runSyncSource(String(s.id));
    emit('notify', `Queued profile sync for "${s.name}" (job #${res.job_id}).`);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to queue profile sync.');
  }
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  try {
    const name = deleteTarget.value.name;
    await deleteSyncSource(String(deleteTarget.value.id));
    deleteTarget.value = null;
    emit('notify', `Deleted sync source "${name}".`);
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to delete sync source.');
  } finally {
    deleting.value = false;
  }
}
</script>

<template>
  <div class="plate">
    <div class="plate-header">
      <span class="micro-label">SAVED AUTO-SYNC SOURCES ({{ syncSources.length }})</span>
      <button type="button" class="btn btn-sm" @click="openAddSync">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Source</span>
      </button>
    </div>
    <div class="plate-body">
      <p v-if="!syncSources.length" class="text-xs text-muted">
        No recurring sync sources configured yet. Add one to keep imported profiles synced on a schedule.
      </p>
      <div v-else class="divide-y divide-border rounded-ui border border-border bg-bg">
        <div
          v-for="s in syncSources"
          :key="String(s.id)"
          class="flex flex-wrap items-center justify-between gap-2 px-3 py-2.5 text-xs"
          :class="{ 'opacity-65': !s.enabled }"
        >
          <div class="min-w-0 flex-1">
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="font-semibold text-fg">{{ s.name }}</span>
              <span class="chip uppercase text-[10px]">{{ s.kind }}</span>
              <span class="chip uppercase text-[10px]">{{ s.media_type }}</span>
              <span v-if="!s.enabled" class="chip text-warn text-[10px]">PAUSED</span>
            </div>
            <div class="font-mono text-[11px] text-muted truncate">
              {{ s.repo_url }} ({{ s.branch }}) · {{ s.last_synced_at ? formatRelative(s.last_synced_at) : 'Never synced' }}
            </div>
          </div>
          <div class="flex items-center gap-1 shrink-0">
            <button
              type="button"
              class="btn btn-sm"
              :disabled="togglingId === String(s.id)"
              @click="toggleEnabled(s)"
            >
              {{ s.enabled ? 'Pause' : 'Enable' }}
            </button>
            <button type="button" class="btn btn-sm" aria-label="Sync now" title="Sync now" @click="handleRun(s)">
              <Play class="h-3.5 w-3.5" />
            </button>
            <button type="button" class="btn btn-sm btn-danger" aria-label="Delete source" title="Delete source" @click="deleteTarget = s">
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>
    </div>

    <ArchitecturalModal
      :open="modalOpen"
      title="Add Profile Sync Source"
      size="md"
      :busy="saving"
      @close="modalOpen = false"
    >
      <form id="add-sync-source-form" class="space-y-3" @submit.prevent="saveSync">
        <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>
        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input v-model="form.name" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Repository URL</span>
          <input v-model="form.repo_url" type="url" class="field font-mono text-base sm:text-sm" required />
        </label>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Kind</span>
            <select v-model="form.kind" class="field text-base sm:text-sm">
              <option value="profilarr">Profilarr</option>
              <option value="trash">TRaSH</option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Media Type</span>
            <select v-model="form.media_type" class="field text-base sm:text-sm">
              <option value="movie">Movies</option>
              <option value="series">TV Series</option>
              <option value="anime">Anime</option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Branch</span>
            <input v-model="form.branch" type="text" class="field font-mono text-base sm:text-sm" />
          </label>
        </div>
      </form>
      <template #footer>
        <button type="button" class="btn" :disabled="saving" @click="modalOpen = false">Cancel</button>
        <button type="submit" form="add-sync-source-form" class="btn btn-primary" :disabled="saving">Save</button>
      </template>
    </ArchitecturalModal>

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Delete Sync Source"
      :message="`Delete sync source '${deleteTarget?.name ?? ''}'?`"
      confirm-label="Delete"
      danger
      :busy="deleting"
      @close="deleteTarget = null"
      @confirm="confirmDelete"
    />
  </div>
</template>

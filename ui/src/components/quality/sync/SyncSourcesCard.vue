<script setup lang="ts">
/**
 * Configured community sync sources list with enable/sync/remove controls.
 */
import { KeyRound, Play, Plus, Trash2 } from 'lucide-vue-next';
import { onMounted, reactive, ref } from 'vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createSyncSource,
  deleteSyncSource,
  getQualitySyncSettings,
  runSyncSource,
  updateQualitySyncSettings,
  updateSyncSource,
  type SyncSourceWithPolicy,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';

const props = defineProps<{
  syncSources: SyncSourceWithPolicy[];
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
const deleteTarget = ref<SyncSourceWithPolicy | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);
const githubTokenConfigured = ref(false);
const githubTokenInput = ref('');
const savingToken = ref(false);

const form = reactive({
  name: 'Dictionarry (Profilarr)',
  kind: 'profilarr',
  media_type: 'movie',
  repo_url: 'https://github.com/Dictionarry-Hub/database',
  branch: 'stable',
  enabled: true,
  sync_policy: 'overwrite' as 'overwrite' | 'custom_formats_only' | 'preserve_local_scores',
  selected_profiles_csv: '',
});

function openAddSync(): void {
  form.name = props.defaultKind === 'profilarr' ? 'Dictionarry (Profilarr)' : 'TRaSH Guides';
  form.kind = props.defaultKind;
  form.repo_url = props.defaultRepoUrl;
  form.branch = props.defaultBranch;
  form.media_type = props.defaultMediaType;
  form.enabled = true;
  form.sync_policy = 'overwrite';
  form.selected_profiles_csv = '';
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
    const selectedProfiles = form.selected_profiles_csv
      .split(/[\n,]+/)
      .map((s) => s.trim())
      .filter(Boolean);
    await createSyncSource({
      name: form.name.trim(),
      kind: form.kind,
      media_type: form.media_type,
      repo_url: form.repo_url.trim(),
      branch: form.branch.trim() || (form.kind === 'trash' ? 'master' : 'stable'),
      enabled: form.enabled,
      selected_profiles: selectedProfiles,
      sync_policy: form.sync_policy,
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

async function toggleEnabled(s: SyncSourceWithPolicy): Promise<void> {
  togglingId.value = String(s.id);
  try {
    const policy =
      s.sync_policy === 'custom_formats_only' || s.sync_policy === 'preserve_local_scores'
        ? s.sync_policy
        : 'overwrite';
    await updateSyncSource(String(s.id), {
      name: s.name,
      kind: s.kind,
      repo_url: s.repo_url,
      branch: s.branch,
      media_type: s.media_type,
      enabled: !s.enabled,
      selected_profiles: s.selected_profiles ?? [],
      sync_policy: policy,
    });
    emit('notify', `${!s.enabled ? 'Enabled' : 'Paused'} auto-sync for "${s.name}".`);
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to update sync source.');
  } finally {
    togglingId.value = null;
  }
}

async function handleRun(s: SyncSourceWithPolicy): Promise<void> {
  try {
    const res = await runSyncSource(String(s.id));
    emit('notify', `Queued profile sync for "${s.name}" (job #${res.job_id}).`);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to queue profile sync.');
  }
}

async function saveGithubToken(clear = false): Promise<void> {
  savingToken.value = true;
  try {
    const res = await updateQualitySyncSettings(
      clear
        ? { clear_github_token: true }
        : { github_token: githubTokenInput.value.trim() },
    );
    githubTokenConfigured.value = res.github_token_configured;
    githubTokenInput.value = '';
    emit(
      'notify',
      res.github_token_configured
        ? 'Saved encrypted GitHub token for quality syncs.'
        : 'Cleared GitHub token for quality syncs.',
    );
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to update GitHub token.');
  } finally {
    savingToken.value = false;
  }
}

onMounted(() => {
  void getQualitySyncSettings()
    .then((res) => {
      githubTokenConfigured.value = res.github_token_configured;
    })
    .catch(() => {});
});

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    const name = deleteTarget.value.name;
    await deleteSyncSource(String(deleteTarget.value.id));
    deleteTarget.value = null;
    deleteError.value = null;
    emit('notify', `Deleted sync source "${name}".`);
    emit('reload');
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Failed to delete sync source.';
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
    <div class="plate-body space-y-3">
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
              <span v-if="s.sync_policy && s.sync_policy !== 'overwrite'" class="chip text-info text-[10px] uppercase">
                {{ s.sync_policy.replace(/_/g, ' ') }}
              </span>
              <span v-if="s.selected_profiles?.length" class="chip font-mono text-[10px]">
                {{ s.selected_profiles.length }} selected
              </span>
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
            <button type="button" class="btn btn-sm btn-danger" aria-label="Delete source" title="Delete source" @click="deleteError = null; deleteTarget = s">
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>

      <!-- Optional Encrypted GitHub PAT for higher GitHub API rate limits -->
      <div class="rounded-ui border border-border bg-bg p-2.5 space-y-2 text-xs">
        <div class="flex flex-wrap items-center justify-between gap-1.5">
          <span class="micro-label flex items-center gap-1.5">
            <KeyRound class="h-3 w-3 text-muted" />
            <span>GITHUB TOKEN (OPTIONAL)</span>
          </span>
          <span class="chip text-[10px]" :class="githubTokenConfigured ? 'text-ok' : 'text-muted'">
            {{ githubTokenConfigured ? 'CONFIGURED (ENCRYPTED)' : 'UNAUTHENTICATED (60 REQ/HR)' }}
          </span>
        </div>
        <div class="flex flex-col sm:flex-row gap-1.5">
          <input
            v-model="githubTokenInput"
            type="password"
            autocomplete="new-password"
            aria-label="GitHub Personal Access Token"
            :placeholder="githubTokenConfigured ? 'Enter new token to replace…' : 'ghp_… (raises GitHub API quota to 5,000 req/hr)'"
            class="field flex-1 font-mono text-base sm:text-xs"
          />
          <button
            type="button"
            class="btn btn-sm btn-primary shrink-0"
            :disabled="savingToken || !githubTokenInput.trim()"
            @click="saveGithubToken(false)"
          >
            Save Token
          </button>
          <button
            v-if="githubTokenConfigured"
            type="button"
            class="btn btn-sm shrink-0"
            :disabled="savingToken"
            @click="saveGithubToken(true)"
          >
            Clear
          </button>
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
        <label class="block space-y-1">
          <span class="micro-label">Sync Policy</span>
          <select v-model="form.sync_policy" class="field text-base sm:text-sm">
            <option value="overwrite">Overwrite — sync Custom Formats &amp; update matched profiles</option>
            <option value="preserve_local_scores">Preserve Local Scores — keep local CF score tweaks on existing profiles</option>
            <option value="custom_formats_only">Custom Formats Only — sync CFs without modifying profiles</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Selected Profiles Filter (optional, comma-separated slugs)</span>
          <input
            v-model="form.selected_profiles_csv"
            type="text"
            placeholder="Leave blank for all, or e.g. uhd-bluray-web, hd-bluray-web"
            class="field font-mono text-base sm:text-xs"
          />
        </label>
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
      :error="deleteError"
      @close="deleteTarget = null; deleteError = null"
      @confirm="confirmDelete"
    />
  </div>
</template>

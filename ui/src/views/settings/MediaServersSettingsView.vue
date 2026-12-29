<script setup lang="ts">
/**
 * Settings view managing configured media server targets (Plex, Jellyfin, Emby, Silo).
 * Owns list loading, connection testing, refresh triggers, and delete confirmation;
 * delegates create/edit forms to `MediaServerFormModal.vue`.
 */
import { computed, onMounted, ref } from 'vue';
import { CheckCircle2, FlaskConical, Loader2, Pencil, Plus, RefreshCw, Trash2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import MediaServerFormModal from '@/components/settings/MediaServerFormModal.vue';
import {
  deleteMediaServer,
  listMediaServers,
  refreshAllMediaServers,
  refreshMediaServer,
  testMediaServer,
  type MediaServerResponse,
} from '@/api/integrations';
import { listTags, type TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';
import { MEDIA_SERVER_PROVIDERS } from '@/lib/integrationDescriptors';
import { useAuthStore } from '@/stores/auth';

const auth = useAuthStore();
const canManageLibraries = computed(() => auth.hasPermission('library.manage'));

const loading = ref(true);
const error = ref('');
const feedback = ref('');
const servers = ref<MediaServerResponse[]>([]);
const tags = ref<TagResponse[]>([]);
const tagNameMap = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const t of tags.value) map[String(t.id)] = t.name;
  return map;
});
const busyId = ref<string | null>(null);
const busyAction = ref<'test' | 'refresh' | null>(null);
const refreshingAll = ref(false);

const modalOpen = ref(false);
const editingServer = ref<MediaServerResponse | null>(null);
const deleteTarget = ref<MediaServerResponse | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function requestDelete(s: MediaServerResponse): void {
  deleteError.value = null;
  deleteTarget.value = s;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

function serverStatus(s: MediaServerResponse): { state: 'ok' | 'error' | 'disabled' | 'unknown'; label: string } {
  if (!s.enabled) return { state: 'disabled', label: 'Disabled' };
  if (s.last_status === 'ok') return { state: 'ok', label: 'Connected' };
  if (s.last_status === 'error' || s.last_error) return { state: 'error', label: 'Error' };
  return { state: 'unknown', label: 'Not Tested' };
}

async function load(silent = false): Promise<void> {
  if (!silent) {
    loading.value = true;
    error.value = '';
  }
  try {
    const [srvList, tagList] = await Promise.all([
      listMediaServers(),
      listTags().catch(() => [] as TagResponse[]),
    ]);
    servers.value = srvList;
    tags.value = tagList;
  } catch (err) {
    if (!silent || !error.value) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load media servers.';
    }
  } finally {
    loading.value = false;
  }
}

async function handleTest(s: MediaServerResponse): Promise<void> {
  busyId.value = String(s.id);
  busyAction.value = 'test';
  error.value = '';
  feedback.value = '';
  try {
    const res = await testMediaServer(String(s.id));
    feedback.value = `Connected to ${res.server_name} (${res.server_version}) — ${res.libraries.length} libraries.`;
    await load(true);
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : `Connection failed for "${s.name}".`;
    await load(true);
  } finally {
    busyId.value = null;
    busyAction.value = null;
  }
}

async function handleRefresh(s: MediaServerResponse): Promise<void> {
  if (!canManageLibraries.value) return;
  busyId.value = String(s.id);
  busyAction.value = 'refresh';
  error.value = '';
  feedback.value = '';
  try {
    const res = await refreshMediaServer(String(s.id));
    feedback.value = `${res.server_name}: ${res.message}`;
    await load(true);
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : `Refresh failed for "${s.name}".`;
    await load(true);
  } finally {
    busyId.value = null;
    busyAction.value = null;
  }
}

async function handleRefreshAll(): Promise<void> {
  if (!canManageLibraries.value) return;
  refreshingAll.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const res = await refreshAllMediaServers();
    feedback.value = `Triggered refresh on ${res.length} media server(s).`;
    await load(true);
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Refresh all failed.';
  } finally {
    refreshingAll.value = false;
  }
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    await deleteMediaServer(String(deleteTarget.value.id));
    closeDeleteModal();
    await load();
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Failed to delete media server.';
  } finally {
    deleting.value = false;
  }
}

onMounted(() => void load());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-sm text-muted">
        Connect Plex, Jellyfin, Emby, or Silo servers to trigger targeted library refreshes on import, upgrade, rename, or delete.
      </p>
      <div class="flex items-center gap-2 shrink-0">
        <button
          v-if="servers.length > 0 && canManageLibraries"
          type="button"
          class="btn btn-sm"
          :disabled="refreshingAll"
          @click="handleRefreshAll"
        >
          <Loader2 v-if="refreshingAll" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Refresh All</span>
        </button>
        <button type="button" class="btn btn-primary" @click="editingServer = null; modalOpen = true">
          <Plus class="h-3.5 w-3.5" />
          <span>Add Media Server</span>
        </button>
      </div>
    </div>

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading media servers…</div>
    <div
      v-else-if="servers.length === 0"
      class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
    >
      No media servers connected yet.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
        <div
          v-for="s in servers"
          :key="String(s.id)"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
          :class="!s.enabled ? 'opacity-65' : ''"
        >
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-2">
              <span class="text-sm font-semibold text-fg">{{ s.name }}</span>
              <span
                class="inline-flex items-center gap-1.5 px-1.5 py-0.5 font-mono text-[10px] uppercase border rounded-chip"
                :class="{
                  'border-ok/40 bg-ok-soft text-ok': serverStatus(s).state === 'ok',
                  'border-err/40 bg-err-soft text-err': serverStatus(s).state === 'error',
                  'border-warn/40 bg-warn-soft text-warn': serverStatus(s).state === 'disabled',
                  'border-border bg-obi text-muted': serverStatus(s).state === 'unknown',
                }"
              >
                <span
                  class="h-1.5 w-1.5 rounded-full"
                  :class="{
                    'bg-ok': serverStatus(s).state === 'ok',
                    'bg-err': serverStatus(s).state === 'error',
                    'bg-warn': serverStatus(s).state === 'disabled',
                    'bg-muted': serverStatus(s).state === 'unknown',
                  }"
                />
                {{ serverStatus(s).label }}
              </span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-muted rounded-chip">
                {{ MEDIA_SERVER_PROVIDERS[s.server_type]?.shortLabel ?? s.server_type }}
              </span>
              <span v-if="s.server_version" class="font-mono text-[11px] text-muted">v{{ s.server_version }}</span>
              <span
                v-if="s.machine_id"
                class="font-mono text-[10px] text-muted truncate max-w-[14rem]"
                :title="`Machine ID: ${s.machine_id}`"
              >
                ID {{ s.machine_id }}
              </span>
            </div>
            <div v-if="s.tag_ids && s.tag_ids.length > 0" class="flex flex-wrap gap-1 pt-0.5">
              <span
                v-for="tid in s.tag_ids"
                :key="String(tid)"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-fg rounded-chip"
              >
                #{{ tagNameMap[String(tid)] ?? tid }}
              </span>
            </div>
            <div class="font-mono text-xs text-muted break-all">{{ s.base_url }}</div>
            <div v-if="s.last_synced_at" class="font-mono text-[11px] text-muted">
              Last checked {{ formatRelative(s.last_synced_at) }}
            </div>
            <div v-if="s.last_error" class="font-mono text-[11px] text-err break-words">{{ s.last_error }}</div>
          </div>

          <div class="flex items-center gap-1.5 shrink-0">
            <button type="button" class="btn btn-sm" :disabled="busyId === String(s.id)" @click="handleTest(s)">
              <Loader2 v-if="busyId === String(s.id) && busyAction === 'test'" class="h-3.5 w-3.5 animate-spin" />
              <FlaskConical v-else class="h-3.5 w-3.5" />
              <span>Test</span>
            </button>
            <button
              v-if="canManageLibraries"
              type="button"
              class="btn btn-sm"
              :disabled="busyId === String(s.id)"
              @click="handleRefresh(s)"
            >
              <Loader2 v-if="busyId === String(s.id) && busyAction === 'refresh'" class="h-3.5 w-3.5 animate-spin" />
              <RefreshCw v-else class="h-3.5 w-3.5" />
              <span>Refresh</span>
            </button>
          <button
            type="button"
            class="btn btn-sm"
            :aria-label="`Edit media server ${s.name}`"
            title="Edit media server"
            @click="editingServer = s; modalOpen = true"
          >
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            class="btn btn-sm text-err"
            :aria-label="`Delete media server ${s.name}`"
            title="Delete media server"
            @click="requestDelete(s)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <MediaServerFormModal
      :open="modalOpen"
      :editing="editingServer"
      :tags="tags"
      @close="modalOpen = false"
      @saved="load()"
    />

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Delete Media Server"
      :message="deleteTarget ? `Remove '${deleteTarget.name}'?` : null"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>

<script setup lang="ts">
/**
 * Downloads settings view managing download clients, remote path mappings, and CDH/file hygiene (`/settings/downloads`).
 *
 * Orchestrates `DownloadClientFormModal`, `FolderBrowser`, and `FileHygieneTab` across Clients,
 * Remote Path Mappings, and Download Handling tabs. Route requires `system.settings`.
 */
import { computed, onMounted, reactive, ref } from 'vue';
import { CheckCircle2, FlaskConical, FolderSearch, Loader2, Pencil, Plus, Power, RefreshCw, Save, Trash2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import FolderBrowser from '@/components/common/FolderBrowser.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import DownloadClientFormModal from '@/components/settings/DownloadClientFormModal.vue';
import FileHygieneTab from '@/components/settings/media-management/FileHygieneTab.vue';
import {
  createRemotePathMapping,
  deleteDownloadClient,
  deleteRemotePathMapping,
  listDownloadClients,
  listRemotePathMappings,
  testDownloadClient,
  updateDownloadClient,
  type DownloadClientResponse,
  type RemotePathMappingResponse,
} from '@/api/acquisition';
import {
  getHygienePolicy,
  putHygienePolicy,
  type HygienePolicy,
} from '@/api/mediaManagement';
import {
  getAutomationSettings,
  putAutomationSettings,
  type AutomationSettingsDto,
} from '@/api/settings';
import { listTags, type TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import { toFiniteInt } from '@/lib/formUtils';

const activeTab = ref<'clients' | 'mappings' | 'handling'>('clients');
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const clients = ref<DownloadClientResponse[]>([]);
const mappings = ref<RemotePathMappingResponse[]>([]);
const tags = ref<TagResponse[]>([]);
const tagNameMap = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const t of tags.value) map[String(t.id)] = t.name;
  return map;
});
const testingId = ref<string | null>(null);
const togglingId = ref<string | null>(null);

const clientModalOpen = ref(false);
const clientEditing = ref<DownloadClientResponse | null>(null);

const mappingForm = reactive({ host: '', remote_path: '', local_path: '' });
const savingMapping = ref(false);
const showMappingBrowser = ref(false);

const deleteTarget = ref<{ kind: 'client' | 'mapping'; id: string; label: string } | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function requestDelete(target: { kind: 'client' | 'mapping'; id: string; label: string }): void {
  deleteError.value = null;
  deleteTarget.value = target;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

// Completed download handling, seeding limits & queue hygiene (via /api/v1/settings/automation)
const automationBase = ref<AutomationSettingsDto | null>(null);
const savingHandling = ref(false);
const hygiene = ref<HygienePolicy | null>(null);
const blockedExtText = ref('');
const blockedPatternsText = ref('');
const allowedPatternsText = ref('');
const savingHygiene = ref(false);
const handling = reactive({
  cdh_interval_seconds: 60,
  max_concurrent_downloads: 0,
  default_seed_ratio_limit: null as number | null,
  default_seed_time_limit_mins: null as number | null,
  auto_blocklist_on_failure: true,
  stalled_cleanup_enabled: false,
  max_stalled_mins: 180,
  max_metadata_mins: 60,
  min_download_speed_kbps: 0,
  max_download_eta_hours: 0,
  stalled_max_progress_pct: 95,
});

const tabs = computed(() => [
  { id: 'clients', label: 'Download Clients', count: clients.value.length },
  { id: 'mappings', label: 'Remote Path Mappings', count: mappings.value.length },
  { id: 'handling', label: 'Download Handling' },
]);

async function loadAll(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [c, m, auto, tagList, hyg] = await Promise.all([
      listDownloadClients(),
      listRemotePathMappings(),
      getAutomationSettings().catch(() => null),
      listTags().catch(() => [] as TagResponse[]),
      getHygienePolicy().catch(() => null),
    ]);
    clients.value = c;
    mappings.value = m;
    tags.value = tagList;
    if (hyg) {
      hygiene.value = {
        ...hyg,
        blocked_filename_patterns: hyg.blocked_filename_patterns ?? [],
        allowed_patterns: hyg.allowed_patterns ?? [],
        block_packed_archives: hyg.block_packed_archives ?? false,
        packed_archive_wait_mins: hyg.packed_archive_wait_mins ?? 45,
      };
      blockedExtText.value = hyg.blocked_extensions.join(', ');
      blockedPatternsText.value = (hyg.blocked_filename_patterns ?? []).join(', ');
      allowedPatternsText.value = (hyg.allowed_patterns ?? []).join(', ');
    }
    if (auto) {
      automationBase.value = auto;
      handling.cdh_interval_seconds = auto.cdh_interval_seconds;
      handling.max_concurrent_downloads = auto.max_concurrent_downloads;
      handling.default_seed_ratio_limit = auto.default_seed_ratio_limit ?? null;
      handling.default_seed_time_limit_mins = auto.default_seed_time_limit_mins ?? null;
      handling.auto_blocklist_on_failure = auto.auto_blocklist_on_failure;
      handling.stalled_cleanup_enabled = auto.stalled_cleanup_enabled ?? false;
      handling.max_stalled_mins = auto.max_stalled_mins ?? 180;
      handling.max_metadata_mins = auto.max_metadata_mins ?? 60;
      handling.min_download_speed_kbps = auto.min_download_speed_kbps ?? 0;
      handling.max_download_eta_hours = auto.max_download_eta_hours ?? 0;
      handling.stalled_max_progress_pct = auto.stalled_max_progress_pct ?? 95;
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load download clients.';
  } finally {
    loading.value = false;
  }
}

const CLIENT_TYPE_LABELS: Record<string, string> = {
  qbittorrent: 'qBittorrent',
  transmission: 'Transmission',
  deluge: 'Deluge',
  rtorrent: 'rTorrent',
  sabnzbd: 'SABnzbd',
  nzbget: 'NZBGet',
};

function clientTypeLabel(clientType: string): string {
  return CLIENT_TYPE_LABELS[clientType.toLowerCase()] ?? clientType;
}

function clientProtocolBadgeClass(protocol: string): string {
  const p = protocol.toLowerCase();
  if (p === 'torrent') return 'border-info/40 bg-info-soft text-info';
  if (p === 'usenet') return 'border-warn/40 bg-warn-soft text-warn';
  return 'border-border bg-chip text-muted';
}

function clientRowToneClass(c: DownloadClientResponse): string {
  if (!c.enabled) return 'border-l-2 border-l-muted/50 bg-bg/40 opacity-75';
  if (c.last_error) return 'border-l-2 border-l-[var(--err)]';
  return 'border-l-2 border-l-[var(--ok)]';
}

async function handleToggleClientEnabled(c: DownloadClientResponse): Promise<void> {
  const idStr = String(c.id);
  if (togglingId.value === idStr) return;
  togglingId.value = idStr;
  error.value = '';
  feedback.value = '';
  const nextEnabled = !c.enabled;
  try {
    const saved = await updateDownloadClient(idStr, {
      name: c.name,
      client_type: c.client_type,
      base_url: c.base_url,
      username: c.username ?? null,
      secret: null,
      category_movies: c.category_movies,
      category_tv: c.category_tv,
      category_anime: c.category_anime,
      priority: c.priority,
      enabled: nextEnabled,
      remove_completed: c.remove_completed,
      remove_failed: c.remove_failed,
      add_paused: c.add_paused,
      ignore_tls_errors: c.ignore_tls_errors,
      seed_relocate_path: c.seed_relocate_path ?? null,
      tag_ids: (c.tag_ids ?? []).map((id) => String(id)),
      options: c.options,
    });
    const idx = clients.value.findIndex((item) => String(item.id) === idStr);
    if (idx >= 0) clients.value[idx] = saved;
    feedback.value = `${saved.enabled ? 'Enabled' : 'Disabled'} download client "${saved.name}".`;
  } catch (err) {
    error.value =
      err instanceof ApiClientError
        ? err.message
        : `Failed to ${nextEnabled ? 'enable' : 'disable'} "${c.name}".`;
  } finally {
    togglingId.value = null;
  }
}

async function handleTestClient(c: DownloadClientResponse): Promise<void> {
  testingId.value = String(c.id);
  error.value = '';
  feedback.value = '';
  try {
    const res = await testDownloadClient(String(c.id));
    feedback.value = `Client "${c.name}" connected (${res.version || 'OK'}).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : `Connection test failed for "${c.name}".`;
  } finally {
    testingId.value = null;
  }
}

async function addMapping(): Promise<void> {
  if (!mappingForm.host.trim() || !mappingForm.remote_path.trim() || !mappingForm.local_path.trim()) return;
  savingMapping.value = true;
  error.value = '';
  try {
    await createRemotePathMapping({
      host: mappingForm.host.trim(),
      remote_path: mappingForm.remote_path.trim(),
      local_path: mappingForm.local_path.trim(),
    });
    mappingForm.host = '';
    mappingForm.remote_path = '';
    mappingForm.local_path = '';
    await loadAll();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to create remote path mapping.';
  } finally {
    savingMapping.value = false;
  }
}

async function saveHandling(): Promise<void> {
  savingHandling.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const current = automationBase.value ?? (await getAutomationSettings());
    const saved = await putAutomationSettings({
      ...current,
      cdh_interval_seconds: toFiniteInt(handling.cdh_interval_seconds, 60, { min: 15, max: 3600 }),
      max_concurrent_downloads: toFiniteInt(handling.max_concurrent_downloads, 0, { min: 0, max: 100 }),
      default_seed_ratio_limit:
        handling.default_seed_ratio_limit != null &&
        String(handling.default_seed_ratio_limit) !== '' &&
        Number.isFinite(Number(handling.default_seed_ratio_limit))
          ? Number(handling.default_seed_ratio_limit)
          : null,
      default_seed_time_limit_mins:
        handling.default_seed_time_limit_mins != null &&
        String(handling.default_seed_time_limit_mins) !== '' &&
        Number.isFinite(Number(handling.default_seed_time_limit_mins))
          ? Math.trunc(Number(handling.default_seed_time_limit_mins))
          : null,
      auto_blocklist_on_failure: handling.auto_blocklist_on_failure,
      stalled_cleanup_enabled: handling.stalled_cleanup_enabled,
      max_stalled_mins: toFiniteInt(handling.max_stalled_mins, 180, { min: 1, max: 43200 }),
      max_metadata_mins: toFiniteInt(handling.max_metadata_mins, 60, { min: 1, max: 10080 }),
      min_download_speed_kbps: toFiniteInt(handling.min_download_speed_kbps, 0, {
        min: 0,
        max: 1000000,
      }),
      max_download_eta_hours: toFiniteInt(handling.max_download_eta_hours, 0, { min: 0, max: 720 }),
      stalled_max_progress_pct: toFiniteInt(handling.stalled_max_progress_pct, 95, {
        min: 0,
        max: 100,
      }),
      cross_seed_api_key: null,
    });
    automationBase.value = saved;
    feedback.value = 'Download handling & queue limits saved.';
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save download handling settings.';
  } finally {
    savingHandling.value = false;
  }
}

async function saveHygiene(): Promise<void> {
  if (!hygiene.value) return;
  savingHygiene.value = true;
  error.value = '';
  feedback.value = '';
  try {
    hygiene.value = await putHygienePolicy({
      block_no_video_torrents: hygiene.value.block_no_video_torrents,
      blocked_extensions: blockedExtText.value
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean),
      blocked_filename_patterns: blockedPatternsText.value
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean),
      allowed_patterns: allowedPatternsText.value
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean),
      block_packed_archives: Boolean(hygiene.value.block_packed_archives),
      packed_archive_wait_mins: toFiniteInt(hygiene.value.packed_archive_wait_mins, 45, {
        min: 0,
        max: 1440,
      }),
    });
    blockedExtText.value = hygiene.value.blocked_extensions.join(', ');
    blockedPatternsText.value = (hygiene.value.blocked_filename_patterns ?? []).join(', ');
    allowedPatternsText.value = (hygiene.value.allowed_patterns ?? []).join(', ');
    feedback.value = 'Download hygiene policy saved.';
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save hygiene policy.';
  } finally {
    savingHygiene.value = false;
  }
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    if (deleteTarget.value.kind === 'client') await deleteDownloadClient(deleteTarget.value.id);
    else await deleteRemotePathMapping(deleteTarget.value.id);
    closeDeleteModal();
    await loadAll();
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Delete failed.';
  } finally {
    deleting.value = false;
  }
}

onMounted(() => void loadAll());
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Manage torrent &amp; usenet download clients, container remote path mappings, completed download handling, and queue hygiene.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Download client sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading download clients…</div>

    <section v-else-if="activeTab === 'clients'" class="space-y-3">
      <div class="flex justify-end">
        <button
          type="button"
          class="btn btn-primary"
          @click="clientEditing = null; clientModalOpen = true"
        >
          <Plus class="h-3.5 w-3.5" />
          <span>Add Download Client</span>
        </button>
      </div>

      <div
        v-if="clients.length === 0"
        class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
      >
        No download clients configured yet.
      </div>
      <div v-else class="divide-y divide-border border border-border rounded-ui bg-card overflow-hidden">
        <div
          v-for="c in clients"
          :key="String(c.id)"
          class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0 transition-colors"
          :class="clientRowToneClass(c)"
        >
          <div class="min-w-0 space-y-1">
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="text-sm font-semibold text-fg">{{ c.name }}</span>
              <span
                class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase border rounded-chip"
                :class="
                  c.enabled
                    ? 'border-ok/40 bg-ok-soft text-ok'
                    : 'border-warn/40 bg-warn-soft text-warn'
                "
              >
                <span
                  class="h-1.5 w-1.5 rounded-full"
                  :class="c.enabled ? 'bg-[var(--ok)]' : 'bg-[var(--warn)]'"
                />
                <span>{{ c.enabled ? 'Enabled' : 'Disabled' }}</span>
              </span>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase border rounded-chip"
                :class="clientProtocolBadgeClass(c.protocol)"
              >
                {{ c.protocol }}
              </span>
              <span class="px-1.5 py-0.5 font-mono text-[10px] font-semibold border border-border-strong bg-obi text-fg rounded-chip">
                {{ clientTypeLabel(c.client_type) }}
              </span>
              <span
                v-if="c.source === 'prowlarr'"
                class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase border border-accent/40 bg-accent-soft text-accent rounded-chip"
                title="Synced automatically from Prowlarr"
              >
                <RefreshCw class="h-2.5 w-2.5" />
                <span>Prowlarr Sync</span>
              </span>
              <span
                v-else
                class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-chip text-muted rounded-chip"
                title="Added manually in Marquee"
              >
                Manual
              </span>
            </div>
            <div class="font-mono text-xs text-muted break-all">{{ c.base_url }}</div>
            <div class="flex flex-wrap items-center gap-2 font-mono text-[11px] text-muted">
              <span>Priority {{ c.priority }}</span>
              <span>· Categories: {{ c.category_movies }} / {{ c.category_tv }} / {{ c.category_anime }}</span>
            </div>
            <div v-if="c.tag_ids?.length > 0" class="flex flex-wrap gap-1 pt-0.5">
              <span
                v-for="tid in c.tag_ids"
                :key="String(tid)"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-muted rounded-chip"
              >
                #{{ tagNameMap[String(tid)] ?? tid }}
              </span>
            </div>
            <div v-if="c.last_error" class="font-mono text-[11px] text-err break-words">{{ c.last_error }}</div>
          </div>

          <div class="flex flex-wrap items-center gap-1.5 shrink-0">
            <button
              type="button"
              class="btn btn-sm"
              :class="c.enabled ? 'text-muted hover:text-warn' : 'border-ok/40 text-ok'"
              :disabled="togglingId === String(c.id)"
              :aria-pressed="c.enabled"
              :aria-label="`${c.enabled ? 'Disable' : 'Enable'} download client ${c.name}`"
              :title="c.enabled ? 'Disable download client' : 'Enable download client'"
              @click="handleToggleClientEnabled(c)"
            >
              <Loader2 v-if="togglingId === String(c.id)" class="h-3.5 w-3.5 animate-spin" />
              <Power v-else class="h-3.5 w-3.5" />
              <span>{{ c.enabled ? 'Disable' : 'Enable' }}</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="testingId === String(c.id)"
              @click="handleTestClient(c)"
            >
              <Loader2 v-if="testingId === String(c.id)" class="h-3.5 w-3.5 animate-spin" />
              <FlaskConical v-else class="h-3.5 w-3.5" />
              <span>Test</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :aria-label="`Edit download client ${c.name}`"
              title="Edit download client"
              @click="clientEditing = c; clientModalOpen = true"
            >
              <Pencil class="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              class="btn btn-sm text-err"
              :aria-label="`Delete download client ${c.name}`"
              title="Delete download client"
              @click="requestDelete({ kind: 'client', id: String(c.id), label: c.name })"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      </div>
    </section>

    <section v-else-if="activeTab === 'mappings'" class="space-y-4">
      <form class="border border-border bg-card rounded-ui p-4 space-y-3" @submit.prevent="addMapping">
        <div class="micro-label">ADD REMOTE PATH MAPPING</div>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <input v-model="mappingForm.host" aria-label="Download client host" type="text" class="field font-mono text-base sm:text-sm" placeholder="Host (e.g. qbittorrent)" required />
          <input v-model="mappingForm.remote_path" aria-label="Remote download path" type="text" class="field font-mono text-base sm:text-sm" placeholder="Remote path (/downloads)" required />
          <div class="flex gap-1.5">
            <input v-model="mappingForm.local_path" aria-label="Local Marquee path" type="text" class="field flex-1 font-mono text-base sm:text-sm" placeholder="Local path (/data/torrents)" required />
            <button type="button" class="btn btn-sm shrink-0" aria-label="Browse local path" title="Browse local path" @click="showMappingBrowser = !showMappingBrowser">
              <FolderSearch class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
        <FolderBrowser
          v-if="showMappingBrowser"
          :initial-path="mappingForm.local_path || '/'"
          @select="(p) => { mappingForm.local_path = p; showMappingBrowser = false; }"
          @cancel="showMappingBrowser = false"
        />
        <div class="flex justify-end">
          <button type="submit" class="btn btn-primary btn-sm" :disabled="savingMapping">
            <Plus class="h-3.5 w-3.5" />
            <span>Add Mapping</span>
          </button>
        </div>
      </form>

      <div class="divide-y divide-border border border-border rounded-ui bg-card">
        <div v-if="mappings.length === 0" class="py-8 text-center text-xs font-mono text-muted">
          No remote path mappings configured.
        </div>
        <div
          v-for="m in mappings"
          :key="String(m.id)"
          class="p-3.5 flex items-center justify-between gap-2 font-mono text-xs min-w-0"
        >
          <div class="min-w-0 space-y-0.5">
            <div class="text-fg font-semibold">{{ m.host }}</div>
            <div class="text-muted break-all">{{ m.remote_path }} → {{ m.local_path }}</div>
          </div>
          <button
            type="button"
            class="btn btn-sm text-err shrink-0"
            :aria-label="`Delete remote path mapping for ${m.host}`"
            title="Delete remote path mapping"
            @click="requestDelete({ kind: 'mapping', id: String(m.id), label: `${m.host}: ${m.remote_path}` })"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </section>

    <div v-else class="space-y-4">
      <form
        class="border border-border bg-card rounded-ui overflow-hidden"
        @submit.prevent="saveHandling"
      >
        <header class="border-b border-border bg-obi px-4 py-2.5">
          <span class="micro-label">COMPLETED DOWNLOAD HANDLING, SEEDING &amp; STALLED CLEANUP</span>
        </header>
        <div class="p-4 space-y-4">
          <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
            <label class="block space-y-1">
              <span class="micro-label">CDH Poll Interval (sec)</span>
              <input v-model.number="handling.cdh_interval_seconds" type="number" min="15" max="3600" class="field font-mono text-base sm:text-sm" />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Max Concurrent DLs (0 = unlimited)</span>
              <input v-model.number="handling.max_concurrent_downloads" type="number" min="0" max="100" class="field font-mono text-base sm:text-sm" />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Default Seed Ratio</span>
              <input
                v-model.number="handling.default_seed_ratio_limit"
                type="number"
                step="0.1"
                min="0"
                class="field font-mono text-base sm:text-sm"
                placeholder="Client default"
              />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Default Seed Time (min)</span>
              <input
                v-model.number="handling.default_seed_time_limit_mins"
                type="number"
                min="0"
                class="field font-mono text-base sm:text-sm"
                placeholder="Client default"
              />
            </label>
          </div>

          <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-3">
            <label class="block space-y-1">
              <span class="micro-label">Max Stalled Time (min)</span>
              <input v-model.number="handling.max_stalled_mins" type="number" min="1" max="43200" class="field font-mono text-base sm:text-sm" />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Max Metadata Wait (min)</span>
              <input v-model.number="handling.max_metadata_mins" type="number" min="1" max="10080" class="field font-mono text-base sm:text-sm" />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Min Speed Floor (KB/s)</span>
              <input v-model.number="handling.min_download_speed_kbps" type="number" min="0" max="1000000" class="field font-mono text-base sm:text-sm" placeholder="0 = off" />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Max ETA Ceiling (hrs)</span>
              <input v-model.number="handling.max_download_eta_hours" type="number" min="0" max="720" class="field font-mono text-base sm:text-sm" placeholder="0 = off" />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">H&amp;R Progress Guard (%)</span>
              <input v-model.number="handling.stalled_max_progress_pct" type="number" min="0" max="100" class="field font-mono text-base sm:text-sm" />
            </label>
          </div>
          <p class="text-[11px] text-muted">
            Stalled &amp; slow eviction skips downloads at or above the H&amp;R Progress Guard (100% disables the cap) and requires sustained speed recovery before resetting timers. Fatal tracker errors (unregistered/deleted/banned) fail fast automatically.
          </p>

          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5 pt-2 border-t border-border">
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="handling.auto_blocklist_on_failure" type="checkbox" class="accent-[var(--accent)]" />
              <span>Auto-blocklist failed downloads</span>
            </label>
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="handling.stalled_cleanup_enabled" type="checkbox" class="accent-[var(--accent)]" />
              <span>Auto-remove stalled &amp; metadata-stuck torrents</span>
            </label>
          </div>
        </div>
        <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
          <button type="submit" class="btn btn-primary" :disabled="savingHandling">
            <Loader2 v-if="savingHandling" class="h-3.5 w-3.5 animate-spin" />
            <Save v-else class="h-3.5 w-3.5" />
            <span>Save Download Handling</span>
          </button>
        </footer>
      </form>

      <FileHygieneTab
        v-if="hygiene"
        v-model:blocked-ext-text="blockedExtText"
        v-model:blocked-patterns-text="blockedPatternsText"
        v-model:allowed-patterns-text="allowedPatternsText"
        :hygiene="hygiene"
        :saving="savingHygiene"
        @save="saveHygiene"
      />
    </div>

    <DownloadClientFormModal
      :open="clientModalOpen"
      :editing="clientEditing"
      :tags="tags"
      @close="clientModalOpen = false"
      @saved="loadAll()"
    />

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Confirm Deletion"
      :message="deleteTarget ? `Delete '${deleteTarget.label}'?` : null"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>

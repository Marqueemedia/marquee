<script setup lang="ts">
/**
 * Physical libraries, virtual smart-libraries, and cross-cutting tags settings view (`/settings/libraries`).
 *
 * Uses `useAuthStore`, `useShellStore`, `useJobsStore`, `useSettingsTab`, and `useSseEvent` to manage
 * library CRUD, root folders, scans, virtual library rules, and reusable tags.
 * Route requires `system.settings` or `library.manage`; deletions require `library.delete`.
 */
import { computed, onMounted, ref } from 'vue';
import { Loader2, X } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import LibraryFormModal from '@/components/settings/LibraryFormModal.vue';
import LibrariesListTab from '@/components/settings/libraries/LibrariesListTab.vue';
import TagsTab from '@/components/settings/libraries/TagsTab.vue';
import VirtualLibrariesTab from '@/components/settings/libraries/VirtualLibrariesTab.vue';
import VirtualLibraryFormModal from '@/components/settings/libraries/VirtualLibraryFormModal.vue';
import {
  deleteLibrary,
  deleteVirtualLibrary,
  listLibraries,
  listVirtualLibraries,
  scanAllLibraries,
  scanLibrary,
  updateLibrary,
  updateVirtualLibrary,
  type LibraryResponse,
  type VirtualLibraryResponse,
} from '@/api/libraries';
import { listGenres, type GenreResponse } from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { cancelJob } from '@/api/system';
import { deleteTag, listTags, type TagResponse } from '@/api/tags';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { isScanJobKind, useJobsStore, type TrackedJob } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';

const shell = useShellStore();
const jobsStore = useJobsStore();
const auth = useAuthStore();
const canManage = computed(() => auth.hasPermission('library.manage'));
const canDelete = computed(() => auth.hasPermission('library.delete'));

const LIBRARY_TAB_IDS = ['libraries', 'virtual', 'tags'] as const;
const activeTab = useSettingsTab<'libraries' | 'virtual' | 'tags'>(
  () => LIBRARY_TAB_IDS,
  'libraries',
);
const loading = ref(true);
const error = ref('');
const feedback = ref('');
const cancellingJobId = ref<string | null>(null);
const cancelScanTarget = ref<TrackedJob | null>(null);
const cancelScanError = ref<string | null>(null);
const scanningAll = ref(false);
const settingDefaultId = ref<string | null>(null);

const libraries = ref<LibraryResponse[]>([]);
const virtualLibraries = ref<VirtualLibraryResponse[]>([]);
const profiles = ref<QualityProfileResponse[]>([]);
const tags = ref<TagResponse[]>([]);
const genres = ref<GenreResponse[]>([]);

const libModalOpen = ref(false);
const libEditing = ref<LibraryResponse | null>(null);

const vlibModalOpen = ref(false);
const vlibEditing = ref<VirtualLibraryResponse | null>(null);
const togglingVlibId = ref<string | null>(null);

const deleteTarget = ref<{
  kind: 'library' | 'vlib' | 'tag';
  id: string;
  label: string;
  rootFolderCount?: number;
} | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

const deleteModalTitle = computed(() => {
  if (!deleteTarget.value) return 'Confirm Deletion';
  if (deleteTarget.value.kind === 'library') return 'Delete Library';
  if (deleteTarget.value.kind === 'tag') return 'Delete Tag';
  return 'Delete Virtual Library';
});

const deleteModalMessage = computed(() => {
  const target = deleteTarget.value;
  if (!target) return null;
  if (target.kind === 'library') {
    const roots = target.rootFolderCount ?? 0;
    const rootsNote =
      roots > 0 ? ` and its ${roots} configured root folder${roots === 1 ? '' : 's'}` : '';
    return `Delete library '${target.label}'? This removes the library${rootsNote} along with all tracked titles, version targets, and metadata links from Marquee. Media files on disk are not deleted.`;
  }
  if (target.kind === 'tag') {
    return `Delete tag '${target.label}'? It will be unassigned from any matching titles and rules.`;
  }
  return `Delete virtual library '${target.label}'? Underlying libraries and media items will not be affected.`;
});

function requestDelete(target: {
  kind: 'library' | 'vlib' | 'tag';
  id: string;
  label: string;
  rootFolderCount?: number;
}): void {
  if (!canDelete.value) return;
  deleteError.value = null;
  deleteTarget.value = target;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

const tabs = computed(() => [
  { id: 'libraries', label: 'Libraries & Roots', count: libraries.value.length },
  { id: 'virtual', label: 'Virtual Libraries', count: virtualLibraries.value.length },
  { id: 'tags', label: 'Tags', count: tags.value.length },
]);

async function loadAll(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [libs, vlibs, profs, tgs, gnrs] = await Promise.all([
      listLibraries(),
      listVirtualLibraries(),
      listQualityProfiles(),
      listTags(),
      listGenres().catch(() => [] as GenreResponse[]),
    ]);
    libraries.value = libs;
    virtualLibraries.value = vlibs;
    profiles.value = profs;
    tags.value = tgs;
    genres.value = gnrs;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to load libraries.';
  } finally {
    loading.value = false;
  }
}

function openCreateLibrary(): void {
  if (!canManage.value) return;
  libEditing.value = null;
  libModalOpen.value = true;
}

function openEditLibrary(lib: LibraryResponse): void {
  if (!canManage.value) return;
  libEditing.value = lib;
  libModalOpen.value = true;
}

async function onLibrarySaved(): Promise<void> {
  await Promise.all([loadAll(), shell.refreshLibraries()]);
  if (libEditing.value) {
    const refreshed = libraries.value.find((l) => String(l.id) === String(libEditing.value?.id));
    if (refreshed) libEditing.value = refreshed;
  }
}

async function handleSetDefault(lib: LibraryResponse): Promise<void> {
  if (!canManage.value || !lib.enabled || lib.is_default) return;
  settingDefaultId.value = String(lib.id);
  error.value = '';
  try {
    await updateLibrary(String(lib.id), { is_default: true });
    feedback.value = `Set "${lib.name}" as the default ${lib.media_type} library.`;
    await Promise.all([loadAll(), shell.refreshLibraries()]);
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to set default library.';
  } finally {
    settingDefaultId.value = null;
  }
}

async function handleScan(lib: LibraryResponse): Promise<void> {
  if (!canManage.value) return;
  error.value = '';
  try {
    const res = await scanLibrary(String(lib.id));
    jobsStore.track(String(res.job_id), 'library_scan', String(lib.id));
    feedback.value = `Queued scan for "${lib.name}" (job #${res.job_id}).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to queue scan.';
  }
}

async function handleScanAll(): Promise<void> {
  if (!canManage.value) return;
  scanningAll.value = true;
  error.value = '';
  try {
    const res = await scanAllLibraries();
    jobsStore.track(String(res.job_id), 'library_scan_all', null);
    feedback.value = `Queued scan for all enabled libraries (job #${res.job_id}).`;
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to queue scan.';
  } finally {
    scanningAll.value = false;
  }
}

function requestCancelScan(job: TrackedJob): void {
  if (!canManage.value) return;
  cancelScanError.value = null;
  cancelScanTarget.value = job;
}

function closeCancelScanModal(): void {
  if (cancellingJobId.value) return;
  cancelScanTarget.value = null;
  cancelScanError.value = null;
}

async function confirmCancelScan(): Promise<void> {
  if (!canManage.value || !cancelScanTarget.value || cancellingJobId.value) return;
  const jobId = cancelScanTarget.value.jobId;
  cancellingJobId.value = jobId;
  cancelScanError.value = null;
  try {
    await cancelJob(jobId);
    cancelScanTarget.value = null;
  } catch (err) {
    cancelScanError.value = err instanceof ApiClientError ? err.message : 'Failed to cancel scan.';
  } finally {
    cancellingJobId.value = null;
  }
}

function scanJobLabel(job: TrackedJob): string {
  if (job.message) return job.message;
  if (job.libraryId) {
    const lib = libraries.value.find((l) => String(l.id) === String(job.libraryId));
    if (lib) return `Scanning "${lib.name}"…`;
  }
  return job.kind === 'library_scan_all' ? 'Scanning all libraries…' : 'Scanning library…';
}

function scanJobPercent(job: TrackedJob): number {
  if (!job.total || job.total <= 0) return 0;
  return Math.min(100, Math.max(0, Math.round((job.current / job.total) * 100)));
}

useSseEvent('job.completed', (ev) => {
  if (isScanJobKind(ev.kind)) {
    feedback.value = `Library scan finished (job #${ev.job_id}).`;
    void loadAll();
  }
});

useSseEvent('job.failed', (ev) => {
  if (isScanJobKind(ev.kind)) {
    error.value = ev.error || `Library scan failed (job #${ev.job_id}).`;
  }
});

function openCreateVlib(): void {
  if (!canManage.value) return;
  vlibEditing.value = null;
  vlibModalOpen.value = true;
}

function openEditVlib(v: VirtualLibraryResponse): void {
  if (!canManage.value) return;
  vlibEditing.value = v;
  vlibModalOpen.value = true;
}

async function onVlibSaved(name: string): Promise<void> {
  vlibModalOpen.value = false;
  feedback.value = `Saved virtual library "${name}".`;
  await Promise.all([loadAll(), shell.refreshLibraries()]);
}

async function toggleVlibEnabled(v: VirtualLibraryResponse): Promise<void> {
  if (!canManage.value) return;
  togglingVlibId.value = String(v.id);
  error.value = '';
  try {
    await updateVirtualLibrary(String(v.id), {
      name: v.name,
      media_type: v.media_type,
      enabled: !v.enabled,
      rules: v.rules,
    });
    await Promise.all([loadAll(), shell.refreshLibraries()]);
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to toggle virtual library.';
  } finally {
    togglingVlibId.value = null;
  }
}

async function onTagCreated(): Promise<void> {
  feedback.value = 'Tag created.';
  await loadAll();
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value || !canDelete.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    const { kind, id, label } = deleteTarget.value;
    if (kind === 'library') await deleteLibrary(id);
    else if (kind === 'vlib') await deleteVirtualLibrary(id);
    else if (kind === 'tag') {
      await deleteTag(id);
      feedback.value = `Deleted tag "${label}".`;
    }
    closeDeleteModal();
    await Promise.all([loadAll(), ...(kind !== 'tag' ? [shell.refreshLibraries()] : [])]);
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Delete failed.';
  } finally {
    deleting.value = false;
  }
}

onMounted(() => {
  jobsStore.wire();
  void jobsStore.hydrateRunning();
  void loadAll();
});
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Manage physical media libraries, root storage folders, smart virtual libraries, and cross-cutting tags.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Libraries sections" />

    <p v-if="feedback" class="alert alert-ok font-mono text-xs" role="status">{{ feedback }}</p>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <!-- Live Active Scan Progress Banner -->
    <div
      v-if="jobsStore.activeScans.length > 0"
      class="space-y-2.5 border border-accent/40 bg-card rounded-ui px-4 py-3"
      role="status"
      aria-live="polite"
    >
      <div
        v-for="job in jobsStore.activeScans"
        :key="job.jobId"
        class="space-y-1.5"
      >
        <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
          <div class="flex items-center gap-2 min-w-0 flex-1 font-medium text-fg">
            <Loader2 class="h-3.5 w-3.5 animate-spin text-accent shrink-0" />
            <span class="truncate">{{ scanJobLabel(job) }}</span>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <span class="font-mono tabular-nums text-muted">
              <template v-if="job.total > 0">
                {{ job.current }} / {{ job.total }} ({{ scanJobPercent(job) }}%)
              </template>
              <template v-else>
                Starting…
              </template>
            </span>
            <button
              v-if="canManage"
              type="button"
              class="btn btn-sm"
              :disabled="cancellingJobId === job.jobId"
              title="Cancel scan"
              @click="requestCancelScan(job)"
            >
              <X class="h-3 w-3" />
              <span>Cancel</span>
            </button>
          </div>
        </div>
        <div class="h-1.5 w-full bg-obi rounded-full overflow-hidden">
          <div
            class="h-full bg-accent transition-all duration-300"
            :class="{ 'animate-pulse w-1/3': job.total <= 0 }"
            :style="job.total > 0 ? { width: `${scanJobPercent(job)}%` } : undefined"
          />
        </div>
      </div>
    </div>

    <LibrariesListTab
      v-if="activeTab === 'libraries'"
      :libraries="libraries"
      :profiles="profiles"
      :loading="loading"
      :scanning-all="scanningAll"
      :setting-default-id="settingDefaultId"
      :can-manage="canManage"
      :can-delete="canDelete"
      @scan-all="handleScanAll"
      @create="openCreateLibrary"
      @scan="handleScan"
      @set-default="handleSetDefault"
      @edit="openEditLibrary"
      @delete="
        (lib) =>
          requestDelete({
            kind: 'library',
            id: String(lib.id),
            label: lib.name,
            rootFolderCount: lib.root_folders.length,
          })
      "
    />

    <VirtualLibrariesTab
      v-else-if="activeTab === 'virtual'"
      :virtual-libraries="virtualLibraries"
      :libraries="libraries"
      :profiles="profiles"
      :tags="tags"
      :genres="genres"
      :toggling-vlib-id="togglingVlibId"
      :can-manage="canManage"
      :can-delete="canDelete"
      @create="openCreateVlib"
      @edit="openEditVlib"
      @toggle="toggleVlibEnabled"
      @delete="(v) => requestDelete({ kind: 'vlib', id: String(v.id), label: v.name })"
    />

    <div v-else class="space-y-4">
      <div v-if="loading && tags.length === 0" class="py-12 text-center text-xs font-mono text-muted">
        Loading tags…
      </div>
      <TagsTab
        v-else
        :tags="tags"
        :can-manage="canManage"
        :can-delete="canDelete"
        @created="onTagCreated"
        @delete="(tag) => requestDelete({ kind: 'tag', id: String(tag.id), label: tag.name })"
        @error="(msg) => (error = msg)"
      />
      <div
        v-if="!loading && tags.length === 0"
        class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
      >
        No tags created yet. Add a tag above to organize titles, routing rules, indexers, and delay profiles.
      </div>
    </div>

    <LibraryFormModal
      :open="libModalOpen"
      :editing="libEditing"
      :profiles="profiles"
      @close="libModalOpen = false"
      @saved="onLibrarySaved"
      @profiles-updated="loadAll"
    />

    <VirtualLibraryFormModal
      :open="vlibModalOpen"
      :editing="vlibEditing"
      :libraries="libraries"
      :profiles="profiles"
      :tags="tags"
      :genres="genres"
      :can-manage="canManage"
      @close="vlibModalOpen = false"
      @saved="onVlibSaved"
    />

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      :title="deleteModalTitle"
      :message="deleteModalMessage"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />

    <ConfirmModal
      :open="Boolean(cancelScanTarget)"
      title="Cancel Library Scan"
      :message="
        cancelScanTarget
          ? `Cancel '${scanJobLabel(cancelScanTarget)}'? Items already discovered will remain in your catalog, and unscanned folders will wait until the next scan.`
          : null
      "
      confirm-label="Cancel Scan"
      danger
      :busy="Boolean(cancelScanTarget && cancellingJobId === cancelScanTarget.jobId)"
      :error="cancelScanError"
      @close="closeCancelScanModal"
      @confirm="confirmCancelScan"
    />
  </div>
</template>

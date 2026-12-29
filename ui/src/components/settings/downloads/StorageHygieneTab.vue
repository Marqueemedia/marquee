<script setup lang="ts">
/**
 * Storage Hygiene tab for `DownloadsSettingsView` (`/settings/downloads?tab=storage`).
 *
 * Manages Admin-opted-in `/downloads` orphan scan roots, minimum orphan age & health-alert
 * thresholds, on-demand fail-closed orphan scanning (`202 Accepted` DiskIo job), Unix `nlink`
 * reclaimable-vs-hardlink reporting, and manual 1-click orphan deletion (`ConfirmModal`).
 * Viewing/scanning requires `queue.manage` + `system.settings`; editing roots requires an
 * interactive Admin session; deleting requires interactive `queue.manage` + `library.delete`.
 */
import { computed, onMounted, ref } from 'vue';
import {
  AlertTriangle,
  File,
  Folder,
  FolderSearch,
  HardDrive,
  Link2,
  Loader2,
  Plus,
  RefreshCw,
  Save,
  Trash2,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import FolderBrowser from '@/components/common/FolderBrowser.vue';
import {
  deleteOrphanDownloads,
  getOrphanDownloadsReport,
  triggerOrphanDownloadsScan,
  updateOrphanHygieneConfig,
  type OrphanReportSnapshotResponse,
} from '@/api/acquisition';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import { toFiniteInt } from '@/lib/formUtils';
import { useAuthStore } from '@/stores/auth';

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
  'config-updated': [];
}>();

const auth = useAuthStore();
const isAdmin = computed(() => Boolean(auth.principal?.roles?.includes('Admin')));
const canDeleteOrphans = computed(() => auth.hasPermission('library.delete'));

const loading = ref(true);
const snapshot = ref<OrphanReportSnapshotResponse | null>(null);
const scanRoots = ref<string[]>([]);
const customRootInput = ref('');
const showRootBrowser = ref(false);
const minAgeHours = ref(48);
const healthThresholdGb = ref(50);

const savingConfig = ref(false);
const scanning = ref(false);
const activeScanJobId = ref<string | null>(null);

const selectedPaths = ref<string[]>([]);
const confirmDeleteOpen = ref(false);
const deleting = ref(false);
const deleteModalError = ref<string | null>(null);

const report = computed(() => snapshot.value?.report ?? null);
const entries = computed(() => report.value?.entries ?? []);
const allSelected = computed(
  () => entries.value.length > 0 && selectedPaths.value.length === entries.value.length,
);

const selectedReclaimableBytes = computed(() => {
  const chosen = new Set(selectedPaths.value);
  return entries.value
    .filter((e) => chosen.has(e.path))
    .reduce((sum, e) => sum + e.reclaimable_bytes, 0);
});

const selectedUnlinkedBytes = computed(() => {
  const chosen = new Set(selectedPaths.value);
  return entries.value
    .filter((e) => chosen.has(e.path))
    .reduce((sum, e) => sum + e.size_bytes, 0);
});

function applySnapshot(data: OrphanReportSnapshotResponse): void {
  snapshot.value = data;
  scanRoots.value = [...data.orphan_scan_roots];
  minAgeHours.value = data.min_orphan_age_hours;
  healthThresholdGb.value = data.orphan_health_threshold_gb;
  const livePaths = new Set((data.report?.entries ?? []).map((e) => e.path));
  selectedPaths.value = selectedPaths.value.filter((p) => livePaths.has(p));
}

async function loadSnapshot(): Promise<void> {
  loading.value = true;
  try {
    const data = await getOrphanDownloadsReport();
    applySnapshot(data);
  } catch (err) {
    emit(
      'error',
      err instanceof ApiClientError ? err.message : 'Failed to load orphan downloads report.',
    );
  } finally {
    loading.value = false;
  }
}

function toggleCandidateRoot(path: string): void {
  const idx = scanRoots.value.indexOf(path);
  if (idx >= 0) {
    scanRoots.value.splice(idx, 1);
  } else {
    scanRoots.value.push(path);
  }
}

function addCustomRoot(): void {
  const clean = customRootInput.value.trim();
  if (!clean) return;
  if (!scanRoots.value.includes(clean)) {
    scanRoots.value.push(clean);
  }
  customRootInput.value = '';
}

function removeRoot(path: string): void {
  scanRoots.value = scanRoots.value.filter((p) => p !== path);
}

async function saveConfig(): Promise<void> {
  savingConfig.value = true;
  try {
    const updated = await updateOrphanHygieneConfig({
      orphan_scan_roots: scanRoots.value,
      min_orphan_age_hours: toFiniteInt(minAgeHours.value, 48, { min: 6, max: 720 }),
      orphan_health_threshold_gb: toFiniteInt(healthThresholdGb.value, 50, {
        min: 0,
        max: 100000,
      }),
    });
    applySnapshot(updated);
    emit('config-updated');
    emit('feedback', 'Storage hygiene scan roots and thresholds saved.');
  } catch (err) {
    emit(
      'error',
      err instanceof ApiClientError ? err.message : 'Failed to save orphan hygiene settings.',
    );
  } finally {
    savingConfig.value = false;
  }
}

async function runScan(): Promise<void> {
  scanning.value = true;
  try {
    const accepted = await triggerOrphanDownloadsScan();
    activeScanJobId.value = String(accepted.job_id);
    emit('feedback', 'Orphan downloads scan started in background.');
  } catch (err) {
    scanning.value = false;
    emit(
      'error',
      err instanceof ApiClientError ? err.message : 'Failed to start orphan downloads scan.',
    );
  }
}

function toggleSelectAll(): void {
  if (allSelected.value) {
    selectedPaths.value = [];
  } else {
    selectedPaths.value = entries.value.map((e) => e.path);
  }
}

function toggleRow(path: string): void {
  const idx = selectedPaths.value.indexOf(path);
  if (idx >= 0) {
    selectedPaths.value.splice(idx, 1);
  } else {
    selectedPaths.value.push(path);
  }
}

function openDeleteConfirm(): void {
  if (selectedPaths.value.length === 0) return;
  deleteModalError.value = null;
  confirmDeleteOpen.value = true;
}

async function executeDelete(): Promise<void> {
  if (selectedPaths.value.length === 0) return;
  deleting.value = true;
  deleteModalError.value = null;
  try {
    const res = await deleteOrphanDownloads([...selectedPaths.value]);
    confirmDeleteOpen.value = false;
    selectedPaths.value = [];
    await loadSnapshot();
    if (res.failed.length > 0) {
      emit(
        'error',
        `Deleted ${res.deleted_paths.length} item(s) (freed ${formatBytes(res.freed_bytes)}), but ${res.failed.length} failed: ${res.failed[0]?.reason ?? 'unknown error'}`,
      );
    } else {
      emit(
        'feedback',
        `Deleted ${res.deleted_paths.length} orphan(s) — freed ${formatBytes(res.freed_bytes)} on disk (${formatBytes(res.unlinked_bytes)} unlinked).`,
      );
    }
  } catch (err) {
    deleteModalError.value =
      err instanceof ApiClientError ? err.message : 'Failed to delete selected orphan entries.';
  } finally {
    deleting.value = false;
  }
}

function formatAge(hours: number): string {
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  const rem = hours % 24;
  return rem > 0 ? `${days}d ${rem}h` : `${days}d`;
}

useSseEvent('job.completed', (ev) => {
  if (
    ev.kind === 'orphan_downloads_audit' ||
    (activeScanJobId.value && String(ev.job_id) === activeScanJobId.value)
  ) {
    scanning.value = false;
    activeScanJobId.value = null;
    void loadSnapshot();
  }
});

useSseEvent('job.failed', (ev) => {
  if (
    ev.kind === 'orphan_downloads_audit' ||
    (activeScanJobId.value && String(ev.job_id) === activeScanJobId.value)
  ) {
    scanning.value = false;
    activeScanJobId.value = null;
    emit('error', ev.error || 'Orphan downloads scan failed.');
  }
});

useSseEvent('system.resync', () => {
  if (!scanning.value) return;
  const prevScannedAt = snapshot.value?.report?.scanned_at ?? null;
  void loadSnapshot().then(() => {
    const nextScannedAt = snapshot.value?.report?.scanned_at ?? null;
    if (nextScannedAt && nextScannedAt !== prevScannedAt) {
      scanning.value = false;
      activeScanJobId.value = null;
    }
  });
});

onMounted(() => {
  void loadSnapshot();
});
</script>

<template>
  <div class="space-y-4">
    <div v-if="loading" class="border border-border bg-card rounded-ui py-10 text-center text-xs font-mono text-muted">
      Loading storage hygiene status…
    </div>

    <template v-else-if="snapshot">
      <!-- Config card (Admin session required to modify roots) -->
      <form class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="saveConfig">
        <header class="border-b border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2">
          <span class="micro-label">ORPHAN /DOWNLOADS SCAN ROOTS &amp; SAFETY THRESHOLDS</span>
          <span class="text-[11px] font-mono text-muted">Manual deletion only · Fail-closed client gate</span>
        </header>

        <div class="p-4 space-y-4">
          <p class="text-xs text-muted">
            Opt in specific download directories to audit against live download client queues and active tracked downloads.
            Scans abort fail-closed if any enabled client is unreachable, never follow symlinks, and unconditionally reject library root folders, recycle bins, and Marquee's data directory.
          </p>
          <p v-if="!isAdmin" class="text-xs text-warn flex items-center gap-1.5">
            <AlertTriangle class="h-3.5 w-3.5 shrink-0" />
            <span>Read-only: modifying orphan scan roots and safety thresholds requires an interactive Admin session.</span>
          </p>

          <!-- Candidate roots discovered from mappings & seed relocate paths -->
          <div v-if="snapshot.candidates.length > 0" class="space-y-1.5">
            <div class="micro-label">DISCOVERED DOWNLOAD ROOT CANDIDATES</div>
            <div class="divide-y divide-border border border-border rounded-ui bg-bg/40">
              <div
                v-for="cand in snapshot.candidates"
                :key="cand.path"
                class="px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs"
              >
                <label class="inline-flex items-center gap-2 min-w-0 cursor-pointer">
                  <input
                    type="checkbox"
                    class="accent-[var(--accent)] shrink-0"
                    :checked="scanRoots.includes(cand.path)"
                    :disabled="!isAdmin || (!cand.eligible && !scanRoots.includes(cand.path))"
                    @change="toggleCandidateRoot(cand.path)"
                  />
                  <span class="font-mono text-fg break-all">{{ cand.path }}</span>
                </label>
                <div class="flex items-center gap-2 text-[11px] font-mono">
                  <span class="text-muted">{{ cand.source }}</span>
                  <span
                    v-if="!cand.eligible"
                    class="px-1.5 py-0.5 rounded border border-err/40 bg-err-soft text-err"
                    :title="cand.ineligible_reason ?? undefined"
                  >
                    Ineligible
                  </span>
                </div>
              </div>
            </div>
          </div>

          <!-- Custom opt-in root input + FolderBrowser -->
          <div class="space-y-2">
            <div class="micro-label">ADD DOWNLOAD ROOT</div>
            <div class="flex flex-col sm:flex-row gap-2">
              <input
                v-model="customRootInput"
                type="text"
                aria-label="Download scan root path"
                class="field flex-1 font-mono text-base sm:text-sm"
                placeholder="/data/torrents"
                :disabled="!isAdmin"
              />
              <div class="flex gap-2">
                <button
                  type="button"
                  class="btn btn-sm"
                  aria-label="Browse download root"
                  :disabled="!isAdmin"
                  @click="showRootBrowser = !showRootBrowser"
                >
                  <FolderSearch class="h-3.5 w-3.5" />
                  <span>Browse</span>
                </button>
                <button type="button" class="btn btn-sm" :disabled="!isAdmin" @click="addCustomRoot">
                  <Plus class="h-3.5 w-3.5" />
                  <span>Add</span>
                </button>
              </div>
            </div>
            <FolderBrowser
              v-if="showRootBrowser"
              :initial-path="customRootInput || '/'"
              @select="(p) => { customRootInput = p; showRootBrowser = false; }"
              @cancel="showRootBrowser = false"
            />
            <div v-if="scanRoots.length > 0" class="flex flex-wrap gap-1.5 pt-1">
              <span
                v-for="root in scanRoots"
                :key="root"
                class="inline-flex items-center gap-1.5 px-2 py-1 rounded-ui border border-border bg-chip font-mono text-xs text-fg"
              >
                <span class="break-all">{{ root }}</span>
                <button
                  v-if="isAdmin"
                  type="button"
                  class="text-muted hover:text-err"
                  :aria-label="`Remove scan root ${root}`"
                  @click="removeRoot(root)"
                >
                  ×
                </button>
              </span>
            </div>
          </div>

          <!-- Threshold inputs -->
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3 pt-2 border-t border-border">
            <label class="block space-y-1">
              <span class="micro-label">Minimum Orphan Age (hours, 6–720)</span>
              <input
                v-model.number="minAgeHours"
                type="number"
                min="6"
                max="720"
                class="field font-mono text-base sm:text-sm"
                :disabled="!isAdmin"
              />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Health Alert Threshold (GB, 0 = off)</span>
              <input
                v-model.number="healthThresholdGb"
                type="number"
                min="0"
                max="100000"
                class="field font-mono text-base sm:text-sm"
                :disabled="!isAdmin"
              />
            </label>
          </div>
        </div>

        <footer class="border-t border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="scanning || snapshot.orphan_scan_roots.length === 0"
            @click="runScan"
          >
            <Loader2 v-if="scanning" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span>{{ scanning ? 'Scanning…' : 'Scan for Orphaned Downloads' }}</span>
          </button>
          <button type="submit" class="btn btn-primary btn-sm" :disabled="savingConfig || !isAdmin">
            <Loader2 v-if="savingConfig" class="h-3.5 w-3.5 animate-spin" />
            <Save v-else class="h-3.5 w-3.5" />
            <span>Save Hygiene Settings</span>
          </button>
        </footer>
      </form>

      <!-- Orphan report card -->
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="border-b border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <HardDrive class="h-4 w-4 text-accent" />
            <span class="micro-label">ORPHAN REPORT</span>
            <span v-if="report" class="text-[11px] font-mono text-muted">
              · {{ report.entries.length }} item(s) · {{ formatBytes(report.total_reclaimable_bytes) }} reclaimable
            </span>
          </div>
          <div class="flex items-center gap-2">
            <button
              v-if="entries.length > 0 && canDeleteOrphans"
              type="button"
              class="btn btn-sm text-err border-err/40"
              :disabled="selectedPaths.length === 0 || snapshot.read_only_mode"
              @click="openDeleteConfirm"
            >
              <Trash2 class="h-3.5 w-3.5" />
              <span>Delete Selected ({{ selectedPaths.length }})</span>
            </button>
          </div>
        </header>

        <div
          v-if="snapshot.read_only_mode"
          class="px-4 py-2 bg-warn-soft border-b border-warn/30 text-xs text-warn flex items-center gap-2"
        >
          <AlertTriangle class="h-3.5 w-3.5 shrink-0" />
          <span>Read-Only Safe Mode is active — deletion is disabled.</span>
        </div>

        <div v-if="!report" class="py-10 px-4 text-center text-xs font-mono text-muted">
          No orphan scan has run yet. Save at least one download scan root and click "Scan for Orphaned Downloads".
        </div>

        <div v-else-if="entries.length === 0" class="py-10 px-4 text-center text-xs font-mono text-muted">
          No orphaned downloads found across {{ report.scan_roots.length }} root(s) ({{ report.clients_checked }} client(s) verified healthy).
        </div>

        <div v-else class="divide-y divide-border">
          <div v-if="canDeleteOrphans" class="px-4 py-2 bg-bg/40 flex flex-wrap items-center justify-between gap-2 text-xs">
            <label class="inline-flex items-center gap-2 cursor-pointer font-mono">
              <input
                type="checkbox"
                class="accent-[var(--accent)]"
                :checked="allSelected"
                @change="toggleSelectAll"
              />
              <span>Select all ({{ entries.length }})</span>
            </label>
            <div class="font-mono text-[11px] text-muted">
              Selected: {{ formatBytes(selectedReclaimableBytes) }} disk freed ({{ formatBytes(selectedUnlinkedBytes) }} total)
            </div>
          </div>

          <div
            v-for="entry in entries"
            :key="entry.path"
            class="px-4 py-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-xs min-w-0"
          >
            <label class="flex items-start gap-2.5 min-w-0 flex-1" :class="canDeleteOrphans ? 'cursor-pointer' : ''">
              <input
                v-if="canDeleteOrphans"
                type="checkbox"
                class="accent-[var(--accent)] mt-0.5 shrink-0"
                :checked="selectedPaths.includes(entry.path)"
                @change="toggleRow(entry.path)"
              />
              <component
                :is="entry.kind === 'directory' ? Folder : File"
                class="h-4 w-4 text-muted shrink-0 mt-0.5"
              />
              <div class="min-w-0 space-y-0.5">
                <div class="font-mono text-fg font-semibold break-all">{{ entry.name }}</div>
                <div class="font-mono text-[11px] text-muted break-all">{{ entry.path }}</div>
              </div>
            </label>

            <div class="flex flex-wrap items-center gap-2 pl-6 sm:pl-0 shrink-0 font-mono text-[11px]">
              <span class="px-1.5 py-0.5 rounded border border-border bg-chip text-muted">
                {{ formatAge(entry.age_hours) }} old
              </span>
              <span
                v-if="entry.is_hardlinked"
                class="inline-flex items-center gap-1 px-1.5 py-0.5 rounded border border-info/40 bg-info-soft text-info"
                title="All files are hardlinked (nlink > 1); deleting removes /downloads clutter while freeing 0 net disk bytes"
              >
                <Link2 class="h-3 w-3" />
                <span>Hardlinked (0 B freed)</span>
              </span>
              <span
                v-else
                class="px-1.5 py-0.5 rounded border border-warn/40 bg-warn-soft text-warn"
              >
                Reclaims {{ formatBytes(entry.reclaimable_bytes) }}
              </span>
              <span
                v-if="!entry.is_hardlinked && entry.hardlinked_file_count > 0"
                class="inline-flex items-center gap-1 px-1.5 py-0.5 rounded border border-info/40 bg-info-soft text-info"
                title="Some files inside this directory are hardlinked externally and free 0 net bytes"
              >
                <Link2 class="h-3 w-3" />
                <span>{{ entry.hardlinked_file_count }} hardlinked</span>
              </span>
              <span class="text-muted">{{ formatBytes(entry.size_bytes) }}</span>
            </div>
          </div>
        </div>
      </section>
    </template>

    <ConfirmModal
      :open="confirmDeleteOpen"
      title="Delete Selected Orphaned Downloads"
      :message="`Permanently delete ${selectedPaths.length} selected entry(ies) from /downloads? This will reclaim ${formatBytes(selectedReclaimableBytes)} on disk (${formatBytes(selectedUnlinkedBytes)} total unlinked). Live download client queues will be re-verified immediately before deletion.`"
      confirm-label="Delete Selected"
      :danger="true"
      :busy="deleting"
      :error="deleteModalError"
      @confirm="executeDelete"
      @close="confirmDeleteOpen = false"
    />
  </div>
</template>

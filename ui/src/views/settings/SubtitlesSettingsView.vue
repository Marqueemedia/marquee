<script setup lang="ts">
/**
 * Native Subtitles & Timing Sync settings view (`/settings/subtitles`).
 *
 * Tabs:
 * - Providers: community REST provider CRUD, capability pills, Jimaku `ja`-only badge, quota/backoff notices.
 * - Profiles: language profile CRUD with forced, HI, audio-mismatch, and upgrade-window flags.
 * - Libraries & Jobs: per-library default subtitle profile overrides + Backfill & Backlog Sweep triggers.
 * - History & Blocklist: recent subtitle actions and unblock controls.
 * RBAC: requires `system.settings`; provider mutations/test require an interactive session.
 */
import { computed, onMounted, ref } from 'vue';
import {
  AlertTriangle,
  Loader2,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  ShieldAlert,
  Trash2,
} from 'lucide-vue-next';
import { useI18n } from 'vue-i18n';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import SubtitleProfileModal from '@/components/settings/SubtitleProfileModal.vue';
import SubtitleProviderModal from '@/components/settings/SubtitleProviderModal.vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import {
  SUBTITLE_PROVIDER_LABELS,
  createSubtitleProfile,
  createSubtitleProvider,
  deleteSubtitleProfile,
  deleteSubtitleProvider,
  listSubtitleAssignments,
  listSubtitleBlocklist,
  listSubtitleHistory,
  listSubtitleProfiles,
  listSubtitleProviders,
  removeSubtitleBlocklist,
  runSubtitleBacklogSweep,
  runSubtitleInventoryBackfill,
  setLibrarySubtitleAssignment,
  updateSubtitleProfile,
  updateSubtitleProvider,
  type SaveSubtitleProfileBody,
  type SaveSubtitleProviderBody,
  type SubtitleAssignmentResponse,
  type SubtitleBlocklistResponse,
  type SubtitleHistoryResponse,
  type SubtitleProfileResponse,
  type SubtitleProviderResponse,
} from '@/api/subtitles';
import { errorMessage } from '@/lib/api';
import { formatDate } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useToastStore } from '@/stores/toasts';

const { t } = useI18n();
const auth = useAuthStore();
const jobsStore = useJobsStore();
const toasts = useToastStore();

const activeTab = ref<'providers' | 'profiles' | 'libraries' | 'history'>('providers');
const loading = ref(false);
const providers = ref<SubtitleProviderResponse[]>([]);
const profiles = ref<SubtitleProfileResponse[]>([]);
const libraries = ref<LibraryResponse[]>([]);
const assignments = ref<SubtitleAssignmentResponse[]>([]);
const history = ref<SubtitleHistoryResponse[]>([]);
const blocklist = ref<SubtitleBlocklistResponse[]>([]);

const providerModalOpen = ref(false);
const editingProvider = ref<SubtitleProviderResponse | null>(null);
const savingProvider = ref(false);
const confirmDeleteProv = ref<SubtitleProviderResponse | null>(null);
const deletingProvider = ref(false);
const deleteProviderError = ref('');

const profileModalOpen = ref(false);
const editingProfile = ref<SubtitleProfileResponse | null>(null);
const savingProfile = ref(false);
const confirmDeleteProf = ref<SubtitleProfileResponse | null>(null);
const deletingProfile = ref(false);
const deleteProfileError = ref('');

const runningJob = ref<'sweep' | 'backfill' | null>(null);
const canEdit = computed(() => auth.hasPermission('system.settings') && auth.canWrite);
const canManageBlocklist = computed(() => auth.hasPermission('library.manage') && auth.canWrite);

async function loadAll(): Promise<void> {
  loading.value = true;
  try {
    const [prov, prof, libs, assigns, hist, bl] = await Promise.all([
      listSubtitleProviders(),
      listSubtitleProfiles(),
      listLibraries(),
      listSubtitleAssignments(),
      listSubtitleHistory({ limit: 100 }),
      listSubtitleBlocklist({ limit: 100 }),
    ]);
    providers.value = prov;
    profiles.value = prof;
    libraries.value = libs;
    assignments.value = assigns;
    history.value = hist;
    blocklist.value = bl;
  } catch (err) {
    toasts.error('Load failed', errorMessage(err, 'Could not load subtitle settings.'));
  } finally {
    loading.value = false;
  }
}

onMounted(() => void loadAll());

function isQuotaExhausted(p: SubtitleProviderResponse): boolean {
  if (p.quota_remaining !== 0) return false;
  if (!p.quota_reset_at) return true;
  return new Date(p.quota_reset_at).getTime() > Date.now();
}

function isInBackoff(p: SubtitleProviderResponse): boolean {
  return Boolean(p.backoff_until && new Date(p.backoff_until).getTime() > Date.now());
}

function libraryAssignmentValue(libId: string | number): string {
  const hit = assignments.value.find(
    (a) => a.scope === 'library' && String(a.library_id) === String(libId),
  );
  if (!hit) return '__inherit__';
  if (hit.disabled) return '__disabled__';
  return hit.subtitle_profile_id != null ? String(hit.subtitle_profile_id) : '__inherit__';
}

async function onLibraryAssignChange(
  libId: string | number,
  val: string,
  el?: HTMLSelectElement | null,
): Promise<void> {
  try {
    if (val === '__inherit__') {
      await setLibrarySubtitleAssignment(String(libId), { clear: true, disabled: false });
    } else if (val === '__disabled__') {
      await setLibrarySubtitleAssignment(String(libId), { disabled: true, clear: false });
    } else {
      await setLibrarySubtitleAssignment(String(libId), {
        subtitle_profile_id: Number(val),
        disabled: false,
        clear: false,
      });
    }
    toasts.success('Saved', 'Library default subtitle profile updated.');
    await loadAll();
  } catch (err) {
    if (el) el.value = libraryAssignmentValue(libId);
    toasts.error('Save failed', errorMessage(err, 'Could not update library subtitle default.'));
  }
}

async function handleSaveProvider(body: SaveSubtitleProviderBody): Promise<void> {
  savingProvider.value = true;
  try {
    if (editingProvider.value) {
      await updateSubtitleProvider(editingProvider.value.id, body);
      toasts.success('Updated', `Provider "${body.name}" saved.`);
    } else {
      await createSubtitleProvider(body);
      toasts.success('Added', `Provider "${body.name}" created.`);
    }
    providerModalOpen.value = false;
    editingProvider.value = null;
    await loadAll();
  } catch (err) {
    toasts.error('Save failed', errorMessage(err, 'Could not save subtitle provider.'));
  } finally {
    savingProvider.value = false;
  }
}

async function handleDeleteProvider(): Promise<void> {
  if (!confirmDeleteProv.value || deletingProvider.value) return;
  deletingProvider.value = true;
  deleteProviderError.value = '';
  try {
    await deleteSubtitleProvider(confirmDeleteProv.value.id);
    toasts.success('Deleted', 'Subtitle provider removed.');
    confirmDeleteProv.value = null;
    await loadAll();
  } catch (err) {
    deleteProviderError.value = errorMessage(err, 'Could not delete provider.');
  } finally {
    deletingProvider.value = false;
  }
}

async function handleSaveProfile(body: SaveSubtitleProfileBody): Promise<void> {
  savingProfile.value = true;
  try {
    if (editingProfile.value) {
      await updateSubtitleProfile(editingProfile.value.id, body);
      toasts.success('Updated', `Profile "${body.name}" saved.`);
    } else {
      await createSubtitleProfile(body);
      toasts.success('Created', `Profile "${body.name}" created.`);
    }
    profileModalOpen.value = false;
    editingProfile.value = null;
    await loadAll();
  } catch (err) {
    toasts.error('Save failed', errorMessage(err, 'Could not save subtitle profile.'));
  } finally {
    savingProfile.value = false;
  }
}

async function handleDeleteProfile(): Promise<void> {
  if (!confirmDeleteProf.value || deletingProfile.value) return;
  deletingProfile.value = true;
  deleteProfileError.value = '';
  try {
    await deleteSubtitleProfile(confirmDeleteProf.value.id);
    toasts.success('Deleted', 'Subtitle profile removed.');
    confirmDeleteProf.value = null;
    await loadAll();
  } catch (err) {
    deleteProfileError.value = errorMessage(err, 'Could not delete profile.');
  } finally {
    deletingProfile.value = false;
  }
}

async function handleSweep(): Promise<void> {
  runningJob.value = 'sweep';
  try {
    const res = await runSubtitleBacklogSweep();
    if (res.job_id) jobsStore.track(String(res.job_id), 'subtitle_backlog_sweep');
    toasts.success('Queued', 'Subtitle backlog sweep queued.');
  } catch (err) {
    toasts.error('Failed', errorMessage(err, 'Could not start backlog sweep.'));
  } finally {
    runningJob.value = null;
  }
}

async function handleBackfill(libraryId?: string): Promise<void> {
  runningJob.value = 'backfill';
  try {
    const res = await runSubtitleInventoryBackfill(libraryId ?? null);
    if (res.job_id) jobsStore.track(String(res.job_id), 'subtitle_inventory_backfill');
    toasts.success('Queued', 'Subtitle inventory backfill queued.');
  } catch (err) {
    toasts.error('Failed', errorMessage(err, 'Could not start inventory backfill.'));
  } finally {
    runningJob.value = null;
  }
}

async function handleUnblock(id: number): Promise<void> {
  try {
    await removeSubtitleBlocklist(id);
    toasts.success('Unblocked', 'Removed entry from subtitle blocklist.');
    await loadAll();
  } catch (err) {
    toasts.error('Failed', errorMessage(err, 'Could not remove blocklist entry.'));
  }
}
</script>

<template>
  <div class="space-y-5">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div>
        <h1 class="text-lg font-semibold text-fg">{{ t('subtitles.title') }}</h1>
        <p class="text-xs text-muted">{{ t('subtitles.subtitle') }}</p>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          aria-label="Refresh subtitle settings"
          class="inline-flex h-9 w-9 items-center justify-center rounded-ui border border-border bg-card text-fg hover:border-border-strong cursor-pointer"
          @click="loadAll"
        >
          <RefreshCw class="h-4 w-4" :class="{ 'animate-spin': loading }" />
        </button>
        <button
          v-if="canEdit && activeTab === 'providers'"
          type="button"
          class="inline-flex h-9 items-center gap-1.5 rounded-ui bg-accent px-3.5 text-xs font-semibold text-accent-fg cursor-pointer"
          @click="editingProvider = null; providerModalOpen = true"
        >
          <Plus class="h-3.5 w-3.5" />
          <span>{{ t('subtitles.addProvider') }}</span>
        </button>
        <button
          v-if="canEdit && activeTab === 'profiles'"
          type="button"
          class="inline-flex h-9 items-center gap-1.5 rounded-ui bg-accent px-3.5 text-xs font-semibold text-accent-fg cursor-pointer"
          @click="editingProfile = null; profileModalOpen = true"
        >
          <Plus class="h-3.5 w-3.5" />
          <span>{{ t('subtitles.addProfile') }}</span>
        </button>
      </div>
    </div>

    <div
      class="flex items-center gap-2 rounded-ui border border-border bg-obi/50 px-3 py-2 text-xs text-muted"
    >
      <ShieldAlert class="h-4 w-4 shrink-0 text-warn" />
      <span>{{ t('subtitles.sessionHint') }}</span>
    </div>

    <div role="tablist" aria-label="Subtitle settings sections" class="flex flex-wrap gap-1 border-b border-border pb-1">
      <button
        v-for="tab in (['providers', 'profiles', 'libraries', 'history'] as const)"
        :key="tab"
        role="tab"
        :aria-selected="activeTab === tab"
        type="button"
        class="rounded-ui px-3 py-1.5 text-xs font-medium cursor-pointer transition-colors"
        :class="
          activeTab === tab
            ? 'bg-accent text-accent-fg'
            : 'text-muted hover:bg-obi hover:text-fg'
        "
        @click="activeTab = tab"
      >
        {{ t(`subtitles.tabs.${tab}`) }}
      </button>
    </div>

    <!-- Providers -->
    <div v-if="activeTab === 'providers'" class="space-y-2.5">
      <div
        v-if="!loading && providers.length === 0"
        class="rounded-ui border border-border bg-card p-6 text-center text-xs text-muted"
      >
        {{ t('subtitles.emptyProviders') }}
      </div>
      <div
        v-for="prov in providers"
        :key="prov.id"
        data-subtitle-provider-row
        class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-card p-3.5"
      >
        <div class="space-y-1 min-w-0">
          <div class="flex flex-wrap items-center gap-2">
            <span class="font-medium text-sm text-fg">{{ prov.name }}</span>
            <span class="rounded-full bg-chip px-2 py-0.5 font-mono text-[10px] text-muted">
              {{ SUBTITLE_PROVIDER_LABELS[prov.provider_type] }}
            </span>
            <span
              v-if="prov.capabilities.restricted_languages.length > 0"
              data-subtitle-ja-badge
              class="rounded-full bg-info-soft px-2 py-0.5 font-mono text-[10px] font-semibold text-info"
            >
              {{ prov.capabilities.restricted_languages.join(', ') }} only
            </span>
            <span
              v-if="!prov.enabled"
              class="rounded-full bg-obi px-2 py-0.5 font-mono text-[10px] text-muted"
            >
              Disabled
            </span>
            <span
              v-if="isQuotaExhausted(prov)"
              data-subtitle-quota-warning
              class="inline-flex items-center gap-1 rounded-full bg-warn-soft px-2 py-0.5 font-mono text-[10px] font-semibold text-warn"
            >
              <AlertTriangle class="h-3 w-3" />
              {{ t('subtitles.quotaExhausted') }}
            </span>
            <span
              v-else-if="isInBackoff(prov)"
              class="rounded-full bg-err-soft px-2 py-0.5 font-mono text-[10px] font-semibold text-err"
            >
              Backoff
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-2 text-[11px] font-mono text-muted">
            <span>Priority {{ prov.priority }}</span>
            <span v-if="prov.capabilities.supports_movies">Movies</span>
            <span v-if="prov.capabilities.supports_tv">TV</span>
            <span v-if="prov.capabilities.supports_anime">Anime</span>
            <span v-if="prov.capabilities.supports_moviehash">Hash</span>
            <span v-if="prov.capabilities.supports_forced">Forced</span>
            <span v-if="prov.quota_remaining !== null">Quota: {{ prov.quota_remaining }}</span>
          </div>
          <div v-if="prov.last_error" class="text-[11px] text-warn truncate max-w-xl">
            {{ prov.last_error }}
          </div>
        </div>
        <div class="flex items-center gap-1.5">
          <button
            v-if="canEdit"
            type="button"
            :aria-label="`Edit ${prov.name}`"
            class="inline-flex h-8 w-8 items-center justify-center rounded-ui border border-border bg-bg text-fg hover:border-border-strong cursor-pointer"
            @click="editingProvider = prov; providerModalOpen = true"
          >
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button
            v-if="canEdit"
            type="button"
            :aria-label="`Delete ${prov.name}`"
            class="inline-flex h-8 w-8 items-center justify-center rounded-ui border border-border bg-bg text-muted hover:text-err cursor-pointer"
            @click="confirmDeleteProv = prov"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <!-- Profiles -->
    <div v-else-if="activeTab === 'profiles'" class="space-y-2.5">
      <div
        v-if="!loading && profiles.length === 0"
        class="rounded-ui border border-border bg-card p-6 text-center text-xs text-muted"
      >
        {{ t('subtitles.emptyProfiles') }}
      </div>
      <div
        v-for="prof in profiles"
        :key="prof.id"
        data-subtitle-profile-row
        class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-card p-3.5"
      >
        <div class="space-y-1.5">
          <div class="font-medium text-sm text-fg">{{ prof.name }}</div>
          <div class="flex flex-wrap gap-1.5">
            <span
              v-for="item in prof.items"
              :key="item.id"
              class="rounded-full bg-chip px-2 py-0.5 font-mono text-[10px] text-fg"
            >
              {{ item.language }}<template v-if="item.forced"> (forced)</template>
              · HI:{{ item.hearing_impaired }}
              <template v-if="item.only_when_audio_mismatch"> · mismatch</template>
              · ≥{{ item.min_score }}
            </span>
          </div>
          <div class="flex flex-wrap gap-2 text-[11px] text-muted">
            <span v-if="prof.auto_sync_timing">Auto-Sync</span>
            <span v-if="prof.ignore_embedded_pgs">Ignore PGS</span>
            <span v-if="prof.skip_hardcoded_subs">Skip Hardcoded</span>
            <span v-if="prof.strip_sdh_when_standard">Strip SDH</span>
            <span>Cutoff {{ prof.upgrade_until_score }} / {{ prof.upgrade_window_days }}d</span>
            <span v-if="prof.utf8_bom">UTF-8 BOM</span>
          </div>
        </div>
        <div class="flex items-center gap-1.5">
          <button
            v-if="canEdit"
            type="button"
            :aria-label="`Edit ${prof.name}`"
            class="inline-flex h-8 w-8 items-center justify-center rounded-ui border border-border bg-bg text-fg hover:border-border-strong cursor-pointer"
            @click="editingProfile = prof; profileModalOpen = true"
          >
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button
            v-if="canEdit"
            type="button"
            :aria-label="`Delete ${prof.name}`"
            class="inline-flex h-8 w-8 items-center justify-center rounded-ui border border-border bg-bg text-muted hover:text-err cursor-pointer"
            @click="confirmDeleteProf = prof"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>

    <!-- Libraries & Maintenance -->
    <div v-else-if="activeTab === 'libraries'" class="space-y-4">
      <div class="flex flex-wrap items-center gap-2 rounded-ui border border-border bg-card p-3.5">
        <button
          type="button"
          data-subtitle-sweep-btn
          :disabled="!canEdit || runningJob !== null"
          class="inline-flex h-9 items-center gap-1.5 rounded-ui bg-accent px-3.5 text-xs font-semibold text-accent-fg cursor-pointer disabled:opacity-50"
          @click="handleSweep"
        >
          <Loader2 v-if="runningJob === 'sweep'" class="h-3.5 w-3.5 animate-spin" />
          <Play v-else class="h-3.5 w-3.5" />
          <span>{{ t('subtitles.runSweep') }}</span>
        </button>
        <button
          type="button"
          data-subtitle-backfill-btn
          :disabled="!canEdit || runningJob !== null"
          class="inline-flex h-9 items-center gap-1.5 rounded-ui border border-border bg-bg px-3.5 text-xs font-medium text-fg hover:border-border-strong cursor-pointer disabled:opacity-50"
          @click="handleBackfill()"
        >
          <Loader2 v-if="runningJob === 'backfill'" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>{{ t('subtitles.runBackfill') }}</span>
        </button>
      </div>

      <div class="space-y-2">
        <div
          v-for="lib in libraries"
          :key="String(lib.id)"
          class="flex flex-wrap items-center justify-between gap-3 rounded-ui border border-border bg-card p-3"
        >
          <div>
            <div class="text-sm font-medium text-fg">{{ lib.name }}</div>
            <div class="font-mono text-[11px] text-muted uppercase">{{ lib.media_type }}</div>
          </div>
          <div class="flex flex-wrap items-center gap-2">
            <select
              :value="libraryAssignmentValue(lib.id)"
              :disabled="!canEdit"
              :aria-label="`Subtitle profile for ${lib.name}`"
              class="h-10 sm:h-9 rounded-ui border border-border bg-bg px-2.5 text-base sm:text-sm text-fg"
              @change="
                onLibraryAssignChange(
                  lib.id,
                  ($event.target as HTMLSelectElement).value,
                  $event.target as HTMLSelectElement,
                )
              "
            >
              <option value="__inherit__">None</option>
              <option value="__disabled__">Disabled</option>
              <option v-for="prof in profiles" :key="prof.id" :value="String(prof.id)">
                {{ prof.name }}
              </option>
            </select>
            <button
              v-if="canEdit"
              type="button"
              :disabled="runningJob !== null"
              class="h-9 rounded-ui border border-border bg-bg px-2.5 text-xs text-fg hover:border-border-strong cursor-pointer"
              @click="handleBackfill(String(lib.id))"
            >
              Backfill
            </button>
          </div>
        </div>
      </div>
    </div>

    <!-- History & Blocklist -->
    <div v-else class="space-y-5">
      <div class="space-y-2">
        <h2 class="micro-label text-muted">Recent History</h2>
        <div
          v-if="history.length === 0"
          class="rounded-ui border border-border bg-card p-4 text-center text-xs text-muted"
        >
          {{ t('subtitles.emptyHistory') }}
        </div>
        <div
          v-for="h in history"
          :key="h.id"
          class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-border bg-card px-3 py-2 text-xs"
        >
          <div class="flex flex-wrap items-center gap-2">
            <span class="rounded-full bg-chip px-2 py-0.5 font-mono text-[10px] text-fg">
              {{ h.action }}
            </span>
            <span class="font-mono text-fg">{{ h.language }}<template v-if="h.forced"> (forced)</template></span>
            <span v-if="h.provider_type" class="text-muted">{{ h.provider_type }}</span>
            <span v-if="h.match_score !== null" class="font-mono text-muted">score {{ h.match_score }}</span>
          </div>
          <span class="font-mono text-[11px] text-muted">{{ formatDate(h.created_at) }}</span>
        </div>
      </div>

      <div class="space-y-2">
        <h2 class="micro-label text-muted">Blocklist</h2>
        <div
          v-if="blocklist.length === 0"
          class="rounded-ui border border-border bg-card p-4 text-center text-xs text-muted"
        >
          {{ t('subtitles.emptyBlocklist') }}
        </div>
        <div
          v-for="b in blocklist"
          :key="b.id"
          class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-border bg-card px-3 py-2 text-xs"
        >
          <div class="flex flex-wrap items-center gap-2">
            <span class="font-mono text-fg">{{ b.provider_type }}:{{ b.provider_sub_id }}</span>
            <span class="rounded-full bg-chip px-2 py-0.5 font-mono text-[10px]">{{ b.language }}</span>
            <span v-if="b.reason" class="text-muted">{{ b.reason }}</span>
          </div>
          <button
            v-if="canManageBlocklist"
            type="button"
            data-subtitle-unblock-btn
            class="h-7 rounded-ui border border-border bg-bg px-2 text-[11px] text-fg hover:text-err cursor-pointer"
            @click="handleUnblock(b.id)"
          >
            Unblock
          </button>
        </div>
      </div>
    </div>

    <SubtitleProviderModal
      :open="providerModalOpen"
      :provider="editingProvider"
      :saving="savingProvider"
      @close="providerModalOpen = false; editingProvider = null"
      @save="handleSaveProvider"
    />
    <SubtitleProfileModal
      :open="profileModalOpen"
      :profile="editingProfile"
      :saving="savingProfile"
      @close="profileModalOpen = false; editingProfile = null"
      @save="handleSaveProfile"
    />
    <ConfirmModal
      :open="Boolean(confirmDeleteProv)"
      title="Delete Subtitle Provider"
      :message="confirmDeleteProv ? `Remove provider '${confirmDeleteProv.name}'?` : ''"
      confirm-label="Delete"
      :busy="deletingProvider"
      :error="deleteProviderError"
      danger
      @close="if (!deletingProvider) { confirmDeleteProv = null; deleteProviderError = ''; }"
      @confirm="handleDeleteProvider"
    />
    <ConfirmModal
      :open="Boolean(confirmDeleteProf)"
      title="Delete Subtitle Profile"
      :message="confirmDeleteProf ? `Remove profile '${confirmDeleteProf.name}'?` : ''"
      confirm-label="Delete"
      :busy="deletingProfile"
      :error="deleteProfileError"
      danger
      @close="if (!deletingProfile) { confirmDeleteProf = null; deleteProfileError = ''; }"
      @confirm="handleDeleteProfile"
    />
  </div>
</template>

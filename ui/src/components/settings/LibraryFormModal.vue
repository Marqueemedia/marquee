<script setup lang="ts">
/**
 * Add/Edit Library modal managing default quality profiles (including Daily Show auto-routing),
 * scan behavior, root folders, and 1-click starter Anime profile seeding during creation.
 */
import { computed, reactive, ref, watch } from 'vue';
import { Folder, FolderSearch, Info, Loader2, Plus, ShieldAlert, Sparkles, X } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import FolderBrowser from '@/components/common/FolderBrowser.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  addRootFolder,
  createLibrary,
  removeRootFolder,
  scanLibrary,
  updateLibrary,
  type LibraryResponse,
} from '@/api/libraries';
import type { MediaType } from '@/api/media';
import { seedAnimeQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import type { MinimumAvailability, MonitorPreset } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { qualityProfileOptionLabel } from '@/lib/quality';
import { useJobsStore } from '@/stores/jobs';

type ScanProfileMode = 'none' | 'library_default' | 'explicit' | 'best_match';
type ScanLabelMode = 'auto' | 'library_name' | 'default' | 'custom';

const props = withDefaults(
  defineProps<{
    open: boolean;
    editing?: LibraryResponse | null;
    profiles: QualityProfileResponse[];
    preset?: { name?: string; media_type?: MediaType; root_folder?: string } | null;
  }>(),
  { editing: null, preset: null },
);

const emit = defineEmits<{
  close: [];
  saved: [library: LibraryResponse];
  profilesUpdated: [];
}>();

const saving = ref(false);
const seedingAnime = ref(false);
const error = ref('');
const folderInput = ref('');
const stagedFolders = ref<string[]>([]);
const showBrowser = ref(false);
const busyRootAction = ref(false);
const scanOnAdd = ref(true);
const removeRootTarget = ref<{ id: string; path: string; is_default: boolean } | null>(null);
const removeRootError = ref<string | null>(null);

const form = reactive({
  name: '',
  media_type: 'movie' as MediaType,
  default_quality_profile_id: '',
  default_daily_quality_profile_id: '',
  scan_quality_profile_mode: 'none' as ScanProfileMode,
  scan_quality_profile_id: '',
  scan_label_mode: 'auto' as ScanLabelMode,
  scan_custom_label: '',
  default_monitor_preset: 'all' as MonitorPreset,
  default_minimum_availability: 'released' as MinimumAvailability,
  default_use_season_folders: true,
  monitor_on_scan: false,
  enabled: true,
  is_default: false,
});

const compatibleProfiles = computed(() =>
  props.profiles.filter((p) => p.media_type === 'any' || p.media_type === form.media_type),
);

const hasAnimeProfiles = computed(() =>
  props.profiles.some((p) => p.media_type === 'anime'),
);

const namePlaceholder = computed(() => {
  if (form.media_type === 'series') return 'TV Series';
  if (form.media_type === 'anime') return 'Anime';
  return 'Movies';
});

const folderPlaceholder = computed(() => {
  if (form.media_type === 'series') return '/media/tv';
  if (form.media_type === 'anime') return '/media/anime';
  return '/media/movies';
});

const customLabelPlaceholder = computed(() => {
  if (form.media_type === 'series') return 'e.g. Kids TV, Archive';
  if (form.media_type === 'anime') return 'e.g. Dual Audio, Subbed';
  return 'e.g. Old Movies, Archive';
});

const folderBrowserInitialPath = computed(
  () => folderInput.value || props.editing?.root_folders[0]?.path || stagedFolders.value[0] || '/',
);

function pickStarterProfileId(mediaType: MediaType): string {
  const compat = props.profiles.filter((p) => p.media_type === 'any' || p.media_type === mediaType);
  if (mediaType === 'movie') {
    const match =
      compat.find((p) => p.mode === 'simple' && /movies.*1080p/i.test(p.name)) ??
      compat.find((p) => p.mode === 'simple' && p.media_type === 'movie');
    return match ? String(match.id) : '';
  }
  if (mediaType === 'series') {
    const match =
      compat.find((p) => p.mode === 'simple' && /weekly.*1080p/i.test(p.name)) ??
      compat.find(
        (p) =>
          p.mode === 'simple' &&
          p.media_type === 'series' &&
          p.simple_config?.archetype !== 'tv_daily',
      );
    return match ? String(match.id) : '';
  }
  const match =
    compat.find((p) => p.mode === 'simple' && /weekly.*sub/i.test(p.name)) ??
    compat.find((p) => p.mode === 'simple' && p.media_type === 'anime');
  return match ? String(match.id) : '';
}

function pickStarterDailyProfileId(): string {
  const match = props.profiles.find(
    (p) =>
      (p.media_type === 'series' || p.media_type === 'any') &&
      (p.simple_config?.archetype === 'tv_daily' || /daily/i.test(p.name)),
  );
  return match ? String(match.id) : '';
}

function applyStarterProfilesForMedia(mediaType: MediaType): void {
  if (props.editing) return;
  form.default_quality_profile_id = pickStarterProfileId(mediaType);
  form.default_daily_quality_profile_id =
    mediaType === 'series' ? pickStarterDailyProfileId() : '';
}

async function handleSeedAnime(): Promise<void> {
  if (seedingAnime.value) return;
  seedingAnime.value = true;
  error.value = '';
  try {
    const created = await seedAnimeQualityProfiles();
    emit('profilesUpdated');
    if (created.length > 0 && !props.editing && form.media_type === 'anime') {
      const weekly = created.find((p) => /weekly.*sub/i.test(p.name)) ?? created[0];
      if (weekly) form.default_quality_profile_id = String(weekly.id);
    }
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to enable recommended Anime profiles.';
  } finally {
    seedingAnime.value = false;
  }
}

function normalizeFolderPath(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed === '/' || trimmed === '\\') return trimmed;
  if (/^[a-zA-Z]:[\\/]$/.test(trimmed)) return trimmed;
  return trimmed.replace(/[\\/]+$/, '');
}

watch(
  () => form.media_type,
  (next) => {
    if (!props.editing && props.open) {
      applyStarterProfilesForMedia(next);
    } else {
      if (
        form.default_quality_profile_id &&
        !compatibleProfiles.value.some((p) => String(p.id) === form.default_quality_profile_id)
      ) {
        form.default_quality_profile_id = '';
      }
      if (next !== 'series') {
        form.default_daily_quality_profile_id = '';
      } else if (
        form.default_daily_quality_profile_id &&
        !compatibleProfiles.value.some((p) => String(p.id) === form.default_daily_quality_profile_id)
      ) {
        form.default_daily_quality_profile_id = '';
      }
    }
    if (
      form.scan_quality_profile_id &&
      !compatibleProfiles.value.some((p) => String(p.id) === form.scan_quality_profile_id)
    ) {
      form.scan_quality_profile_id = '';
    }
  },
);

watch(
  () => form.enabled,
  (enabled) => {
    if (!enabled) {
      form.is_default = false;
    }
  },
);

const hydratedKey = ref<string | null>(null);

watch(
  () => [props.open, props.editing?.id ? String(props.editing.id) : '__new__', props.preset] as const,
  ([isOpen, editKey, preset], prev) => {
    const wasOpen = prev?.[0] ?? false;
    if (!isOpen) {
      hydratedKey.value = null;
      removeRootTarget.value = null;
      removeRootError.value = null;
      return;
    }
    if (wasOpen && hydratedKey.value === editKey) {
      return;
    }
    hydratedKey.value = editKey;
    const lib = props.editing;
    error.value = '';
    folderInput.value = '';
    showBrowser.value = false;
    removeRootTarget.value = null;
    removeRootError.value = null;
    if (lib) {
      form.name = lib.name;
      form.media_type = lib.media_type;
      form.default_quality_profile_id = lib.default_quality_profile_id
        ? String(lib.default_quality_profile_id)
        : '';
      form.default_daily_quality_profile_id = lib.default_daily_quality_profile_id
        ? String(lib.default_daily_quality_profile_id)
        : '';
      form.scan_quality_profile_mode = lib.scan_quality_profile_mode ?? 'none';
      form.scan_quality_profile_id = lib.scan_quality_profile_id
        ? String(lib.scan_quality_profile_id)
        : '';
      form.scan_label_mode = lib.scan_label_mode ?? 'auto';
      form.scan_custom_label = lib.scan_custom_label ?? '';
      form.default_monitor_preset = lib.default_monitor_preset;
      form.default_minimum_availability = lib.default_minimum_availability;
      form.default_use_season_folders = lib.default_use_season_folders;
      form.monitor_on_scan = lib.monitor_on_scan;
      form.enabled = lib.enabled;
      form.is_default = Boolean(lib.is_default);
      stagedFolders.value = [];
    } else {
      form.name = preset?.name ?? '';
      form.media_type = preset?.media_type ?? 'movie';
      applyStarterProfilesForMedia(form.media_type);
      form.scan_quality_profile_mode = 'none';
      form.scan_quality_profile_id = '';
      form.scan_label_mode = 'auto';
      form.scan_custom_label = '';
      form.default_monitor_preset = 'all';
      form.default_minimum_availability = 'released';
      form.default_use_season_folders = true;
      form.monitor_on_scan = false;
      form.enabled = true;
      form.is_default = false;
      scanOnAdd.value = true;
      stagedFolders.value = preset?.root_folder ? [normalizeFolderPath(preset.root_folder)] : [];
    }
  },
  { immediate: true },
);

async function handleAddFolder(pathOverride?: string): Promise<void> {
  const path = normalizeFolderPath(pathOverride ?? folderInput.value);
  if (!path) return;
  error.value = '';

  if (!props.editing) {
    if (stagedFolders.value.some((p) => normalizeFolderPath(p) === path)) {
      error.value = `Folder "${path}" is already added.`;
      return;
    }
    stagedFolders.value = [...stagedFolders.value, path];
    folderInput.value = '';
    showBrowser.value = false;
    return;
  }

  busyRootAction.value = true;
  try {
    await addRootFolder(String(props.editing.id), {
      path,
      is_default: props.editing.root_folders.length === 0,
    });
    folderInput.value = '';
    showBrowser.value = false;
    emit('saved', props.editing);
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to add root folder.';
  } finally {
    busyRootAction.value = false;
  }
}

function removeStagedFolder(path: string): void {
  stagedFolders.value = stagedFolders.value.filter((p) => p !== path);
}

function makeStagedDefault(path: string): void {
  stagedFolders.value = [path, ...stagedFolders.value.filter((p) => p !== path)];
}

function requestRemoveExistingRoot(rf: {
  id: string | number;
  path: string;
  is_default: boolean;
}): void {
  removeRootError.value = null;
  removeRootTarget.value = { id: String(rf.id), path: rf.path, is_default: rf.is_default };
}

function closeRemoveRootModal(): void {
  if (busyRootAction.value) return;
  removeRootTarget.value = null;
  removeRootError.value = null;
}

async function confirmRemoveExistingRoot(): Promise<void> {
  if (!props.editing || !removeRootTarget.value) return;
  busyRootAction.value = true;
  removeRootError.value = null;
  error.value = '';
  try {
    await removeRootFolder(removeRootTarget.value.id);
    removeRootTarget.value = null;
    emit('saved', props.editing);
  } catch (err) {
    removeRootError.value =
      err instanceof ApiClientError ? err.message : 'Failed to remove root folder.';
  } finally {
    busyRootAction.value = false;
  }
}

async function submit(): Promise<void> {
  if (!form.name.trim()) {
    error.value = 'Library name is required.';
    return;
  }
  if (form.scan_quality_profile_mode === 'explicit' && !form.scan_quality_profile_id) {
    error.value = 'Select a scan quality profile or choose "None (Keep existing)" / "Library default".';
    return;
  }
  if (form.scan_label_mode === 'custom' && !form.scan_custom_label.trim()) {
    error.value = 'Enter a custom version label (e.g. "Old Movies") or choose another label mode.';
    return;
  }

  saving.value = true;
  error.value = '';
  try {
    const pendingPath = normalizeFolderPath(folderInput.value);
    if (props.editing) {
      if (pendingPath) {
        await addRootFolder(String(props.editing.id), {
          path: pendingPath,
          is_default: props.editing.root_folders.length === 0,
        });
        folderInput.value = '';
      }
      const saved = await updateLibrary(String(props.editing.id), {
        name: form.name.trim(),
        default_quality_profile_id: form.default_quality_profile_id || null,
        default_daily_quality_profile_id:
          form.media_type === 'series' ? form.default_daily_quality_profile_id || null : null,
        scan_quality_profile_mode: form.scan_quality_profile_mode,
        scan_quality_profile_id:
          form.scan_quality_profile_mode === 'explicit'
            ? form.scan_quality_profile_id || null
            : null,
        scan_label_mode: form.scan_label_mode,
        scan_custom_label:
          form.scan_label_mode === 'custom' ? form.scan_custom_label.trim() || null : null,
        default_monitor_preset: form.default_monitor_preset,
        default_minimum_availability: form.default_minimum_availability,
        default_use_season_folders: form.default_use_season_folders,
        monitor_on_scan: form.monitor_on_scan,
        enabled: form.enabled,
        is_default: form.enabled ? form.is_default : false,
      });
      emit('saved', saved);
      emit('close');
    } else {
      const rootFolders =
        pendingPath && !stagedFolders.value.some((p) => normalizeFolderPath(p) === pendingPath)
          ? [...stagedFolders.value, pendingPath]
          : [...stagedFolders.value];

      const saved = await createLibrary({
        name: form.name.trim(),
        media_type: form.media_type,
        default_quality_profile_id: form.default_quality_profile_id || null,
        default_daily_quality_profile_id:
          form.media_type === 'series' ? form.default_daily_quality_profile_id || null : null,
        scan_quality_profile_mode: form.scan_quality_profile_mode,
        scan_quality_profile_id:
          form.scan_quality_profile_mode === 'explicit'
            ? form.scan_quality_profile_id || null
            : null,
        scan_label_mode: form.scan_label_mode,
        scan_custom_label:
          form.scan_label_mode === 'custom' ? form.scan_custom_label.trim() || null : null,
        default_monitor_preset: form.default_monitor_preset,
        default_minimum_availability: form.default_minimum_availability,
        default_use_season_folders: form.default_use_season_folders,
        monitor_on_scan: form.monitor_on_scan,
        enabled: form.enabled,
        is_default: form.enabled ? form.is_default : false,
        root_folders: rootFolders,
      });
      if (scanOnAdd.value && rootFolders.length > 0) {
        const jobsStore = useJobsStore();
        void scanLibrary(String(saved.id))
          .then((res) => {
            jobsStore.track(String(res.job_id), 'library_scan', String(saved.id));
          })
          .catch(() => {});
      }
      emit('saved', saved);
      emit('close');
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save library.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editing ? 'Edit Library' : 'Add Library'"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form class="space-y-4" @submit.prevent="submit">
      <!-- Core Name, Media Type & Default Quality Profile -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input
            v-model="form.name"
            type="text"
            :placeholder="namePlaceholder"
            class="field text-base sm:text-sm"
            required
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Media Type</span>
          <select
            v-model="form.media_type"
            class="field text-base sm:text-sm"
            :disabled="Boolean(editing)"
          >
            <option value="movie">Movies</option>
            <option value="series">TV Series</option>
            <option value="anime">Anime</option>
          </select>
        </label>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Default Quality Profile (New Additions)</span>
          <select v-model="form.default_quality_profile_id" class="field text-base sm:text-sm">
            <option value="">None (choose when adding)</option>
            <option v-for="p in compatibleProfiles" :key="String(p.id)" :value="String(p.id)">
              {{ qualityProfileOptionLabel(p) }}
            </option>
          </select>
        </label>

        <label v-if="form.media_type === 'movie'" class="block space-y-1">
          <span class="micro-label">Default Minimum Availability</span>
          <select v-model="form.default_minimum_availability" class="field text-base sm:text-sm">
            <option value="announced">Announced</option>
            <option value="in_cinemas">In Cinemas</option>
            <option value="released">Released</option>
          </select>
        </label>
        <label v-else class="block space-y-1">
          <span class="micro-label">Default Monitor Preset</span>
          <select v-model="form.default_monitor_preset" class="field text-base sm:text-sm">
            <option value="all">All Episodes</option>
            <option value="future">Future Episodes</option>
            <option value="missing">Missing Episodes</option>
            <option value="existing">Existing Episodes</option>
            <option value="first_season">First Season</option>
            <option value="latest_season">Latest Season</option>
            <option value="pilot">Pilot Only</option>
            <option value="none">None</option>
          </select>
        </label>
      </div>

      <div
        v-if="form.media_type === 'series'"
        class="rounded-ui border border-border bg-obi/50 p-3 space-y-1.5"
      >
        <label class="block space-y-1">
          <span class="micro-label">Default Daily Show Profile (Optional)</span>
          <select v-model="form.default_daily_quality_profile_id" class="field text-base sm:text-sm">
            <option value="">Use Default Quality Profile</option>
            <option v-for="p in compatibleProfiles" :key="String(p.id)" :value="String(p.id)">
              {{ qualityProfileOptionLabel(p) }}
            </option>
          </select>
        </label>
        <p class="text-[11px] text-muted">
          Shows detected as daily talk, news, or late-night broadcasts automatically use this profile when added, scanned, or requested.
        </p>
      </div>

      <div
        v-if="form.media_type === 'anime' && !hasAnimeProfiles"
        class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-accent/40 bg-accent-soft px-3 py-2.5 text-xs"
      >
        <div class="flex items-center gap-2 text-fg">
          <Sparkles class="h-4 w-4 shrink-0 text-accent" />
          <span>No Anime profiles installed yet. Seed Marquee's recommended Anime presets (Subbed, Dual Audio, Dub Only, Archival Blu-ray)?</span>
        </div>
        <button
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="seedingAnime"
          @click="handleSeedAnime"
        >
          <Loader2 v-if="seedingAnime" class="h-3.5 w-3.5 animate-spin" />
          <span>Enable Recommended Anime Profiles</span>
        </button>
      </div>

      <!-- Initial Scan Behavior (Quality Profile + Version Label) -->
      <div class="space-y-3 rounded-ui border border-border bg-obi/60 p-3.5">
        <div class="space-y-1.5">
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label
              class="block space-y-1"
              :class="form.scan_quality_profile_mode === 'explicit' ? '' : 'sm:col-span-2'"
            >
              <span class="micro-label">Quality Profile on Scan</span>
              <select v-model="form.scan_quality_profile_mode" class="field text-base sm:text-sm">
                <option value="none">None (Keep existing)</option>
                <option value="best_match">Auto-match (Simple profile)</option>
                <option value="library_default">Library default</option>
                <option value="explicit">Specific profile</option>
              </select>
            </label>

            <label v-if="form.scan_quality_profile_mode === 'explicit'" class="block space-y-1">
              <span class="micro-label">Scan Quality Profile</span>
              <select v-model="form.scan_quality_profile_id" class="field text-base sm:text-sm">
                <option value="">Select profile…</option>
                <option v-for="p in compatibleProfiles" :key="String(p.id)" :value="String(p.id)">
                  {{ qualityProfileOptionLabel(p) }}
                </option>
              </select>
            </label>
          </div>

          <div
            v-if="form.scan_quality_profile_mode === 'none'"
            class="flex items-start gap-2 text-xs text-muted"
          >
            <Info class="mt-0.5 h-3.5 w-3.5 shrink-0 text-info" />
            <span>
              Catalogs existing files with no quality profile assigned. Files are still probed with ffprobe and assigned version labels, but Monitor on Scan won't trigger upgrades until you assign a profile.
            </span>
          </div>
          <div
            v-else-if="form.scan_quality_profile_mode === 'best_match'"
            class="space-y-1 rounded-ui border border-info/40 bg-info-soft px-3 py-2 text-xs text-fg"
          >
            <div class="flex items-start gap-2">
              <Info class="mt-0.5 h-3.5 w-3.5 shrink-0 text-info" />
              <span>
                Picks the closest enabled Simple profile per title from scanned files (ideal for mixed-quality libraries). Falls back to the library default if no Simple profile matches.
              </span>
            </div>
            <p v-if="form.monitor_on_scan" class="pl-5.5 font-medium text-warn">
              Monitor on Scan is enabled — files below their matched profile's cutoff may be upgraded automatically.
            </p>
          </div>
          <div
            v-else
            class="space-y-1 rounded-ui border border-warn/40 bg-warn-soft px-3 py-2 text-xs text-warn"
          >
            <div class="flex items-start gap-2">
              <ShieldAlert class="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span>
                Evaluates existing files discovered on scan against the selected quality profile.
              </span>
            </div>
            <p v-if="form.monitor_on_scan" class="pl-5.5 font-medium">
              Monitor on Scan is enabled — existing files below cutoff may be upgraded automatically.
            </p>
          </div>
        </div>

        <div class="border-t border-border pt-2.5 space-y-1.5">
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label
              class="block space-y-1"
              :class="form.scan_label_mode === 'custom' ? '' : 'sm:col-span-2'"
            >
              <span class="micro-label">Version Label on Scan</span>
              <select v-model="form.scan_label_mode" class="field text-base sm:text-sm">
                <option value="auto">Auto-match (Profile Label / Edition / Resolution)</option>
                <option value="library_name">Library name (use this library's name)</option>
                <option value="custom">Custom label</option>
                <option v-if="form.scan_label_mode === 'default'" value="default">Default (legacy)</option>
              </select>
            </label>

            <label v-if="form.scan_label_mode === 'custom'" class="block space-y-1">
              <span class="micro-label">Custom Version Label</span>
              <input
                v-model="form.scan_custom_label"
                type="text"
                maxlength="64"
                :placeholder="customLabelPlaceholder"
                class="field text-base sm:text-sm"
              />
            </label>
          </div>
          <p class="text-[11px] text-muted">
            <template v-if="form.scan_label_mode === 'auto'">
              Labels newly discovered files using the assigned quality profile's default label, edition tags, or ffprobe video resolution. Existing labels are never overwritten on rescan.
            </template>
            <template v-else-if="form.scan_label_mode === 'library_name'">
              Labels newly discovered files with this library's name (ideal for dedicated 4K / HD / Kids libraries). Existing labels are never overwritten on rescan.
            </template>
            <template v-else-if="form.scan_label_mode === 'custom'">
              Stamps newly discovered files with your custom label. Editions and multi-version copies still disambiguate automatically; existing labels are never overwritten on rescan.
            </template>
            <template v-else>
              Single-version titles without an edition tag are labeled "Default"; editions and additional versions are disambiguated automatically.
            </template>
          </p>
        </div>
      </div>

      <!-- Root Folders + Server Filesystem Browser -->
      <div class="space-y-2.5 rounded-ui border border-border bg-obi/60 p-3.5">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="micro-label">
            Root Folders ({{ editing ? editing.root_folders.length : stagedFolders.length }})
          </span>
          <span class="text-[11px] text-muted">Browse or type absolute server paths</span>
        </div>

        <!-- Create mode staged folders -->
        <div
          v-if="!editing && stagedFolders.length > 0"
          class="divide-y divide-border rounded-ui border border-border bg-bg"
        >
          <div
            v-for="(path, idx) in stagedFolders"
            :key="path"
            class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 font-mono text-xs"
          >
            <div class="flex min-w-0 flex-1 items-center gap-2">
              <Folder class="h-3.5 w-3.5 shrink-0 text-muted" />
              <span class="min-w-0 flex-1 break-all text-fg">{{ path }}</span>
            </div>
            <div class="flex items-center gap-1.5 font-sans">
              <span v-if="idx === 0" class="chip text-info">DEFAULT</span>
              <button
                v-else
                type="button"
                class="btn btn-sm"
                @click="makeStagedDefault(path)"
              >
                Set Default
              </button>
              <button
                type="button"
                class="inline-flex h-8 w-8 items-center justify-center rounded-ui text-muted hover:bg-err-soft hover:text-err cursor-pointer"
                aria-label="Remove folder"
                @click="removeStagedFolder(path)"
              >
                <X class="h-3.5 w-3.5" />
              </button>
            </div>
          </div>
        </div>

        <!-- Edit mode existing folders -->
        <div
          v-if="editing"
          class="divide-y divide-border rounded-ui border border-border bg-bg"
        >
          <div
            v-for="rf in editing.root_folders"
            :key="String(rf.id)"
            class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 font-mono text-xs"
          >
            <div class="flex min-w-0 flex-1 items-center gap-2">
              <Folder class="h-3.5 w-3.5 shrink-0 text-muted" />
              <span class="min-w-0 flex-1 break-all text-fg">{{ rf.path }}</span>
            </div>
            <div class="flex items-center gap-1.5 font-sans">
              <span v-if="rf.is_default" class="chip text-info">DEFAULT</span>
              <button
                type="button"
                class="inline-flex h-8 w-8 items-center justify-center rounded-ui text-muted hover:bg-err-soft hover:text-err cursor-pointer"
                aria-label="Remove folder"
                :disabled="busyRootAction"
                @click="requestRemoveExistingRoot(rf)"
              >
                <X class="h-3.5 w-3.5" />
              </button>
            </div>
          </div>
          <p v-if="editing.root_folders.length === 0" class="p-3 text-center text-xs text-muted">
            No root folders attached yet.
          </p>
        </div>

        <div class="flex flex-wrap gap-2">
          <input
            v-model="folderInput" aria-label="Root folder path"
            type="text"
            :placeholder="folderPlaceholder"
            class="field flex-1 min-w-0 font-mono text-base sm:text-xs"
            @keydown.enter.prevent="handleAddFolder()"
          />
          <button
            type="button"
            class="btn btn-sm"
            @click="showBrowser = !showBrowser"
          >
            <FolderSearch class="h-3.5 w-3.5" />
            <span>Browse</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="!folderInput.trim() || busyRootAction"
            @click="handleAddFolder()"
          >
            <Plus class="h-3.5 w-3.5" />
            <span>Add</span>
          </button>
        </div>

        <FolderBrowser
          v-if="showBrowser"
          :initial-path="folderBrowserInitialPath"
          @select="(p) => handleAddFolder(p)"
          @cancel="showBrowser = false"
        />
      </div>

      <!-- Flags -->
      <div class="flex flex-wrap gap-4">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.monitor_on_scan" type="checkbox" class="accent-[var(--accent)]" />
          <span>Monitor Newly Scanned Items</span>
        </label>
        <label
          v-if="form.media_type !== 'movie'"
          class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer"
        >
          <input
            v-model="form.default_use_season_folders"
            type="checkbox"
            class="accent-[var(--accent)]"
          />
          <span>Use Season Folders</span>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.enabled" type="checkbox" class="accent-[var(--accent)]" />
          <span>Enabled</span>
        </label>
        <label
          class="inline-flex items-center gap-2 text-xs text-fg"
          :class="form.enabled ? 'cursor-pointer' : 'opacity-50 cursor-not-allowed'"
        >
          <input
            v-model="form.is_default"
            type="checkbox"
            class="accent-[var(--accent)]"
            :disabled="!form.enabled"
          />
          <span>
            Default for
            {{
              form.media_type === 'movie'
                ? 'Movies'
                : form.media_type === 'series'
                  ? 'TV Series'
                  : 'Anime'
            }}
          </span>
        </label>
        <label
          v-if="!editing"
          class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer"
        >
          <input v-model="scanOnAdd" type="checkbox" class="accent-[var(--accent)]" />
          <span>Scan library immediately after adding</span>
        </label>
      </div>

      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
    </form>

    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
      <button type="button" class="btn btn-primary" :disabled="saving" @click="submit">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <span>Save</span>
      </button>
    </template>
  </ArchitecturalModal>

  <ConfirmModal
    :open="Boolean(removeRootTarget)"
    title="Remove Root Folder"
    :message="
      removeRootTarget
        ? `Remove root folder '${removeRootTarget.path}' from '${editing?.name ?? 'this library'}'? Files on disk will not be deleted, but future scans will no longer monitor this path.${removeRootTarget.is_default ? ' This is currently the default root folder.' : ''}`
        : null
    "
    confirm-label="Remove Folder"
    danger
    :busy="busyRootAction"
    :error="removeRootError"
    @close="closeRemoveRootModal"
    @confirm="confirmRemoveExistingRoot"
  />
</template>

<script setup lang="ts">
/**
 * Per-file subtitle manager modal (`SubtitleManagerModal`).
 *
 * Owns track inspection, target-level subtitle profile override selection, interactive provider
 * search & download, timing sync / blocklist-and-replace / delete actions for external tracks,
 * and client-validated `<= 2 MiB` manual `.srt`/`.ass`/`.vtt` upload.
 * RBAC: viewing tracks requires `library.view`; mutations require `canManage` (`library.manage`)
 * and are disabled in Read-Only Safe Mode.
 */
import { computed, ref, watch } from 'vue';
import {
  AlertTriangle,
  CheckCircle2,
  Download,
  Loader2,
  RefreshCw,
  Search,
  ShieldAlert,
  Trash2,
  Upload,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  COMMON_SUBTITLE_LANGUAGES,
  SUBTITLE_PROVIDER_LABELS,
  blocklistReplaceSubtitle,
  deleteSubtitle,
  downloadSubtitle,
  getFileSubtitles,
  listSubtitleProfiles,
  searchFileSubtitles,
  setTargetSubtitleAssignment,
  syncSubtitleTiming,
  uploadSubtitle,
  type MediaFileSubtitlesResponse,
  type MediaSubtitleResponse,
  type SubtitleFormat,
  type SubtitleProfileResponse,
  type SubtitleSearchCandidateResponse,
} from '@/api/subtitles';
import { errorMessage } from '@/lib/api';
import { useJobsStore } from '@/stores/jobs';
import { useToastStore } from '@/stores/toasts';

const MAX_UPLOAD_BYTES = 2 * 1024 * 1024;
const ALLOWED_UPLOAD_EXTS: Record<string, SubtitleFormat> = {
  srt: 'srt',
  ass: 'ass',
  vtt: 'vtt',
};

const props = withDefaults(
  defineProps<{
    open: boolean;
    mediaFileId: string | null;
    mediaItemId?: string | null;
    versionTargetId?: string | null;
    fileLabel?: string | null;
    canManage: boolean;
    readOnlyMode?: boolean;
  }>(),
  {
    mediaItemId: null,
    versionTargetId: null,
    fileLabel: null,
    readOnlyMode: false,
  },
);

const emit = defineEmits<{
  close: [];
  changed: [];
}>();

const jobsStore = useJobsStore();
const toasts = useToastStore();

const loading = ref(false);
const loadError = ref('');
const fileData = ref<MediaFileSubtitlesResponse | null>(null);
const profiles = ref<SubtitleProfileResponse[]>([]);
const targetProfileChoice = ref<string>('__inherit__');
const savingProfile = ref(false);
const busyAction = ref<string | null>(null);

// Interactive search state
const searchLang = ref('');
const searchForced = ref(false);
const searching = ref(false);
const searchError = ref('');
const candidates = ref<SubtitleSearchCandidateResponse[]>([]);
const hasSearched = ref(false);

// Manual upload state
const uploadLang = ref('en');
const uploadForced = ref(false);
const uploadHi = ref(false);
const selectedFile = ref<File | null>(null);
const uploadFormat = ref<SubtitleFormat | null>(null);
const uploadError = ref('');
const uploading = ref(false);
const uploadInputRef = ref<HTMLInputElement | null>(null);

let loadSeq = 0;

const effectiveTargetId = computed(
  () => fileData.value?.version_target_id ?? props.versionTargetId ?? null,
);

const subtitleTitle = computed(() => props.fileLabel || fileData.value?.relative_path || null);

const mutationsDisabled = computed(() => props.readOnlyMode || busyAction.value !== null);

const effectiveProfileBadge = computed(() => {
  const eff = fileData.value?.effective_profile;
  if (!eff) return null;
  if (eff.disabled) {
    return { label: 'Disabled', scope: eff.source_scope, tone: 'warn' as const };
  }
  if (eff.profile) {
    return { label: eff.profile.name, scope: eff.source_scope, tone: 'ok' as const };
  }
  return { label: 'None assigned', scope: null, tone: 'muted' as const };
});

function syncTargetProfileChoice(data: MediaFileSubtitlesResponse | null): void {
  const eff = data?.effective_profile;
  if (!eff || eff.source_scope !== 'version_target') {
    targetProfileChoice.value = '__inherit__';
    return;
  }
  if (eff.disabled) {
    targetProfileChoice.value = '__disabled__';
    return;
  }
  targetProfileChoice.value = eff.profile ? String(eff.profile.id) : '__inherit__';
}

function resetTransient(): void {
  searchError.value = '';
  candidates.value = [];
  hasSearched.value = false;
  uploadError.value = '';
  selectedFile.value = null;
  uploadFormat.value = null;
  if (uploadInputRef.value) uploadInputRef.value.value = '';
}

async function loadAll(): Promise<void> {
  if (!props.mediaFileId) return;
  const seq = ++loadSeq;
  loading.value = true;
  loadError.value = '';
  try {
    const [detail, profs] = await Promise.all([
      getFileSubtitles(props.mediaFileId),
      listSubtitleProfiles().catch((err) => {
        loadError.value = errorMessage(err, 'Unable to load subtitle profiles.');
        return [] as SubtitleProfileResponse[];
      }),
    ]);
    if (seq !== loadSeq) return;
    fileData.value = detail;
    profiles.value = profs;
    syncTargetProfileChoice(detail);
  } catch (err) {
    if (seq !== loadSeq) return;
    loadError.value = errorMessage(err, 'Failed to load subtitle tracks.');
  } finally {
    if (seq === loadSeq) loading.value = false;
  }
}

watch(
  () => [props.open, props.mediaFileId] as const,
  ([isOpen, fileId]) => {
    if (!isOpen) {
      loadSeq += 1;
      fileData.value = null;
      resetTransient();
      return;
    }
    resetTransient();
    loadError.value = '';
    if (fileId) void loadAll();
  },
  { immediate: true },
);

async function saveTargetProfile(): Promise<void> {
  if (!props.canManage || props.readOnlyMode || !effectiveTargetId.value || savingProfile.value) {
    return;
  }
  savingProfile.value = true;
  try {
    const choice = targetProfileChoice.value;
    const body =
      choice === '__inherit__'
        ? { clear: true }
        : choice === '__disabled__'
          ? { disabled: true }
          : { subtitle_profile_id: Number(choice), disabled: false };
    await setTargetSubtitleAssignment(effectiveTargetId.value, body);
    toasts.success('Subtitle profile updated');
    await loadAll();
    emit('changed');
  } catch (err) {
    toasts.error('Update failed', errorMessage(err, 'Could not update subtitle profile override.'));
    syncTargetProfileChoice(fileData.value);
  } finally {
    savingProfile.value = false;
  }
}

async function handleSync(track: MediaSubtitleResponse): Promise<void> {
  if (!props.canManage || mutationsDisabled.value) return;
  busyAction.value = `sync-${track.id}`;
  try {
    const res = await syncSubtitleTiming(track.id);
    if (res.job_id) jobsStore.track(String(res.job_id), 'subtitle_sync_timing');
    toasts.success('Timing sync queued', `${track.language} (${track.format.toUpperCase()})`);
  } catch (err) {
    toasts.error('Sync failed', errorMessage(err, 'Could not queue timing sync.'));
  } finally {
    busyAction.value = null;
  }
}

async function handleBlocklistReplace(track: MediaSubtitleResponse): Promise<void> {
  if (!props.canManage || mutationsDisabled.value) return;
  busyAction.value = `blocklist-${track.id}`;
  try {
    const res = await blocklistReplaceSubtitle(track.id, { enqueue_search: true });
    if (res.job_id) jobsStore.track(String(res.job_id), 'subtitle_post_import');
    toasts.success(
      'Blocklisted & replacing',
      `Removed ${track.language} subtitle and queued replacement search.`,
    );
    await loadAll();
    emit('changed');
  } catch (err) {
    toasts.error('Action failed', errorMessage(err, 'Could not blocklist and replace subtitle.'));
  } finally {
    busyAction.value = null;
  }
}

async function handleDelete(track: MediaSubtitleResponse): Promise<void> {
  if (!props.canManage || mutationsDisabled.value) return;
  busyAction.value = `delete-${track.id}`;
  try {
    await deleteSubtitle(track.id);
    toasts.success('Subtitle deleted', `${track.language} (${track.format.toUpperCase()})`);
    await loadAll();
    emit('changed');
  } catch (err) {
    toasts.error('Delete failed', errorMessage(err, 'Could not delete subtitle track.'));
  } finally {
    busyAction.value = null;
  }
}

async function runSearch(): Promise<void> {
  if (!props.canManage || !props.mediaFileId || searching.value) return;
  searching.value = true;
  searchError.value = '';
  hasSearched.value = true;
  try {
    candidates.value = await searchFileSubtitles(props.mediaFileId, {
      language: searchLang.value || null,
      forced: searchForced.value,
    });
  } catch (err) {
    candidates.value = [];
    searchError.value = errorMessage(err, 'Subtitle search failed.');
  } finally {
    searching.value = false;
  }
}

async function handleDownload(c: SubtitleSearchCandidateResponse): Promise<void> {
  if (!props.canManage || !props.mediaFileId || mutationsDisabled.value) return;
  busyAction.value = `dl-${c.provider_type}-${c.provider_sub_id}`;
  try {
    await downloadSubtitle(props.mediaFileId, {
      provider_type: c.provider_type,
      provider_sub_id: c.provider_sub_id,
      download_token: c.download_token,
      language: c.language,
      format: c.format,
      forced: c.forced,
      hearing_impaired: c.hearing_impaired,
      release_name: c.release_name,
      match_score: c.score,
      moviehash_match: c.moviehash_match,
    });
    toasts.success('Subtitle downloaded', c.release_name);
    await loadAll();
    emit('changed');
  } catch (err) {
    toasts.error('Download failed', errorMessage(err, 'Could not download subtitle.'));
  } finally {
    busyAction.value = null;
  }
}

function handleFileSelect(event: Event): void {
  const input = event.target as HTMLInputElement;
  const file = input.files?.[0] ?? null;
  uploadError.value = '';
  selectedFile.value = null;
  uploadFormat.value = null;
  if (!file) return;

  const dotIdx = file.name.lastIndexOf('.');
  const ext = dotIdx >= 0 ? file.name.slice(dotIdx + 1).toLowerCase() : '';
  const fmt = ALLOWED_UPLOAD_EXTS[ext];
  if (!fmt) {
    uploadError.value = 'Unsupported file format. Choose a .srt, .ass, or .vtt file.';
    return;
  }
  if (file.size === 0) {
    uploadError.value = 'Selected subtitle file is empty.';
    return;
  }
  if (file.size > MAX_UPLOAD_BYTES) {
    uploadError.value = 'Subtitle file exceeds the 2 MiB maximum upload limit.';
    return;
  }
  selectedFile.value = file;
  uploadFormat.value = fmt;
}

function readFileAsBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === 'string' ? reader.result : '';
      const commaIdx = result.indexOf(',');
      resolve(commaIdx >= 0 ? result.slice(commaIdx + 1) : result);
    };
    reader.onerror = () => reject(new Error('Failed to read selected file.'));
    reader.readAsDataURL(file);
  });
}

async function handleUpload(): Promise<void> {
  if (
    !props.canManage ||
    props.readOnlyMode ||
    !props.mediaFileId ||
    !selectedFile.value ||
    !uploadFormat.value ||
    uploading.value
  ) {
    return;
  }
  if (selectedFile.value.size > MAX_UPLOAD_BYTES) {
    uploadError.value = 'Subtitle file exceeds the 2 MiB maximum upload limit.';
    return;
  }
  uploading.value = true;
  uploadError.value = '';
  try {
    const contentBase64 = await readFileAsBase64(selectedFile.value);
    await uploadSubtitle(props.mediaFileId, {
      language: uploadLang.value,
      format: uploadFormat.value,
      forced: uploadForced.value,
      hearing_impaired: uploadHi.value,
      filename: selectedFile.value.name,
      content_base64: contentBase64,
    });
    toasts.success('Subtitle uploaded', selectedFile.value.name);
    selectedFile.value = null;
    uploadFormat.value = null;
    if (uploadInputRef.value) uploadInputRef.value.value = '';
    await loadAll();
    emit('changed');
  } catch (err) {
    uploadError.value = errorMessage(err, 'Could not upload subtitle.');
  } finally {
    uploading.value = false;
  }
}

function sourceBadgeLabel(source: MediaSubtitleResponse['source']): string {
  switch (source) {
    case 'embedded':
      return 'Embedded';
    case 'sidecar':
      return 'Sidecar';
    case 'provider':
      return 'Provider';
    case 'manual':
      return 'Manual';
    case 'extracted':
      return 'Extracted';
    default:
      return source;
  }
}

function scopeLabel(scope: string): string {
  switch (scope) {
    case 'version_target':
      return 'Version Override';
    case 'media_item':
      return 'Title Override';
    case 'library':
      return 'Library Default';
    default:
      return scope;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Subtitle Manager"
    :subtitle="subtitleTitle"
    size="lg"
    :busy="savingProfile || uploading || busyAction !== null"
    @close="emit('close')"
  >
    <div class="space-y-5 min-w-0">
      <div
        v-if="loadError"
        role="alert"
        class="rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
      >
        {{ loadError }}
      </div>

      <div
        v-if="loading && !fileData"
        class="flex items-center justify-center gap-2 py-8 text-xs font-mono text-muted"
      >
        <Loader2 class="h-4 w-4 animate-spin" />
        <span>Loading subtitle tracks…</span>
      </div>

      <template v-else-if="fileData">
        <!-- Section A: Effective Profile & Target Override -->
        <section class="rounded-ui border border-border bg-obi/40 p-3.5 space-y-2.5">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="space-y-1 min-w-0">
              <div class="micro-label">Effective Subtitle Profile</div>
              <div class="flex flex-wrap items-center gap-1.5">
                <span
                  v-if="effectiveProfileBadge"
                  class="inline-flex items-center gap-1 rounded-chip border px-2 py-0.5 text-xs font-medium"
                  :class="
                    effectiveProfileBadge.tone === 'ok'
                      ? 'border-ok/40 bg-ok-soft text-ok'
                      : effectiveProfileBadge.tone === 'warn'
                        ? 'border-warn/40 bg-warn-soft text-warn'
                        : 'border-border bg-card text-muted'
                  "
                >
                  {{ effectiveProfileBadge.label }}
                </span>
                <span
                  v-if="effectiveProfileBadge?.scope"
                  class="rounded-chip border border-border bg-card px-1.5 py-0.5 font-mono text-[10px] text-muted"
                >
                  {{ scopeLabel(effectiveProfileBadge.scope) }}
                </span>
                <span
                  v-if="fileData.audio_languages"
                  class="font-mono text-[11px] text-muted"
                >
                  Audio: {{ fileData.audio_languages }}
                </span>
              </div>
            </div>

            <div v-if="canManage && effectiveTargetId" class="flex items-center gap-2 min-w-0">
              <label for="subtitle-target-profile-select" class="sr-only">
                Target subtitle profile override
              </label>
              <select
                id="subtitle-target-profile-select"
                v-model="targetProfileChoice"
                data-subtitle-target-profile
                :disabled="readOnlyMode || savingProfile"
                class="field h-9 w-auto max-w-full min-w-0 text-base sm:text-sm"
                :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : 'Override subtitle profile for this version'"
                @change="saveTargetProfile"
              >
                <option value="__inherit__">Inherit</option>
                <option value="__disabled__">Disable Subtitles</option>
                <option v-for="p in profiles" :key="p.id" :value="String(p.id)">
                  {{ p.name }}
                </option>
              </select>
            </div>
          </div>
        </section>

        <!-- Section B: Current Tracks -->
        <section class="space-y-2">
          <div class="flex items-center justify-between gap-2">
            <h3 class="micro-label">Current Tracks ({{ fileData.subtitles.length }})</h3>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="loading"
              @click="loadAll()"
            >
              <RefreshCw class="h-3.5 w-3.5" :class="loading ? 'animate-spin' : ''" />
              <span>Refresh</span>
            </button>
          </div>

          <div
            v-if="fileData.subtitles.length === 0"
            class="rounded-ui border border-dashed border-border bg-card px-3.5 py-6 text-center text-xs text-muted"
          >
            No embedded or sidecar subtitle tracks indexed for this file.
          </div>

          <ul v-else class="divide-y divide-border rounded-ui border border-border bg-card">
            <li
              v-for="track in fileData.subtitles"
              :key="track.id"
              data-subtitle-track-row
              class="px-3.5 py-2.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
            >
              <div class="min-w-0 flex-1 space-y-1">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="font-mono text-xs font-semibold text-fg uppercase">
                    {{ track.language }}
                  </span>
                  <span class="rounded-chip border border-border bg-obi px-1.5 py-0.5 font-mono text-[10px] uppercase text-fg">
                    {{ track.format }}
                  </span>
                  <span class="rounded-chip border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted">
                    {{ sourceBadgeLabel(track.source) }}
                  </span>
                  <span
                    v-if="track.forced"
                    class="rounded-chip border border-info/40 bg-info-soft px-1.5 py-0.5 font-mono text-[10px] text-info"
                  >
                    Forced
                  </span>
                  <span
                    v-if="track.hearing_impaired"
                    class="rounded-chip border border-border bg-obi px-1.5 py-0.5 font-mono text-[10px] text-fg"
                  >
                    HI
                  </span>
                  <span
                    v-if="track.timing_synced"
                    class="inline-flex items-center gap-1 rounded-chip border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok"
                  >
                    <CheckCircle2 class="h-2.5 w-2.5" />
                    Synced
                  </span>
                  <span
                    v-if="track.match_score != null"
                    class="font-mono text-[10px] tabular-nums text-muted"
                  >
                    Score {{ track.match_score }}
                  </span>
                  <span
                    v-if="track.provider_type"
                    class="rounded-chip border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted"
                  >
                    {{ SUBTITLE_PROVIDER_LABELS[track.provider_type] ?? track.provider_type }}
                  </span>
                </div>
                <div
                  v-if="track.relative_path"
                  class="font-mono text-[11px] text-muted break-all"
                >
                  {{ track.relative_path }}
                </div>
              </div>

              <div
                v-if="canManage && track.source !== 'embedded'"
                class="flex flex-wrap items-center gap-1.5 shrink-0"
              >
                <button
                  type="button"
                  data-subtitle-sync-btn
                  class="btn btn-sm"
                  :disabled="mutationsDisabled"
                  :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : 'Synchronize subtitle timing'"
                  @click="handleSync(track)"
                >
                  <Loader2 v-if="busyAction === `sync-${track.id}`" class="h-3.5 w-3.5 animate-spin" />
                  <RefreshCw v-else class="h-3.5 w-3.5" />
                  <span>Sync Timing</span>
                </button>
                <button
                  type="button"
                  data-subtitle-blocklist-btn
                  class="btn btn-sm"
                  :disabled="mutationsDisabled"
                  :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : 'Blocklist this subtitle and search for a replacement'"
                  @click="handleBlocklistReplace(track)"
                >
                  <Loader2 v-if="busyAction === `blocklist-${track.id}`" class="h-3.5 w-3.5 animate-spin" />
                  <ShieldAlert v-else class="h-3.5 w-3.5 text-warn" />
                  <span>Blocklist &amp; Replace</span>
                </button>
                <button
                  type="button"
                  data-subtitle-delete-btn
                  class="btn btn-sm text-err hover:border-err/40 hover:bg-err-soft"
                  :disabled="mutationsDisabled"
                  :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : 'Delete subtitle file'"
                  aria-label="Delete subtitle"
                  @click="handleDelete(track)"
                >
                  <Loader2 v-if="busyAction === `delete-${track.id}`" class="h-3.5 w-3.5 animate-spin" />
                  <Trash2 v-else class="h-3.5 w-3.5" />
                </button>
              </div>
            </li>
          </ul>
        </section>

        <!-- Section C: Interactive Provider Search -->
        <section v-if="canManage" class="space-y-2.5 border-t border-border pt-4">
          <h3 class="micro-label">Interactive Search</h3>

          <div class="flex flex-wrap items-center gap-2">
            <select
              v-model="searchLang"
              data-subtitle-search-lang
              aria-label="Search subtitle language"
              class="field h-9 w-auto max-w-full min-w-0 text-base sm:text-sm"
            >
              <option value="">All Profile Languages</option>
              <option v-for="lang in COMMON_SUBTITLE_LANGUAGES" :key="lang.code" :value="lang.code">
                {{ lang.label }}
              </option>
            </select>

            <label class="inline-flex items-center gap-1.5 text-xs text-fg cursor-pointer select-none">
              <input v-model="searchForced" type="checkbox" class="accent-[var(--accent)]" />
              <span>Forced</span>
            </label>

            <button
              type="button"
              data-subtitle-search-btn
              class="btn btn-primary btn-sm"
              :disabled="searching"
              @click="runSearch"
            >
              <Loader2 v-if="searching" class="h-3.5 w-3.5 animate-spin" />
              <Search v-else class="h-3.5 w-3.5" />
              <span>Search Providers</span>
            </button>
          </div>

          <div
            v-if="searchError"
            role="alert"
            class="rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
          >
            {{ searchError }}
          </div>

          <div
            v-else-if="hasSearched && !searching && candidates.length === 0"
            class="rounded-ui border border-dashed border-border bg-card px-3.5 py-4 text-center text-xs text-muted"
          >
            No matching subtitle candidates found.
          </div>

          <ul
            v-else-if="candidates.length > 0"
            class="divide-y divide-border rounded-ui border border-border bg-card max-h-64 overflow-y-auto"
          >
            <li
              v-for="c in candidates"
              :key="`${c.provider_type}-${c.provider_sub_id}`"
              data-subtitle-candidate-row
              class="px-3.5 py-2.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0"
            >
              <div class="min-w-0 flex-1 space-y-1">
                <div class="text-xs font-medium text-fg break-all">
                  {{ c.release_name }}
                </div>
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="rounded-chip border border-border bg-bg px-1.5 py-0.5 font-mono text-[10px] text-muted">
                    {{ SUBTITLE_PROVIDER_LABELS[c.provider_type] ?? c.provider_type }}
                  </span>
                  <span class="font-mono text-[10px] uppercase font-semibold text-fg">
                    {{ c.language }}
                  </span>
                  <span class="rounded-chip border border-border bg-obi px-1.5 py-0.5 font-mono text-[10px] uppercase text-fg">
                    {{ c.format }}
                  </span>
                  <span
                    class="rounded-chip border px-1.5 py-0.5 font-mono text-[10px] tabular-nums"
                    :class="
                      c.meets_threshold
                        ? 'border-ok/40 bg-ok-soft text-ok'
                        : 'border-warn/40 bg-warn-soft text-warn'
                    "
                  >
                    Score {{ c.score }}
                  </span>
                  <span
                    v-if="c.moviehash_match"
                    class="rounded-chip border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok"
                  >
                    Hash Match
                  </span>
                  <span
                    v-if="c.forced"
                    class="rounded-chip border border-info/40 bg-info-soft px-1.5 py-0.5 font-mono text-[10px] text-info"
                  >
                    Forced
                  </span>
                  <span
                    v-if="c.hearing_impaired"
                    class="rounded-chip border border-border bg-obi px-1.5 py-0.5 font-mono text-[10px] text-fg"
                  >
                    HI
                  </span>
                </div>
              </div>

              <button
                type="button"
                data-subtitle-download-btn
                class="btn btn-sm shrink-0"
                :disabled="mutationsDisabled"
                :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : 'Download subtitle'"
                @click="handleDownload(c)"
              >
                <Loader2
                  v-if="busyAction === `dl-${c.provider_type}-${c.provider_sub_id}`"
                  class="h-3.5 w-3.5 animate-spin"
                />
                <Download v-else class="h-3.5 w-3.5" />
                <span>Download</span>
              </button>
            </li>
          </ul>
        </section>

        <!-- Section D: Manual Upload -->
        <section v-if="canManage" class="space-y-2.5 border-t border-border pt-4">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <h3 class="micro-label">Manual Upload (.srt, .ass, .vtt · max 2 MiB)</h3>
          </div>

          <div
            v-if="uploadError"
            data-subtitle-upload-error
            role="alert"
            class="flex items-start gap-2 rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
          >
            <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
            <span>{{ uploadError }}</span>
          </div>

          <div class="flex flex-wrap items-center gap-2">
            <select
              v-model="uploadLang"
              data-subtitle-upload-lang
              aria-label="Upload subtitle language"
              class="field h-9 w-auto max-w-full min-w-0 text-base sm:text-sm"
            >
              <option v-for="lang in COMMON_SUBTITLE_LANGUAGES" :key="lang.code" :value="lang.code">
                {{ lang.label }}
              </option>
            </select>

            <label class="inline-flex items-center gap-1.5 text-xs text-fg cursor-pointer select-none">
              <input v-model="uploadForced" type="checkbox" class="accent-[var(--accent)]" />
              <span>Forced</span>
            </label>

            <label class="inline-flex items-center gap-1.5 text-xs text-fg cursor-pointer select-none">
              <input v-model="uploadHi" type="checkbox" class="accent-[var(--accent)]" />
              <span>HI</span>
            </label>

            <input
              ref="uploadInputRef"
              data-subtitle-upload-input
              type="file"
              accept=".srt,.ass,.vtt"
              aria-label="Choose subtitle file"
              class="min-w-0 max-w-full text-base sm:text-xs text-fg file:mr-2 file:rounded-ui file:border file:border-border file:bg-card file:px-2.5 file:py-1 file:text-xs file:font-medium file:text-fg hover:file:bg-chip"
              @change="handleFileSelect"
            />

            <button
              type="button"
              data-subtitle-upload-btn
              class="btn btn-primary btn-sm"
              :disabled="readOnlyMode || !selectedFile || !uploadFormat || uploading"
              :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : 'Upload subtitle file'"
              @click="handleUpload"
            >
              <Loader2 v-if="uploading" class="h-3.5 w-3.5 animate-spin" />
              <Upload v-else class="h-3.5 w-3.5" />
              <span>Upload Subtitle</span>
            </button>
          </div>
        </section>
      </template>
    </div>

    <template #footer>
      <div class="flex items-center justify-end">
        <button type="button" class="btn btn-sm" @click="emit('close')">Close</button>
      </div>
    </template>
  </ArchitecturalModal>
</template>

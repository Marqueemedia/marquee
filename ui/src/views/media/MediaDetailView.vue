<script setup lang="ts">
import { computed, onUnmounted, reactive, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  FolderInput,
  History,
  Loader2,
  Search,
  Sparkles,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import EditMediaDrawer from '@/components/media/EditMediaDrawer.vue';
import InteractiveReleasePickerModal from '@/components/media/InteractiveReleasePickerModal.vue';
import MediaHero from '@/components/media/MediaHero.vue';
import MediaMetadataRail from '@/components/media/MediaMetadataRail.vue';
import MoveTargetModal from '@/components/media/MoveTargetModal.vue';
import OrganizeRenameDrawer from '@/components/media/OrganizeRenameDrawer.vue';
import OwnedFilesLedger from '@/components/media/OwnedFilesLedger.vue';
import SeasonEpisodeAccordion from '@/components/media/SeasonEpisodeAccordion.vue';
import VersionTargetStrip from '@/components/media/VersionTargetStrip.vue';
import type { LifecycleTone } from '@/components/primitives/types';
import {
  automaticSearch,
  cancelDelayedGrab,
  getQueue,
  grabDelayedNow,
  listDelayedGrabs,
  listHistory,
  removeQueueItem,
  type ActivityHistoryResponse,
  type PendingDelayedGrabResponse,
  type QueueEntryResponse,
} from '@/api/acquisition';
import {
  deleteMedia,
  getMedia,
  lookupMedia,
  refreshMediaMetadata,
  rematchMediaItem,
  rescanMedia,
  type EpisodeResponse,
  type MediaItemDetailResponse,
  type MediaLookupResult,
} from '@/api/media';
import { getMediaManagementConfig, importFile, type ImportModeDto } from '@/api/mediaManagement';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import type { RoutingSuggestionResponse } from '@/api/routing';
import { listTags, type TagResponse } from '@/api/tags';
import {
  deleteTarget,
  getTarget,
  listTargets,
  updateTarget,
  type VersionTargetDetailResponse,
} from '@/api/targets';
import { useSseEvent } from '@/composables/useSseEvent';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatDateTime } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';

const props = defineProps<{
  id: string;
}>();

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const jobsStore = useJobsStore();
const shell = useShellStore();

const loading = ref(true);
const error = ref('');
const media = ref<MediaItemDetailResponse | null>(null);
const targets = ref<VersionTargetDetailResponse[]>([]);
const activeTargetId = ref<string | null>(null);
const profiles = ref<QualityProfileResponse[]>([]);
const tags = ref<TagResponse[]>([]);
const readOnlyMode = ref(false);
const recycleBinPath = ref<string | null>(null);

const busyAction = ref<string | null>(null);
const banner = ref<{ tone: 'ok' | 'warn' | 'err'; text: string } | null>(null);

// Drawers & Modals
const releasePickerOpen = ref(false);
const releasePickerScope = ref<{
  targetId: string | null;
  season: number | null;
  episode: number | null;
  label: string | null;
}>({ targetId: null, season: null, episode: null, label: null });

const organizeOpen = ref(false);
const organizeTargetIds = ref<string[]>([]);
const editDrawerOpen = ref(false);
const seasonAccordionRef = ref<InstanceType<typeof SeasonEpisodeAccordion> | null>(null);

// Fix Match (Re-identify) modal
const fixMatchOpen = ref(false);
const fixMatchQuery = ref('');
const fixMatchSearching = ref(false);
const fixMatchApplying = ref<number | null>(null);
const fixMatchResults = ref<MediaLookupResult[]>([]);
const fixMatchError = ref('');

// Per-item activity history (MDR-010)
const itemHistory = ref<ActivityHistoryResponse[]>([]);
const itemHistoryTotal = ref(0);
const itemHistoryHasMore = ref(false);
const itemHistoryPage = ref(1);
const loadingMoreHistory = ref(false);

// Live queue & delayed grabs for this item (Spec Gap #1)
const itemQueueEntries = ref<QueueEntryResponse[]>([]);
const itemDelayedGrabs = ref<PendingDelayedGrabResponse[]>([]);

// Inline background job progress strip (Spec Gap #2)
const itemTrackedJobIds = ref<string[]>([]);

// Inline Manual Import modal (Spec Gap #3)
const manualImportOpen = ref(false);
const manualImportTargetId = ref<string | null>(null);
const manualImportForm = reactive({
  source_path: '',
  mode: 'auto' as ImportModeDto,
  replace_existing: false,
  episode_ids: [] as string[],
});
const manualImportSubmitting = ref(false);
const manualImportError = ref('');

// Delete title / library copy
const deleteMediaOpen = ref(false);
const deleteMediaScope = ref<'active_target' | 'all_libraries'>('all_libraries');
const deleteMediaFiles = ref(false);
const deleteMediaExclusion = ref(false);
const deletingMedia = ref(false);
const deleteMediaError = ref<string | null>(null);

// Delete individual version target (when 2+ versions exist)
const removeTargetId = ref<string | null>(null);
const removeTargetDeleteFiles = ref(false);
const removingTarget = ref(false);
const removeError = ref<string | null>(null);

const canManage = computed(() => auth.hasPermission('library.manage'));
const canDelete = computed(() => auth.hasPermission('library.delete'));
const canGrab = computed(() => auth.hasPermission('queue.manage'));
const canViewQueue = computed(() => auth.hasPermission('queue.view'));
const effectiveReadOnly = computed(() => auth.readOnlyMode || readOnlyMode.value);
const effectiveRecycleBinPath = computed(() => recycleBinPath.value ?? auth.recycleBinPath);

// Move Target modal & non-blocking routing suggestion banner
const moveModalOpen = ref(false);
const moveTargetId = ref<string | null>(null);
const moveInitialSuggestion = ref<RoutingSuggestionResponse | null>(null);
const pendingSuggestion = ref<{ targetId: string; suggestion: RoutingSuggestionResponse } | null>(null);
const pinningSuggestion = ref(false);

const moveTargetObj = computed(
  () => targets.value.find((t) => String(t.summary.id) === moveTargetId.value) ?? null,
);

function openMoveModal(targetId: string, suggestion: RoutingSuggestionResponse | null = null): void {
  moveTargetId.value = targetId;
  moveInitialSuggestion.value = suggestion;
  moveModalOpen.value = true;
}

function trackItemJob(jobId: string, kind: string): void {
  jobsStore.track(jobId, kind);
  if (!itemTrackedJobIds.value.includes(jobId)) {
    itemTrackedJobIds.value = [...itemTrackedJobIds.value, jobId];
  }
}

const activeItemJobs = computed(() =>
  itemTrackedJobIds.value
    .map((id) => jobsStore.jobs[id])
    .filter((j): j is NonNullable<typeof j> => Boolean(j) && (j.state === 'running' || j.state === 'failed')),
);

function handleRoutingSuggestion(payload: { targetId: string; suggestion: RoutingSuggestionResponse }): void {
  if (payload.suggestion.auto_move_job_id) {
    const jobId = String(payload.suggestion.auto_move_job_id);
    trackItemJob(jobId, 'target_move');
    pendingSuggestion.value = null;
    banner.value = {
      tone: 'ok',
      text: `Routing rule "${payload.suggestion.matched_rule_name}" automatically queued move to ${payload.suggestion.dest_library_name} (job #${jobId}).`,
    };
    return;
  }
  pendingSuggestion.value = payload;
}

async function dismissAndPinSuggestion(): Promise<void> {
  if (!pendingSuggestion.value) return;
  const { targetId } = pendingSuggestion.value;
  pinningSuggestion.value = true;
  try {
    await updateTarget(targetId, { routing_mode: 'pinned' });
    pendingSuggestion.value = null;
    banner.value = { tone: 'ok', text: 'Target pinned to its current library.' };
    await loadAll(targetId);
  } catch (err) {
    banner.value = {
      tone: 'err',
      text: err instanceof ApiClientError ? err.message : 'Failed to pin target.',
    };
  } finally {
    pinningSuggestion.value = false;
  }
}

function handleMoveQueued(jobId: string): void {
  pendingSuggestion.value = null;
  trackItemJob(jobId, 'target_move');
  banner.value = { tone: 'ok', text: `Version move queued (job #${jobId}).` };
}

function selectActiveTarget(id: string): void {
  activeTargetId.value = id;
  if (String(route.query.target ?? '') !== id) {
    void router.replace({ query: { ...route.query, target: id } });
  }
}

const allItemEpisodes = computed<EpisodeResponse[]>(() => {
  if (!media.value) return [];
  const list: EpisodeResponse[] = [];
  for (const s of media.value.seasons) {
    for (const ep of s.episodes) list.push(ep);
  }
  return list;
});

const releasePickerScopeEpisodeIds = computed<string[]>(() => {
  if (!media.value || media.value.media_type === 'movie') return [];
  const { season, episode } = releasePickerScope.value;
  if (season === null) return [];
  const matchingSeason = media.value.seasons.find((s) => s.season_number === season);
  if (!matchingSeason) return [];
  if (episode !== null) {
    const ep = matchingSeason.episodes.find((e) => e.episode_number === episode);
    return ep ? [String(ep.id)] : [];
  }
  return matchingSeason.episodes.map((e) => String(e.id));
});

const activeTarget = computed(
  () =>
    targets.value.find((t) => String(t.summary.id) === activeTargetId.value) ??
    targets.value[0] ??
    null,
);

const sourceLibrary = computed(() => {
  const libId = activeTarget.value?.summary.library_id;
  if (!libId) return null;
  return shell.libraries.find((l) => String(l.id) === String(libId)) ?? null;
});

function libraryNameForId(libraryId: string | number): string {
  return shell.libraries.find((l) => String(l.id) === String(libraryId))?.name ?? `Library #${libraryId}`;
}

const lifecycleSummary = computed<{ tone: LifecycleTone; label: string }>(() => {
  if (targets.value.length === 0) return { tone: 'muted', label: 'No Target' };
  const monitored = targets.value.filter((t) => t.summary.monitored);
  if (monitored.length === 0) return { tone: 'muted', label: 'Unmonitored' };
  if (monitored.every((t) => t.summary.cutoff_met)) return { tone: 'ok', label: 'Cutoff Met' };
  if (
    media.value &&
    media.value.media_type !== 'movie' &&
    monitored.some((t) => (t.summary.missing_monitored_count ?? 0) > 0)
  ) {
    return { tone: 'err', label: 'Missing' };
  }
  if (monitored.some((t) => t.summary.file_count > 0)) return { tone: 'warn', label: 'Upgrade Wanted' };
  return { tone: 'err', label: 'Missing' };
});

function updateTopbarBreadcrumb(): void {
  if (!media.value) return;
  const section =
    sourceLibrary.value?.name ??
    (media.value.media_type === 'movie'
      ? 'Movies'
      : media.value.media_type === 'anime'
        ? 'Anime'
        : 'TV Shows');
  shell.setPageContext({ section, title: media.value.title }, route.path);
}

let abortController: AbortController | null = null;

async function loadAll(preferredTargetId?: string): Promise<void> {
  if (abortController) abortController.abort();
  abortController = new AbortController();
  const signal = abortController.signal;

  loading.value = !media.value;
  error.value = '';
  try {
    const [item, targetPage] = await Promise.all([
      getMedia(props.id, signal),
      listTargets({ media_item_id: props.id, page: 1, page_size: 100 }, signal),
    ]);
    media.value = item;

    const detailResults = await Promise.all(
      targetPage.items.map((summary) => getTarget(String(summary.id), signal)),
    );
    targets.value = detailResults;

    // Pick active target: explicit arg -> current active tab -> query ?target= -> first (MDR-007)
    const queryTarget = route.query.target ? String(route.query.target) : null;
    const candidate = preferredTargetId ?? activeTargetId.value ?? queryTarget;
    if (candidate && detailResults.some((t) => String(t.summary.id) === candidate)) {
      activeTargetId.value = candidate;
    } else {
      activeTargetId.value = detailResults[0] ? String(detailResults[0].summary.id) : null;
    }

    updateTopbarBreadcrumb();
  } catch (err) {
    if ((err as { name?: string })?.name === 'AbortError') return;
    error.value = err instanceof ApiClientError ? err.message : 'Unable to load media item.';
  } finally {
    loading.value = false;
  }
}

async function loadItemHistory(page = 1, append = false): Promise<void> {
  if (!canViewQueue.value) {
    itemHistory.value = [];
    itemHistoryTotal.value = 0;
    itemHistoryHasMore.value = false;
    return;
  }
  if (append) loadingMoreHistory.value = true;
  try {
    const res = await listHistory({ media_item_id: props.id, page, page_size: 25 });
    itemHistory.value = append ? [...itemHistory.value, ...res.items] : res.items;
    itemHistoryTotal.value = res.total;
    itemHistoryHasMore.value = res.has_more;
    itemHistoryPage.value = page;
  } catch {
    if (!append) {
      itemHistory.value = [];
      itemHistoryTotal.value = 0;
      itemHistoryHasMore.value = false;
    }
  } finally {
    loadingMoreHistory.value = false;
  }
}

async function loadItemQueue(): Promise<void> {
  if (!canViewQueue.value) {
    itemQueueEntries.value = [];
    itemDelayedGrabs.value = [];
    return;
  }
  const [queueRes, delayedRes] = await Promise.allSettled([
    getQueue(),
    listDelayedGrabs({ media_item_id: props.id, page: 1, page_size: 50 }),
  ]);
  if (queueRes.status === 'fulfilled') {
    itemQueueEntries.value = queueRes.value.filter(
      (entry) =>
        entry.tracked_download?.media_item_id &&
        String(entry.tracked_download.media_item_id) === String(props.id),
    );
  }
  if (delayedRes.status === 'fulfilled') {
    itemDelayedGrabs.value = delayedRes.value.items;
  }
}

async function loadAuxiliary(): Promise<void> {
  const [profilesRes, tagsRes, mmRes] = await Promise.allSettled([
    listQualityProfiles(),
    listTags(),
    auth.hasPermission('system.settings') ? getMediaManagementConfig() : Promise.reject(new Error('no-perm')),
  ]);
  if (profilesRes.status === 'fulfilled') profiles.value = profilesRes.value;
  if (tagsRes.status === 'fulfilled') tags.value = tagsRes.value;
  if (mmRes.status === 'fulfilled') {
    readOnlyMode.value = Boolean(mmRes.value.read_only_mode);
    recycleBinPath.value = mmRes.value.recycle_bin_path ?? null;
  }
  await Promise.all([loadItemHistory(1, false), loadItemQueue()]);
}

watch(
  () => props.id,
  () => {
    media.value = null;
    targets.value = [];
    activeTargetId.value = null;
    banner.value = null;
    pendingSuggestion.value = null;
    releasePickerOpen.value = false;
    organizeOpen.value = false;
    editDrawerOpen.value = false;
    fixMatchOpen.value = false;
    moveModalOpen.value = false;
    deleteMediaOpen.value = false;
    removeTargetId.value = null;
    manualImportOpen.value = false;
    itemHistory.value = [];
    itemHistoryTotal.value = 0;
    itemHistoryHasMore.value = false;
    itemHistoryPage.value = 1;
    itemQueueEntries.value = [];
    itemDelayedGrabs.value = [];
    itemTrackedJobIds.value = [];
    void loadAll();
    void loadAuxiliary();
  },
  { immediate: true },
);

watch(
  () => route.query.target,
  (next) => {
    const q = next ? String(next) : null;
    if (q && targets.value.some((t) => String(t.summary.id) === q)) {
      activeTargetId.value = q;
    }
  },
);

watch(sourceLibrary, () => {
  updateTopbarBreadcrumb();
});

onUnmounted(() => {
  if (abortController) abortController.abort();
  shell.setPageContext(null);
});

// Live SSE refresh for this item
useSseEvent('media.updated', (ev) => {
  if (deletingMedia.value || ev.reason === 'media.deleted') return;
  if (!ev.media_item_id || String(ev.media_item_id) === String(props.id)) {
    void loadAll();
    void loadItemHistory(1, false);
    void loadItemQueue();
  }
});
useSseEvent('download.imported', () => {
  void loadAll();
  void loadItemHistory(1, false);
  void loadItemQueue();
});
useSseEvent('job.completed', (ev) => {
  if (itemTrackedJobIds.value.includes(String(ev.job_id))) {
    void loadAll();
    void loadItemHistory(1, false);
  }
});

// ── Actions ───────────────────────────────────────────────────────────────

async function handleAutoSearch(scope?: { targetId: string; season?: number; episode?: number }): Promise<void> {
  const targetId = scope?.targetId ?? activeTargetId.value;
  if (!targetId || !canManage.value || !canGrab.value) return;
  const targetObj = targets.value.find((t) => String(t.summary.id) === targetId);
  if (targetObj && !targetObj.summary.quality_profile_id) {
    banner.value = {
      tone: 'warn',
      text: 'Assign a quality profile to this version before running Auto Search.',
    };
    return;
  }
  busyAction.value = 'autoSearch';
  banner.value = null;
  try {
    const res = await automaticSearch({
      version_target_id: targetId,
      season: scope?.season ?? undefined,
      episode: scope?.episode ?? undefined,
    });
    const accepted = res.releases.filter((r) => r.accepted).length;
    const grabbed = res.grabbed ?? 0;
    const delayed = res.delayed ?? 0;
    const grabErrors = res.grab_errors ?? [];
    const indexerErrors = res.indexer_errors ?? [];

    if (res.indexers_queried === 0) {
      banner.value = {
        tone: 'warn',
        text: 'No eligible indexers were queried (check enabled indexers, tags, or backoff).',
      };
    } else {
      const parts = [
        `Searched ${res.indexers_queried} indexer(s): ${accepted} acceptable of ${res.releases.length} release(s).`,
      ];
      if (grabbed > 0) parts.push(`Grabbed ${grabbed}.`);
      if (delayed > 0) parts.push(`Queued ${delayed} (delayed).`);
      if (grabErrors.length > 0) {
        parts.push(`Grab failed: ${grabErrors.join('; ')}.`);
      }
      if (indexerErrors.length > 0) {
        parts.push(`${indexerErrors.length} indexer warning(s): ${indexerErrors.join('; ')}.`);
      }

      const tone: 'ok' | 'warn' | 'err' =
        grabErrors.length > 0 && grabbed === 0 && delayed === 0
          ? 'err'
          : grabErrors.length > 0 || indexerErrors.length > 0
            ? 'warn'
            : 'ok';
      banner.value = { tone, text: parts.join(' ') };
    }

    if (grabbed > 0 || delayed > 0) {
      void loadAuxiliary();
    }
  } catch (err) {
    banner.value = {
      tone: 'err',
      text: err instanceof ApiClientError ? err.message : 'Automatic search failed.',
    };
  } finally {
    busyAction.value = null;
  }
}

function openInteractiveSearch(scope?: {
  targetId: string;
  season?: number;
  episode?: number;
  label?: string;
}): void {
  const targetId = scope?.targetId ?? activeTargetId.value;
  if (!targetId) return;
  const targetObj = targets.value.find((t) => String(t.summary.id) === targetId);
  releasePickerScope.value = {
    targetId,
    season: scope?.season ?? null,
    episode: scope?.episode ?? null,
    label: scope?.label ?? targetObj?.summary.label ?? null,
  };
  releasePickerOpen.value = true;
}

async function handleRescan(): Promise<void> {
  if (!canManage.value) return;
  busyAction.value = 'rescan';
  banner.value = null;
  try {
    const res = await rescanMedia(props.id);
    trackItemJob(String(res.job_id), res.kind ?? 'library_rescan');
    banner.value = {
      tone: 'ok',
      text: `Disk rescan queued (job #${res.job_id}).`,
    };
  } catch (err) {
    banner.value = {
      tone: 'err',
      text: err instanceof ApiClientError ? err.message : 'Failed to queue rescan.',
    };
  } finally {
    busyAction.value = null;
  }
}

async function handleRefreshMetadata(): Promise<void> {
  if (!canManage.value) return;
  busyAction.value = 'refreshMetadata';
  banner.value = null;
  try {
    const updated = await refreshMediaMetadata(props.id);
    media.value = updated;
    banner.value = { tone: 'ok', text: `Metadata refreshed from TMDB for "${updated.title}".` };
    await loadAll();
  } catch (err) {
    banner.value = {
      tone: 'err',
      text: err instanceof ApiClientError ? err.message : 'Failed to refresh metadata.',
    };
  } finally {
    busyAction.value = null;
  }
}

const currentTmdbId = computed<number | null>(() => {
  if (!media.value) return null;
  const provider = media.value.media_type === 'movie' ? 'tmdb_movie' : 'tmdb_tv';
  const raw = media.value.external_ids.find((e) => e.provider === provider)?.external_id;
  const n = raw ? Number(raw) : NaN;
  return Number.isInteger(n) && n > 0 ? n : null;
});

function isCurrentMatch(hit: MediaLookupResult): boolean {
  return Boolean(hit.tmdb_id && currentTmdbId.value && hit.tmdb_id === currentTmdbId.value);
}

function isOtherLibraryItem(hit: MediaLookupResult): boolean {
  return Boolean(
    hit.local_media_item_id &&
      media.value &&
      String(hit.local_media_item_id) !== String(media.value.id),
  );
}

function openFixMatch(): void {
  if (!media.value) return;
  fixMatchQuery.value = media.value.title;
  fixMatchResults.value = [];
  fixMatchError.value = '';
  fixMatchOpen.value = true;
  void runFixMatchSearch();
}

async function runFixMatchSearch(): Promise<void> {
  const raw = fixMatchQuery.value.trim();
  if (!media.value || !raw) return;
  fixMatchSearching.value = true;
  fixMatchError.value = '';
  try {
    // Require explicit tmdb: prefix so numeric titles like "1917" or "300" search by title (MDR-003)
    const tmdbMatch = /^tmdb:(\d+)$/i.exec(raw);
    const imdbMatch = /^(tt\d{5,})$/i.exec(raw);
    const query: {
      media_type: MediaItemDetailResponse['media_type'];
      term?: string;
      tmdb_id?: number;
      imdb_id?: string;
    } = { media_type: media.value.media_type };
    if (tmdbMatch) {
      query.tmdb_id = Number(tmdbMatch[1]);
    } else if (imdbMatch) {
      query.imdb_id = imdbMatch[1].toLowerCase();
    } else {
      query.term = raw;
    }
    fixMatchResults.value = await lookupMedia(query);
  } catch (err) {
    fixMatchError.value = err instanceof ApiClientError ? err.message : 'TMDB lookup failed.';
  } finally {
    fixMatchSearching.value = false;
  }
}

async function applyFixMatch(hit: MediaLookupResult): Promise<void> {
  if (!hit.tmdb_id || fixMatchApplying.value !== null || isCurrentMatch(hit) || isOtherLibraryItem(hit)) {
    return;
  }
  fixMatchApplying.value = hit.tmdb_id;
  fixMatchError.value = '';
  try {
    const updated = await rematchMediaItem(props.id, { tmdb_id: hit.tmdb_id });
    media.value = updated;
    fixMatchOpen.value = false;
    banner.value = { tone: 'ok', text: `Re-matched to "${updated.title}" (TMDB #${hit.tmdb_id}).` };
    await loadAll();
  } catch (err) {
    fixMatchError.value = err instanceof ApiClientError ? err.message : 'Failed to re-match item.';
  } finally {
    fixMatchApplying.value = null;
  }
}

function openOrganize(targetId?: string): void {
  const ids = targetId
    ? [targetId]
    : targets.value.map((t) => String(t.summary.id));
  if (ids.length === 0) return;
  organizeTargetIds.value = ids;
  organizeOpen.value = true;
}

const totalMediaFilesCount = computed(() =>
  targets.value.reduce((acc, t) => acc + (t.summary.file_count || 0), 0),
);

const totalMediaSizeBytes = computed(() =>
  targets.value.reduce((acc, t) => acc + (t.summary.total_size_bytes || 0), 0),
);

const removingTargetObj = computed(
  () => targets.value.find((t) => String(t.summary.id) === removeTargetId.value) ?? null,
);

const deleteSelectedFilesCount = computed(() => {
  if (targets.value.length > 1 && deleteMediaScope.value === 'active_target') {
    return activeTarget.value?.summary.file_count ?? 0;
  }
  return totalMediaFilesCount.value;
});

watch(deleteSelectedFilesCount, (count) => {
  if (count === 0 && deleteMediaFiles.value) {
    deleteMediaFiles.value = false;
  }
});

function requestDeleteMedia(): void {
  if (!media.value) return;
  deleteMediaOpen.value = true;
  deleteMediaScope.value = targets.value.length > 1 ? 'active_target' : 'all_libraries';
  deleteMediaFiles.value = false;
  deleteMediaExclusion.value = false;
  deleteMediaError.value = null;
}

async function confirmDeleteMedia(): Promise<void> {
  if (!media.value) return;
  deletingMedia.value = true;
  deleteMediaError.value = null;
  const libId = sourceLibrary.value ? String(sourceLibrary.value.id) : null;
  const deleteDiskFiles = effectiveReadOnly.value ? false : deleteMediaFiles.value;
  try {
    if (targets.value.length > 1 && deleteMediaScope.value === 'active_target' && activeTarget.value) {
      await deleteTarget(String(activeTarget.value.summary.id), {
        deleteFiles: deleteDiskFiles,
      });
      deleteMediaOpen.value = false;
      activeTargetId.value = null;
      await loadAll();
      return;
    }
    await deleteMedia(String(media.value.id), {
      deleteFiles: deleteDiskFiles,
      addImportExclusion: deleteMediaExclusion.value,
    });
    deleteMediaOpen.value = false;
    await router.push(libId ? `/library/${libId}` : '/');
  } catch (err) {
    deleteMediaError.value =
      err instanceof ApiClientError ? err.message : 'Failed to delete title from library.';
  } finally {
    deletingMedia.value = false;
  }
}

function requestRemoveTarget(targetId?: string): void {
  const id = targetId ?? activeTargetId.value;
  if (!id || targets.value.length <= 1) return;
  removeTargetId.value = id;
  removeTargetDeleteFiles.value = false;
  removeError.value = null;
}

async function confirmRemoveTarget(): Promise<void> {
  if (!removeTargetId.value) return;
  removingTarget.value = true;
  removeError.value = null;
  try {
    await deleteTarget(removeTargetId.value, {
      deleteFiles: effectiveReadOnly.value ? false : removeTargetDeleteFiles.value,
    });
    removeTargetId.value = null;
    await loadAll();
  } catch (err) {
    removeError.value = err instanceof ApiClientError ? err.message : 'Failed to delete version.';
  } finally {
    removingTarget.value = false;
  }
}

async function handleGrabDelayedNow(delayedGrabId: string): Promise<void> {
  if (!canGrab.value) return;
  try {
    await grabDelayedNow(delayedGrabId);
    banner.value = { tone: 'ok', text: 'Delayed release sent to download client.' };
    await Promise.all([loadItemQueue(), loadItemHistory(1, false)]);
  } catch (err) {
    banner.value = {
      tone: 'err',
      text: err instanceof ApiClientError ? err.message : 'Failed to grab delayed release.',
    };
  }
}

async function handleCancelDelayedGrab(delayedGrabId: string): Promise<void> {
  if (!canGrab.value) return;
  try {
    await cancelDelayedGrab(delayedGrabId);
    banner.value = { tone: 'ok', text: 'Delayed grab cancelled.' };
    await loadItemQueue();
  } catch (err) {
    banner.value = {
      tone: 'err',
      text: err instanceof ApiClientError ? err.message : 'Failed to cancel delayed grab.',
    };
  }
}

async function handleRemoveQueueEntry(payload: {
  clientId: string;
  externalId: string;
  blocklist: boolean;
}): Promise<void> {
  if (!canGrab.value) return;
  try {
    await removeQueueItem(payload.clientId, payload.externalId, {
      blocklist: payload.blocklist,
    });
    banner.value = {
      tone: 'ok',
      text: payload.blocklist
        ? 'Removed from queue and added to blocklist.'
        : 'Removed from download queue.',
    };
    await Promise.all([loadItemQueue(), loadItemHistory(1, false)]);
  } catch (err) {
    banner.value = {
      tone: 'err',
      text: err instanceof ApiClientError ? err.message : 'Failed to remove queue item.',
    };
  }
}

function openManualImport(targetId: string): void {
  if (effectiveReadOnly.value) return;
  manualImportTargetId.value = targetId;
  manualImportForm.source_path = '';
  manualImportForm.mode = 'auto';
  manualImportForm.replace_existing = false;
  manualImportForm.episode_ids = [];
  manualImportError.value = '';
  manualImportOpen.value = true;
}

function toggleManualImportEpisode(epId: string): void {
  const idx = manualImportForm.episode_ids.indexOf(epId);
  if (idx >= 0) manualImportForm.episode_ids.splice(idx, 1);
  else manualImportForm.episode_ids.push(epId);
}

async function submitManualImport(): Promise<void> {
  if (!manualImportTargetId.value || !manualImportForm.source_path.trim()) {
    manualImportError.value = 'Enter the full source file path on disk.';
    return;
  }
  manualImportSubmitting.value = true;
  manualImportError.value = '';
  try {
    const res = await importFile({
      version_target_id: manualImportTargetId.value,
      source_path: manualImportForm.source_path.trim(),
      mode: manualImportForm.mode,
      replace_existing: manualImportForm.replace_existing,
      episode_ids:
        media.value?.media_type !== 'movie' && manualImportForm.episode_ids.length > 0
          ? manualImportForm.episode_ids
          : undefined,
    });
    manualImportOpen.value = false;
    banner.value = {
      tone: 'ok',
      text: `Imported file to ${res.destination_path}.`,
    };
    await Promise.all([loadAll(manualImportTargetId.value), loadItemHistory(1, false)]);
  } catch (err) {
    manualImportError.value =
      err instanceof ApiClientError ? err.message : 'Manual import failed.';
  } finally {
    manualImportSubmitting.value = false;
  }
}

function handleOrganizeApplied(jobIds?: string[]): void {
  if (jobIds) {
    for (const id of jobIds) trackItemJob(id, 'organize');
  }
  void loadAll();
}

function handleReleaseGrabbed(): void {
  void loadAll();
  void loadItemHistory(1, false);
  void loadItemQueue();
}

const organizeTargets = computed(() =>
  organizeTargetIds.value
    .map((id) => targets.value.find((item) => String(item.summary.id) === id))
    .filter((t): t is VersionTargetDetailResponse => Boolean(t))
    .map((t) => ({ id: String(t.summary.id), label: t.summary.label })),
);

const organizeSubtitle = computed(() => {
  const title = media.value?.title ?? '';
  if (organizeTargets.value.length > 1) {
    return title
      ? `${title} · All ${organizeTargets.value.length} versions`
      : `All ${organizeTargets.value.length} versions`;
  }
  const single = organizeTargets.value[0];
  if (!single) return title || null;
  return title ? `${title} · ${single.label}` : single.label;
});
</script>

<template>
  <div class="space-y-5 min-w-0">
    <!-- Loading -->
    <div
      v-if="loading"
      class="border border-border bg-card rounded-ui py-16 flex flex-col items-center justify-center gap-2 text-muted"
    >
      <Loader2 class="h-6 w-6 animate-spin text-accent" />
      <span class="font-mono text-xs">Loading media details…</span>
    </div>

    <!-- Error -->
    <div
      v-else-if="error"
      class="border border-err/40 bg-err-soft text-err rounded-ui p-4 flex items-center justify-between gap-3"
      role="alert"
    >
      <div class="flex items-center gap-2 text-sm">
        <AlertCircle class="h-4 w-4 shrink-0" />
        <span>{{ error }}</span>
      </div>
      <button type="button" class="btn btn-sm" @click="loadAll()">Retry</button>
    </div>

    <!-- Loaded Content -->
    <template v-else-if="media">
      <!-- Feedback Banner -->
      <div
        v-if="banner"
        class="flex items-center justify-between gap-2 px-3.5 py-2.5 border rounded-ui text-xs font-mono"
        :class="
          banner.tone === 'ok'
            ? 'border-ok/40 bg-ok-soft text-ok'
            : banner.tone === 'warn'
              ? 'border-warn/40 bg-warn-soft text-warn'
              : 'border-err/40 bg-err-soft text-err'
        "
        role="status"
      >
        <div class="flex items-center gap-2 min-w-0">
          <CheckCircle2 v-if="banner.tone === 'ok'" class="h-4 w-4 shrink-0" />
          <AlertTriangle v-else-if="banner.tone === 'warn'" class="h-4 w-4 shrink-0" />
          <AlertCircle v-else class="h-4 w-4 shrink-0" />
          <span class="break-words">{{ banner.text }}</span>
        </div>
        <button
          type="button"
          class="text-xs underline shrink-0 cursor-pointer"
          @click="banner = null"
        >
          Dismiss
        </button>
      </div>

      <!-- Inline Background Job Progress Strip (Spec Gap #2) -->
      <div
        v-if="activeItemJobs.length > 0"
        class="space-y-1.5"
        role="status"
      >
        <div
          v-for="job in activeItemJobs"
          :key="job.jobId"
          class="flex flex-wrap items-center justify-between gap-2 px-3.5 py-2 border rounded-ui text-xs font-mono"
          :class="
            job.state === 'failed'
              ? 'border-err/40 bg-err-soft text-err'
              : 'border-accent/40 bg-accent-soft text-accent'
          "
        >
          <div class="flex items-center gap-2 min-w-0">
            <Loader2 v-if="job.state === 'running'" class="h-3.5 w-3.5 animate-spin shrink-0" />
            <AlertCircle v-else class="h-3.5 w-3.5 shrink-0" />
            <span class="truncate">
              {{ job.kind }} #{{ job.jobId }}
              <template v-if="job.message"> · {{ job.message }}</template>
              <template v-else-if="job.state === 'failed' && job.error"> · {{ job.error }}</template>
            </span>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <span v-if="job.total > 0" class="tabular-nums">
              {{ job.current }} / {{ job.total }}
            </span>
            <button
              v-if="job.state === 'failed'"
              type="button"
              class="underline cursor-pointer"
              @click="itemTrackedJobIds = itemTrackedJobIds.filter((id) => id !== job.jobId)"
            >
              Dismiss
            </button>
          </div>
        </div>
      </div>

      <!-- Non-blocking Routing Suggestion Banner -->
      <div
        v-if="pendingSuggestion"
        class="flex flex-wrap items-center justify-between gap-2.5 px-3.5 py-2.5 border border-accent/40 bg-accent-soft text-fg rounded-ui text-xs"
        role="status"
      >
        <div class="flex items-center gap-2 min-w-0">
          <Sparkles class="h-4 w-4 text-accent shrink-0" />
          <span class="break-words">
            Matches routing rule <strong>"{{ pendingSuggestion.suggestion.matched_rule_name }}"</strong>
            → <strong>{{ pendingSuggestion.suggestion.dest_library_name }}</strong>.
          </span>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          <button
            v-if="canManage"
            type="button"
            class="btn btn-sm btn-primary"
            :title="effectiveReadOnly ? 'DB-only move in Read-Only Safe Mode' : undefined"
            @click="openMoveModal(pendingSuggestion.targetId, pendingSuggestion.suggestion)"
          >
            Move now
          </button>
          <button
            v-if="canManage"
            type="button"
            class="btn btn-sm"
            :disabled="pinningSuggestion"
            @click="dismissAndPinSuggestion"
          >
            Dismiss &amp; Pin
          </button>
          <button
            type="button"
            class="btn btn-sm"
            @click="pendingSuggestion = null"
          >
            Dismiss
          </button>
        </div>
      </div>

      <!-- 4.1 Hero Band & Action Bar -->
      <MediaHero
        :media="media"
        :library-id="sourceLibrary ? String(sourceLibrary.id) : null"
        :library-name="sourceLibrary?.name ?? null"
        :lifecycle-tone="lifecycleSummary.tone"
        :lifecycle-label="lifecycleSummary.label"
        :can-manage="canManage"
        :can-delete="canDelete"
        :can-grab="canGrab"
        :read-only-mode="effectiveReadOnly"
        :busy-action="busyAction"
        :has-active-target="Boolean(activeTarget)"
        :has-quality-profile="Boolean(activeTarget?.summary.quality_profile_id)"
        @auto-search="handleAutoSearch()"
        @interactive-search="openInteractiveSearch()"
        @rescan="handleRescan()"
        @refresh-metadata="handleRefreshMetadata()"
        @fix-match="openFixMatch()"
        @organize="openOrganize()"
        @edit="editDrawerOpen = true"
        @delete="requestDeleteMedia()"
      />

      <!-- 4.2 Two-Column Workspace (xl:grid-cols-12) -->
      <div class="grid grid-cols-1 xl:grid-cols-12 gap-5 items-start">
        <!-- Main Column (8 cols) -->
        <div class="xl:col-span-8 space-y-5 min-w-0">
          <VersionTargetStrip
            :media-item-id="String(media.id)"
            :media-type="media.media_type"
            :media-title="media.title"
            :targets="targets"
            :active-target-id="activeTargetId"
            :libraries="shell.libraries"
            :profiles="profiles"
            :tags="tags"
            :can-manage="canManage"
            :can-delete="canDelete"
            :can-grab="canGrab"
            :read-only-mode="effectiveReadOnly"
            :busy-action="busyAction"
            :queue-entries="itemQueueEntries"
            :delayed-grabs="itemDelayedGrabs"
            @update:active-target-id="selectActiveTarget"
            @changed="(id) => loadAll(id)"
            @auto-search-target="(tid) => handleAutoSearch({ targetId: tid })"
            @interactive-search-target="(tid) => openInteractiveSearch({ targetId: tid })"
            @organize-target="(tid) => openOrganize(tid)"
            @manual-import-target="(tid) => openManualImport(tid)"
            @move-target="(tid) => openMoveModal(tid)"
            @remove-target="(tid) => requestRemoveTarget(tid)"
            @grab-delayed-now="handleGrabDelayedNow"
            @cancel-delayed-grab="handleCancelDelayedGrab"
            @remove-queue-entry="handleRemoveQueueEntry"
            @routing-suggestion="handleRoutingSuggestion"
          >
            <template #files="{ target }">
              <OwnedFilesLedger
                v-if="media.media_type === 'movie'"
                :files="target.files"
                :can-manage="canManage"
                :can-delete="canDelete"
                :read-only-mode="effectiveReadOnly"
                :recycle-bin-path="effectiveRecycleBinPath"
                @deleted="loadAll(String(target.summary.id))"
              />
              <OwnedFilesLedger
                v-else-if="target.files.some((f) => f.episode_ids.length === 0)"
                :files="target.files.filter((f) => f.episode_ids.length === 0)"
                heading="UNMATCHED FILES"
                :can-manage="canManage"
                :can-delete="canDelete"
                :can-assign="canManage && media.seasons.some((s) => s.episodes.length > 0)"
                :read-only-mode="effectiveReadOnly"
                :recycle-bin-path="effectiveRecycleBinPath"
                @deleted="loadAll(String(target.summary.id))"
                @assign="(file) => seasonAccordionRef?.openMatchFile(file)"
              />
            </template>
          </VersionTargetStrip>

          <!-- Collapsible Seasons & Episodes (TV / Anime) -->
          <SeasonEpisodeAccordion
            v-if="media.media_type !== 'movie'"
            ref="seasonAccordionRef"
            :media-type="media.media_type"
            :seasons="media.seasons"
            :targets="targets"
            :active-target="activeTarget"
            :can-manage="canManage"
            :can-delete="canDelete"
            :can-grab="canGrab"
            :read-only-mode="effectiveReadOnly"
            :recycle-bin-path="effectiveRecycleBinPath"
            :busy-action="busyAction"
            :queue-entries="itemQueueEntries"
            :delayed-grabs="itemDelayedGrabs"
            @changed="loadAll()"
            @auto-search-scope="(scope) => handleAutoSearch(scope)"
            @interactive-search-scope="(scope) => openInteractiveSearch(scope)"
          />

          <!-- Per-Item Activity History (MDR-010: gated on queue.view + Load More) -->
          <section v-if="canViewQueue" class="border border-border bg-card rounded-ui overflow-hidden">
            <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2">
              <div class="flex items-center gap-2">
                <History class="h-3.5 w-3.5 text-accent" />
                <span class="micro-label">
                  ACTIVITY HISTORY ({{
                    itemHistoryTotal > itemHistory.length
                      ? `${itemHistory.length} / ${itemHistoryTotal}`
                      : itemHistory.length
                  }})
                </span>
              </div>
            </header>
            <div v-if="itemHistory.length === 0" class="px-4 py-6 text-center text-xs font-mono text-muted">
              No grabs, imports, or upgrades recorded for this title yet.
            </div>
            <template v-else>
              <ul class="divide-y divide-border">
                <li
                  v-for="ev in itemHistory"
                  :key="String(ev.id)"
                  class="px-4 py-2.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-xs"
                >
                  <div class="min-w-0 space-y-0.5">
                    <div class="flex flex-wrap items-center gap-2">
                      <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-obi text-fg rounded-chip">
                        {{ ev.event_type }}
                      </span>
                      <span v-if="ev.quality" class="font-mono text-[11px] text-accent">{{ ev.quality }}</span>
                      <span v-if="ev.indexer_name" class="font-mono text-[11px] text-muted">{{ ev.indexer_name }}</span>
                    </div>
                    <div class="font-mono text-[11px] text-fg break-all">{{ ev.source_title }}</div>
                  </div>
                  <span class="font-mono text-[11px] tabular-nums text-muted shrink-0">
                    {{ formatDateTime(ev.created_at) }}
                  </span>
                </li>
              </ul>
              <div
                v-if="itemHistoryHasMore"
                class="border-t border-border bg-obi/50 px-4 py-2 text-center"
              >
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="loadingMoreHistory"
                  @click="loadItemHistory(itemHistoryPage + 1, true)"
                >
                  <Loader2 v-if="loadingMoreHistory" class="h-3.5 w-3.5 animate-spin" />
                  <span>Load more</span>
                </button>
              </div>
            </template>
          </section>
        </div>

        <!-- Right Metadata Rail (4 cols) -->
        <div class="xl:col-span-4 min-w-0">
          <MediaMetadataRail
            :media="media"
            :targets="targets"
            :active-target="activeTarget"
            :recycle-bin-path="effectiveRecycleBinPath"
            :read-only-mode="effectiveReadOnly"
          />
        </div>
      </div>

      <!-- Interactive Release Picker Modal -->
      <InteractiveReleasePickerModal
        :open="releasePickerOpen"
        :target-id="releasePickerScope.targetId"
        :title="media.title"
        :media-type="media.media_type"
        :scope-label="releasePickerScope.label"
        :season="releasePickerScope.season"
        :episode="releasePickerScope.episode"
        :scope-episode-ids="releasePickerScopeEpisodeIds"
        :available-episodes="allItemEpisodes"
        :can-grab="canGrab"
        @close="releasePickerOpen = false"
        @grabbed="handleReleaseGrabbed"
      />

      <!-- Organize / Rename Drawer -->
      <OrganizeRenameDrawer
        :open="organizeOpen"
        :targets="organizeTargets"
        :media-item-id="String(media.id)"
        :subtitle="organizeSubtitle"
        :read-only-mode="effectiveReadOnly"
        @close="organizeOpen = false"
        @applied="handleOrganizeApplied"
      />

      <!-- Move Version Target Modal -->
      <MoveTargetModal
        :open="moveModalOpen"
        :media-title="media.title"
        :media-type="media.media_type"
        :target="moveTargetObj"
        :all-targets="targets"
        :libraries="shell.libraries"
        :can-delete="canDelete"
        :read-only-mode="effectiveReadOnly"
        :initial-suggestion="moveInitialSuggestion"
        @close="moveModalOpen = false"
        @queued="handleMoveQueued"
      />

      <!-- Edit Media Drawer -->
      <EditMediaDrawer
        :open="editDrawerOpen"
        :media="media"
        @close="editDrawerOpen = false"
        @saved="loadAll()"
      />

      <!-- Fix Match (Re-identify) Modal -->
      <ArchitecturalModal
        :open="fixMatchOpen"
        title="Fix Match (Identify via TMDB)"
        size="md"
        :busy="fixMatchApplying !== null"
        @close="fixMatchOpen = false"
      >
        <div class="space-y-3">
          <p v-if="fixMatchError" class="alert alert-err" role="alert">{{ fixMatchError }}</p>
          <form class="flex gap-2" @submit.prevent="runFixMatchSearch">
            <input
              v-model="fixMatchQuery"
              type="search"
              class="field text-base sm:text-sm flex-1"
              placeholder="Search TMDB title or paste tmdb:12345 / tt1234567…"
            />
            <button type="submit" class="btn btn-primary shrink-0" :disabled="fixMatchSearching">
              <Loader2 v-if="fixMatchSearching" class="h-3.5 w-3.5 animate-spin" />
              <Search v-else class="h-3.5 w-3.5" />
              <span>Search</span>
            </button>
          </form>

          <div
            v-if="fixMatchResults.length === 0 && !fixMatchSearching"
            class="py-8 text-center text-xs font-mono text-muted"
          >
            No matching titles found on TMDB.
          </div>
          <div v-else class="divide-y divide-border border border-border rounded-ui bg-bg max-h-80 overflow-y-auto">
            <div
              v-for="hit in fixMatchResults"
              :key="`${hit.tmdb_id}-${hit.title}`"
              class="p-2.5 flex items-center justify-between gap-3 text-xs"
            >
              <div class="flex items-center gap-2.5 min-w-0">
                <img
                  v-if="hit.poster_url"
                  :src="hit.poster_url"
                  :alt="hit.title"
                  loading="lazy"
                  decoding="async"
                  class="h-12 w-8 object-cover rounded-[2px] border border-border shrink-0"
                />
                <div class="min-w-0">
                  <div class="font-semibold text-fg truncate">
                    {{ hit.title }} <span v-if="hit.year" class="font-mono text-muted">({{ hit.year }})</span>
                  </div>
                  <div v-if="hit.tmdb_id" class="font-mono text-[10px] text-muted">TMDB #{{ hit.tmdb_id }}</div>
                  <div v-if="hit.overview" class="text-[11px] text-muted line-clamp-2">{{ hit.overview }}</div>
                </div>
              </div>
              <span
                v-if="isCurrentMatch(hit)"
                class="px-2 py-1 font-mono text-[10px] uppercase border border-ok/40 bg-ok-soft text-ok rounded-chip shrink-0"
              >
                Current
              </span>
              <span
                v-else-if="isOtherLibraryItem(hit)"
                class="px-2 py-1 font-mono text-[10px] uppercase border border-border bg-obi text-muted rounded-chip shrink-0"
                title="Another media item in your library already uses this TMDB ID"
              >
                In Library
              </span>
              <button
                v-else
                type="button"
                class="btn btn-sm btn-primary shrink-0"
                :disabled="!hit.tmdb_id || fixMatchApplying !== null"
                @click="applyFixMatch(hit)"
              >
                <Loader2 v-if="fixMatchApplying === hit.tmdb_id" class="h-3.5 w-3.5 animate-spin" />
                <span>Match</span>
              </button>
            </div>
          </div>
        </div>
      </ArchitecturalModal>

      <!-- Delete Title / Multi-Library Copy Confirmation -->
      <ConfirmModal
        :open="deleteMediaOpen"
        :title="
          targets.length > 1
            ? `Remove '${media.title}'`
            : `Delete '${media.title}' from Library`
        "
        :message="
          targets.length > 1
            ? `'${media.title}' has ${targets.length} version copies. Choose whether to remove only the active copy or delete the title from all libraries.`
            : `Remove '${media.title}' and its version target from Marquee?`
        "
        :confirm-label="
          targets.length > 1 && deleteMediaScope === 'active_target'
            ? 'Remove Copy'
            : 'Delete Title'
        "
        danger
        :busy="deletingMedia"
        :error="deleteMediaError"
        @close="deleteMediaOpen = false"
        @confirm="confirmDeleteMedia"
      >
        <div class="space-y-3 pt-1">
          <!-- Multi-Library Scope Selector -->
          <div v-if="targets.length > 1 && activeTarget" class="space-y-2">
            <label
              class="flex items-start gap-2.5 border p-2.5 rounded-ui text-xs cursor-pointer transition-colors"
              :class="
                deleteMediaScope === 'active_target'
                  ? 'border-accent bg-accent-soft text-fg'
                  : 'border-border bg-bg text-muted'
              "
            >
              <input
                v-model="deleteMediaScope"
                type="radio"
                value="active_target"
                class="mt-0.5 accent-[var(--accent)]"
              />
              <span class="min-w-0 flex-1">
                <span class="block font-semibold text-fg">
                  Remove from {{ libraryNameForId(activeTarget.summary.library_id) }} only
                </span>
                <span class="block font-mono text-[11px] text-muted">
                  Version "{{ activeTarget.summary.label }}" ·
                  {{ activeTarget.summary.file_count }}
                  {{ activeTarget.summary.file_count === 1 ? 'file' : 'files' }}
                  <template v-if="activeTarget.summary.total_size_bytes > 0">
                    · {{ formatBytes(activeTarget.summary.total_size_bytes) }}
                  </template>
                </span>
              </span>
            </label>

            <label
              class="flex items-start gap-2.5 border p-2.5 rounded-ui text-xs cursor-pointer transition-colors"
              :class="
                deleteMediaScope === 'all_libraries'
                  ? 'border-err/60 bg-err-soft text-fg'
                  : 'border-border bg-bg text-muted'
              "
            >
              <input
                v-model="deleteMediaScope"
                type="radio"
                value="all_libraries"
                class="mt-0.5 accent-[var(--accent)]"
              />
              <span class="min-w-0 flex-1">
                <span class="block font-semibold text-fg">
                  Delete title from all libraries ({{ targets.length }} versions)
                </span>
                <span class="mt-1 block space-y-0.5 font-mono text-[10px] text-muted">
                  <span
                    v-for="t in targets"
                    :key="String(t.summary.id)"
                    class="block truncate"
                  >
                    • {{ libraryNameForId(t.summary.library_id) }} — {{ t.summary.label }}
                    ({{ t.summary.file_count }} {{ t.summary.file_count === 1 ? 'file' : 'files' }})
                  </span>
                </span>
              </span>
            </label>
          </div>

          <div
            v-else-if="totalMediaFilesCount > 0"
            class="border border-border bg-bg px-3 py-2 font-mono text-[11px] text-muted tabular-nums rounded-ui"
          >
            {{ targets.length }} {{ targets.length === 1 ? 'version' : 'versions' }} ·
            {{ totalMediaFilesCount }} {{ totalMediaFilesCount === 1 ? 'file' : 'files' }}
            <span v-if="totalMediaSizeBytes > 0"> · {{ formatBytes(totalMediaSizeBytes) }}</span>
          </div>

          <label class="flex items-start gap-2 text-xs text-fg cursor-pointer">
            <input
              v-model="deleteMediaFiles"
              type="checkbox"
              class="mt-0.5 accent-[var(--accent)]"
              :disabled="effectiveReadOnly || deleteSelectedFilesCount === 0"
            />
            <span>
              {{
                targets.length > 1 && deleteMediaScope === 'active_target'
                  ? 'Delete media files for this copy from disk'
                  : 'Delete all media files from disk'
              }}
              <span class="block text-[11px] text-muted">
                {{
                  effectiveReadOnly
                    ? 'Disabled in Read-Only Safe Mode (files on disk will not be touched).'
                    : effectiveRecycleBinPath
                      ? `Files will be moved to the recycle bin (${effectiveRecycleBinPath}).`
                      : 'Files will be permanently deleted from disk. This cannot be undone.'
                }}
              </span>
            </span>
          </label>

          <label
            v-if="targets.length <= 1 || deleteMediaScope === 'all_libraries'"
            class="flex items-start gap-2 text-xs text-fg cursor-pointer"
          >
            <input
              v-model="deleteMediaExclusion"
              type="checkbox"
              class="mt-0.5 accent-[var(--accent)]"
            />
            <span>Add to import exclusion list (prevent automatic re-add from lists or scans)</span>
          </label>
        </div>
      </ConfirmModal>

      <!-- Delete Individual Version Confirmation -->
      <ConfirmModal
        :open="Boolean(removeTargetId)"
        :title="removingTargetObj ? `Delete Version '${removingTargetObj.summary.label}'` : 'Delete Version'"
        message="Remove this version target from Marquee? Other versions of this title will remain intact."
        confirm-label="Delete Version"
        danger
        :busy="removingTarget"
        :error="removeError"
        @close="removeTargetId = null"
        @confirm="confirmRemoveTarget"
      >
        <div class="space-y-2.5 pt-1">
          <div
            v-if="removingTargetObj && removingTargetObj.summary.file_count > 0"
            class="border border-border bg-bg px-3 py-2 font-mono text-[11px] text-muted tabular-nums rounded-ui"
          >
            {{ removingTargetObj.summary.file_count }}
            {{ removingTargetObj.summary.file_count === 1 ? 'file' : 'files' }}
            <span v-if="removingTargetObj.summary.total_size_bytes > 0">
              · {{ formatBytes(removingTargetObj.summary.total_size_bytes) }}
            </span>
          </div>

          <label class="flex items-start gap-2 text-xs text-fg cursor-pointer">
            <input
              v-model="removeTargetDeleteFiles"
              type="checkbox"
              class="mt-0.5 accent-[var(--accent)]"
              :disabled="effectiveReadOnly || (removingTargetObj?.summary.file_count ?? 0) === 0"
            />
            <span>
              Delete attached files for this version from disk
              <span class="block text-[11px] text-muted">
                {{
                  effectiveReadOnly
                    ? 'Disabled in Read-Only Safe Mode (files on disk will not be touched).'
                    : effectiveRecycleBinPath
                      ? `Files will be moved to the recycle bin (${effectiveRecycleBinPath}).`
                      : 'Files will be permanently deleted from disk. This cannot be undone.'
                }}
              </span>
            </span>
          </label>
        </div>
      </ConfirmModal>

      <!-- Inline Manual Import Modal (Spec Gap #3) -->
      <ArchitecturalModal
        :open="manualImportOpen"
        title="Manual File Import"
        :subtitle="media.title"
        size="md"
        :busy="manualImportSubmitting"
        @close="manualImportOpen = false"
      >
        <form class="space-y-3" @submit.prevent="submitManualImport">
          <p v-if="manualImportError" class="alert alert-err" role="alert">{{ manualImportError }}</p>

          <label class="block space-y-1">
            <span class="micro-label">Source File Path on Disk</span>
            <input
              v-model="manualImportForm.source_path"
              type="text"
              class="field font-mono text-base sm:text-sm"
              placeholder="/downloads/Movie.2024.2160p.mkv"
              required
            />
          </label>

          <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label class="block space-y-1">
              <span class="micro-label">Import Mode</span>
              <select v-model="manualImportForm.mode" class="field text-base sm:text-sm">
                <option value="auto">Auto (configured default)</option>
                <option value="hardlink">Hardlink</option>
                <option value="copy">Copy</option>
                <option value="move">Move</option>
              </select>
            </label>
            <label class="flex items-center gap-2 text-xs text-fg pt-5 cursor-pointer">
              <input
                v-model="manualImportForm.replace_existing"
                type="checkbox"
                class="accent-[var(--accent)]"
              />
              <span>Replace existing file(s)</span>
            </label>
          </div>

          <div v-if="media.media_type !== 'movie' && allItemEpisodes.length > 0" class="space-y-1.5">
            <span class="micro-label">Assign Episodes (optional)</span>
            <div class="max-h-40 overflow-y-auto border border-border rounded-ui bg-bg divide-y divide-border">
              <label
                v-for="ep in allItemEpisodes"
                :key="String(ep.id)"
                class="flex items-center gap-2 px-2.5 py-1.5 text-xs hover:bg-obi/40 cursor-pointer"
              >
                <input
                  type="checkbox"
                  class="accent-[var(--accent)]"
                  :checked="manualImportForm.episode_ids.includes(String(ep.id))"
                  @change="toggleManualImportEpisode(String(ep.id))"
                />
                <span class="font-mono text-muted shrink-0">
                  S{{ String(ep.season_number).padStart(2, '0') }}E{{ String(ep.episode_number).padStart(2, '0') }}
                </span>
                <span class="truncate text-fg">{{ ep.title || `Episode ${ep.episode_number}` }}</span>
              </label>
            </div>
          </div>

          <div class="flex items-center justify-end gap-2 pt-2 border-t border-border">
            <button
              type="button"
              class="btn"
              :disabled="manualImportSubmitting"
              @click="manualImportOpen = false"
            >
              Cancel
            </button>
            <button type="submit" class="btn btn-primary" :disabled="manualImportSubmitting">
              <Loader2 v-if="manualImportSubmitting" class="h-3.5 w-3.5 animate-spin" />
              <FolderInput v-else class="h-3.5 w-3.5" />
              <span>Import File</span>
            </button>
          </div>
        </form>
      </ArchitecturalModal>
    </template>
  </div>
</template>

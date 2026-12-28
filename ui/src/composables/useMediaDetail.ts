/**
 * Composable for `MediaDetailView.vue` data loading, active target selection, and SSE live updates.
 *
 * Fetches media detail, version targets, quality profiles, tags, item queue, delayed grabs, and
 * paginated activity history; derives RBAC capability flags and tracks active item background jobs.
 */
import { computed, onUnmounted, ref, watch, type Ref } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import type { LifecycleTone } from '@/components/primitives/types';
import {
  getQueue,
  listDelayedGrabs,
  listHistory,
  type ActivityHistoryResponse,
  type PendingDelayedGrabResponse,
  type QueueEntryResponse,
} from '@/api/acquisition';
import {
  getMedia,
  type EpisodeResponse,
  type MediaItemDetailResponse,
} from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { listTags, type TagResponse } from '@/api/tags';
import {
  getTarget,
  listTargets,
  type VersionTargetDetailResponse,
} from '@/api/targets';
import { useSseEvent } from '@/composables/useSseEvent';
import { isTargetUnaired, targetHasUpgradeableEpisode } from '@/lib/targetPresentation';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';

export function useMediaDetail(
  idRef: Ref<string>,
  opts: {
    isDeletingMedia: Ref<boolean>;
    onRouteReset: () => void;
  },
) {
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

  const itemHistory = ref<ActivityHistoryResponse[]>([]);
  const itemHistoryTotal = ref(0);
  const itemHistoryHasMore = ref(false);
  const itemHistoryPage = ref(1);
  const loadingMoreHistory = ref(false);

  const itemQueueEntries = ref<QueueEntryResponse[]>([]);
  const itemDelayedGrabs = ref<PendingDelayedGrabResponse[]>([]);
  const itemTrackedJobIds = ref<string[]>([]);

  const canManage = computed(() => auth.hasPermission('library.manage'));
  const canDelete = computed(() => auth.hasPermission('library.delete'));
  const canGrab = computed(() => auth.hasPermission('queue.manage'));
  const canViewQueue = computed(() => auth.hasPermission('queue.view'));
  const effectiveReadOnly = computed(() => auth.readOnlyMode);
  const effectiveRecycleBinPath = computed(() => auth.recycleBinPath);

  function trackItemJob(jobId: string, kind: string): void {
    if (!jobsStore.jobs[jobId]) {
      jobsStore.track(jobId, kind);
    }
    if (!itemTrackedJobIds.value.includes(jobId)) {
      itemTrackedJobIds.value = [...itemTrackedJobIds.value, jobId];
    }
  }

  function dismissTrackedJob(jobId: string): void {
    itemTrackedJobIds.value = itemTrackedJobIds.value.filter((id) => id !== jobId);
  }

  const activeItemJobs = computed(() =>
    itemTrackedJobIds.value
      .map((id) => jobsStore.jobs[id])
      .filter((j): j is NonNullable<typeof j> => Boolean(j) && (j.state === 'running' || j.state === 'failed')),
  );

  function selectActiveTarget(id: string): void {
    activeTargetId.value = id;
    if (String(route.query.target ?? '') !== id) {
      void router.replace({ query: { ...route.query, target: id } });
    }
  }

  function clearTargetQueryParam(): void {
    if (route.query.target !== undefined) {
      const nextQuery = { ...route.query };
      delete nextQuery.target;
      void router.replace({ query: nextQuery });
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
    const mediaType = media.value?.media_type ?? 'movie';
    if (monitored.every((t) => t.summary.cutoff_met)) return { tone: 'ok', label: 'Cutoff Met' };
    if (
      mediaType !== 'movie' &&
      monitored.some((t) => (t.summary.missing_monitored_count ?? 0) > 0)
    ) {
      return { tone: 'err', label: 'Missing' };
    }
    const needsUpgrade = monitored.some((t) => {
      const s = t.summary;
      if (s.cutoff_met || s.file_count <= 0) return false;
      if (mediaType !== 'movie' && t.episodes.length > 0) {
        return targetHasUpgradeableEpisode(t);
      }
      return true;
    });
    if (needsUpgrade) return { tone: 'warn', label: 'Upgrade Wanted' };
    if (mediaType !== 'movie') {
      const isEffectivelyMet = (t: VersionTargetDetailResponse): boolean =>
        t.summary.cutoff_met ||
        (t.summary.file_count > 0 && t.episodes.length > 0 && !targetHasUpgradeableEpisode(t));
      if (monitored.every((t) => isTargetUnaired(t, mediaType))) {
        return { tone: 'muted', label: 'Unaired' };
      }
      if (
        monitored.some((t) => isEffectivelyMet(t)) &&
        monitored.every((t) => isEffectivelyMet(t) || isTargetUnaired(t, mediaType))
      ) {
        return { tone: 'ok', label: 'Cutoff Met' };
      }
    }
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
  let historySeq = 0;
  let queueSeq = 0;
  let sseReloadTimer: ReturnType<typeof setTimeout> | null = null;
  let sseNeedsMediaReload = false;
  let sseNeedsQueueReload = false;

  function scheduleSseReload(flags: { media?: boolean; queue?: boolean }): void {
    if (flags.media) sseNeedsMediaReload = true;
    if (flags.queue) sseNeedsQueueReload = true;
    if (sseReloadTimer !== null) return;
    sseReloadTimer = setTimeout(() => {
      sseReloadTimer = null;
      const doMedia = sseNeedsMediaReload;
      const doQueue = sseNeedsQueueReload;
      sseNeedsMediaReload = false;
      sseNeedsQueueReload = false;
      if (doMedia) void loadAll();
      if (doQueue) {
        void loadItemHistory(1, false);
        void loadItemQueue();
      }
    }, 200);
  }

  async function loadAll(preferredTargetId?: string): Promise<void> {
    if (abortController) abortController.abort();
    const controller = new AbortController();
    abortController = controller;
    const signal = controller.signal;
    const itemId = idRef.value;
    const numericId = Number(itemId);

    loading.value = !media.value;
    error.value = '';
    try {
      const [item, targetPage] = await Promise.all([
        getMedia(itemId, signal),
        listTargets(
          { media_item_id: Number.isFinite(numericId) ? numericId : undefined, page: 1, page_size: 100 },
          signal,
        ),
      ]);
      if (signal.aborted || idRef.value !== itemId) return;
      media.value = item;

      const detailResults = await Promise.all(
        targetPage.items.map((summary) => getTarget(String(summary.id), signal)),
      );
      if (signal.aborted || idRef.value !== itemId) return;
      targets.value = detailResults;

      const queryTarget = route.query.target ? String(route.query.target) : null;
      const candidate = preferredTargetId ?? activeTargetId.value ?? queryTarget;
      if (candidate && detailResults.some((t) => String(t.summary.id) === candidate)) {
        activeTargetId.value = candidate;
      } else {
        activeTargetId.value = detailResults[0] ? String(detailResults[0].summary.id) : null;
        if (queryTarget && !detailResults.some((t) => String(t.summary.id) === queryTarget)) {
          clearTargetQueryParam();
        }
      }

      updateTopbarBreadcrumb();
    } catch (err) {
      if (signal.aborted || (err as { name?: string })?.name === 'AbortError' || idRef.value !== itemId) {
        return;
      }
      error.value = err instanceof ApiClientError ? err.message : 'Unable to load media item.';
    } finally {
      if (!signal.aborted && idRef.value === itemId) {
        loading.value = false;
      }
    }
  }

  async function loadItemHistory(page = 1, append = false): Promise<void> {
    const seq = ++historySeq;
    const itemId = idRef.value;
    if (!canViewQueue.value) {
      itemHistory.value = [];
      itemHistoryTotal.value = 0;
      itemHistoryHasMore.value = false;
      loadingMoreHistory.value = false;
      return;
    }
    const numericId = Number(itemId);
    if (!Number.isInteger(numericId) || numericId <= 0) {
      itemHistory.value = [];
      itemHistoryTotal.value = 0;
      itemHistoryHasMore.value = false;
      loadingMoreHistory.value = false;
      return;
    }
    loadingMoreHistory.value = true;
    try {
      const res = await listHistory({
        media_item_id: numericId,
        page,
        page_size: 10,
      });
      if (seq !== historySeq || idRef.value !== itemId) return;
      itemHistory.value = append ? [...itemHistory.value, ...res.items] : res.items;
      itemHistoryTotal.value = res.total;
      itemHistoryHasMore.value = res.has_more;
      itemHistoryPage.value = page;
    } catch {
      if (seq !== historySeq || idRef.value !== itemId) return;
      if (!append) {
        itemHistory.value = [];
        itemHistoryTotal.value = 0;
        itemHistoryHasMore.value = false;
      }
    } finally {
      if (seq === historySeq && idRef.value === itemId) {
        loadingMoreHistory.value = false;
      }
    }
  }

  async function loadItemQueue(): Promise<void> {
    const seq = ++queueSeq;
    const itemId = idRef.value;
    if (!canViewQueue.value) {
      itemQueueEntries.value = [];
      itemDelayedGrabs.value = [];
      return;
    }
    const [queueRes, delayedRes] = await Promise.allSettled([
      getQueue(),
      listDelayedGrabs({ state: 'pending', media_item_id: itemId, page: 1, page_size: 50 }),
    ]);
    if (seq !== queueSeq || idRef.value !== itemId) return;
    if (queueRes.status === 'fulfilled') {
      itemQueueEntries.value = queueRes.value.filter(
        (entry) =>
          entry.tracked_download?.media_item_id &&
          String(entry.tracked_download.media_item_id) === String(itemId),
      );
    }
    if (delayedRes.status === 'fulfilled') {
      itemDelayedGrabs.value = delayedRes.value.items.filter(
        (d) =>
          d.state === 'pending' &&
          (!d.media_item_id || String(d.media_item_id) === String(itemId)),
      );
    }
  }

  async function loadAuxiliary(): Promise<void> {
    const itemId = idRef.value;
    const [profilesRes, tagsRes] = await Promise.allSettled([
      listQualityProfiles(),
      listTags(),
    ]);
    if (idRef.value !== itemId) return;
    if (profilesRes.status === 'fulfilled') profiles.value = profilesRes.value;
    if (tagsRes.status === 'fulfilled') tags.value = tagsRes.value;
    await Promise.all([loadItemHistory(1, false), loadItemQueue()]);
  }

  watch(
    idRef,
    () => {
      media.value = null;
      targets.value = [];
      activeTargetId.value = null;
      itemHistory.value = [];
      itemHistoryTotal.value = 0;
      itemHistoryHasMore.value = false;
      itemHistoryPage.value = 1;
      itemQueueEntries.value = [];
      itemDelayedGrabs.value = [];
      itemTrackedJobIds.value = [];
      opts.onRouteReset();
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
    if (sseReloadTimer !== null) clearTimeout(sseReloadTimer);
    shell.setPageContext(null);
  });

  useSseEvent('media.updated', (ev) => {
    if (opts.isDeletingMedia.value || ev.reason === 'media.deleted') return;
    if (!ev.media_item_id || String(ev.media_item_id) === String(idRef.value)) {
      scheduleSseReload({ media: true, queue: true });
    }
  });
  useSseEvent('download.imported', (ev) => {
    if (!ev.media_item_id || String(ev.media_item_id) === String(idRef.value)) {
      scheduleSseReload({ media: true, queue: true });
    }
  });
  useSseEvent('queue.updated', () => {
    scheduleSseReload({ queue: true });
  });
  useSseEvent('download.failed', (ev) => {
    if (!ev.media_item_id || String(ev.media_item_id) === String(idRef.value)) {
      scheduleSseReload({ queue: true });
    }
  });
  useSseEvent('system.resync', () => {
    scheduleSseReload({ media: true, queue: true });
  });
  useSseEvent('job.completed', (ev) => {
    if (itemTrackedJobIds.value.includes(String(ev.job_id))) {
      scheduleSseReload({ media: true, queue: true });
    }
  });

  return {
    shell,
    loading,
    error,
    media,
    targets,
    activeTargetId,
    activeTarget,
    profiles,
    tags,
    itemHistory,
    itemHistoryTotal,
    itemHistoryHasMore,
    itemHistoryPage,
    loadingMoreHistory,
    itemQueueEntries,
    itemDelayedGrabs,
    activeItemJobs,
    canManage,
    canDelete,
    canGrab,
    canViewQueue,
    effectiveReadOnly,
    effectiveRecycleBinPath,
    allItemEpisodes,
    sourceLibrary,
    lifecycleSummary,
    libraryNameForId,
    selectActiveTarget,
    clearTargetQueryParam,
    trackItemJob,
    dismissTrackedJob,
    loadAll,
    loadItemHistory,
    loadItemQueue,
    loadAuxiliary,
  };
}

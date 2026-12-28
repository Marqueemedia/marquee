import { computed, onUnmounted, ref, watch, type Ref } from 'vue';
import {
  grabRelease,
  interactiveSearch,
  listDownloadClients,
  type DownloadClientResponse,
  type EvaluatedReleaseResponse,
  type TargetSearchResponse,
} from '@/api/acquisition';
import type { EpisodeResponse, MediaType } from '@/api/media';
import { ApiClientError } from '@/lib/api';

export interface GrabStatusEntry {
  outcome: 'grabbed' | 'delayed' | 'error';
  message: string;
}

export interface OverridePromptState {
  rel: EvaluatedReleaseResponse;
  bypassDelay: boolean;
  selectedIds: string[];
}

export type ReleaseFilterTab = 'all' | 'accepted' | 'rejected';
export type ReleaseProtocolFilter = 'all' | 'torrent' | 'usenet';
export type ReleaseSortBy = 'recommended' | 'score' | 'quality' | 'size' | 'seeders' | 'age';

export function releaseKey(rel: EvaluatedReleaseResponse): string {
  return `${rel.indexer_id}:${rel.guid || rel.title}`;
}

export function getLeechers(rel: EvaluatedReleaseResponse): number | null {
  if (rel.leechers !== null && rel.leechers !== undefined) return rel.leechers;
  if (rel.peers !== null && rel.peers !== undefined) {
    if (rel.seeders !== null && rel.seeders !== undefined) {
      return Math.max(0, rel.peers - rel.seeders);
    }
    return rel.peers;
  }
  return null;
}

export function formatAge(hours: number | null | undefined): string {
  if (hours === null || hours === undefined || !Number.isFinite(hours)) return '—';
  if (hours < 24) return `${Math.max(1, Math.round(hours))}h`;
  const days = Math.round(hours / 24);
  if (days < 365) return `${days}d`;
  return `${(days / 365).toFixed(1)}y`;
}

export function formatCf(score: number): string {
  return score > 0 ? `+${score}` : String(score);
}

export function pad2(n: number): string {
  return String(n).padStart(2, '0');
}

export function safeExternalUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  try {
    const parsed = new URL(raw);
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return parsed.toString();
    }
  } catch {
    // Reject malformed or non-HTTP(S) URLs
  }
  return null;
}

export interface UseInteractiveSearchOptions {
  open: Ref<boolean>;
  targetId: Ref<string | null>;
  mediaType: Ref<MediaType>;
  season: Ref<number | null>;
  episode: Ref<number | null>;
  scopeEpisodeIds: Ref<string[]>;
  availableEpisodes: Ref<EpisodeResponse[]>;
  canGrab: Ref<boolean>;
  canListClients?: Ref<boolean>;
  onGrabbed: () => void;
}

export function useInteractiveSearch(opts: UseInteractiveSearchOptions) {
  const loading = ref(false);
  const error = ref('');
  const response = ref<TargetSearchResponse | null>(null);

  const filterTab = ref<ReleaseFilterTab>('all');
  const protocolFilter = ref<ReleaseProtocolFilter>('all');
  const searchQuery = ref('');
  const customQuery = ref('');
  const sortBy = ref<ReleaseSortBy>('recommended');

  const grabbingKey = ref<string | null>(null);
  const grabStatus = ref<Record<string, GrabStatusEntry>>({});
  const overridePrompt = ref<OverridePromptState | null>(null);
  const confirmRejectedOverride = ref<EvaluatedReleaseResponse | null>(null);
  const downloadClients = ref<DownloadClientResponse[]>([]);
  const selectedClientId = ref('');

  const visibleDownloadClients = computed(() =>
    protocolFilter.value === 'all'
      ? downloadClients.value
      : downloadClients.value.filter((c) => c.protocol === protocolFilter.value),
  );

  watch(visibleDownloadClients, (clients) => {
    if (
      selectedClientId.value &&
      !clients.some((c) => String(c.id) === selectedClientId.value)
    ) {
      selectedClientId.value = '';
    }
  });

  let abortController: AbortController | null = null;
  let clientsSeq = 0;

  async function loadDownloadClients(): Promise<void> {
    const seq = ++clientsSeq;
    selectedClientId.value = '';
    if (!opts.canGrab.value || !opts.canListClients?.value) {
      downloadClients.value = [];
      return;
    }
    try {
      const list = await listDownloadClients();
      if (seq !== clientsSeq || !opts.open.value) return;
      downloadClients.value = list.filter((c) => c.enabled);
    } catch {
      if (seq !== clientsSeq) return;
      downloadClients.value = [];
    }
  }

  async function runSearch(): Promise<void> {
    if (!opts.targetId.value || !opts.open.value) return;
    if (abortController) abortController.abort();
    const controller = new AbortController();
    abortController = controller;

    loading.value = true;
    error.value = '';
    grabStatus.value = {};
    overridePrompt.value = null;
    confirmRejectedOverride.value = null;
    try {
      const qOverride = customQuery.value.trim();
      const res = await interactiveSearch(
        {
          version_target_id: opts.targetId.value,
          season: opts.season.value ?? undefined,
          episode: opts.episode.value ?? undefined,
          query_override: qOverride || undefined,
        },
        controller.signal,
      );
      if (controller.signal.aborted || abortController !== controller) return;
      response.value = res;
    } catch (err) {
      if (controller.signal.aborted || (err as { name?: string })?.name === 'AbortError') return;
      error.value = err instanceof ApiClientError ? err.message : 'Indexer search failed.';
    } finally {
      if (abortController === controller) {
        loading.value = false;
      }
    }
  }

  onUnmounted(() => {
    clientsSeq += 1;
    if (abortController) {
      abortController.abort();
      abortController = null;
    }
  });

  watch(
    () => [opts.open.value, opts.targetId.value, opts.season.value, opts.episode.value],
    ([isOpen]) => {
      if (isOpen) {
        filterTab.value = 'all';
        protocolFilter.value = 'all';
        searchQuery.value = '';
        customQuery.value = '';
        sortBy.value = 'recommended';
        overridePrompt.value = null;
        confirmRejectedOverride.value = null;
        void loadDownloadClients();
        void runSearch();
      } else {
        clientsSeq += 1;
        selectedClientId.value = '';
        downloadClients.value = [];
        if (abortController) {
          abortController.abort();
          abortController = null;
        }
        loading.value = false;
        response.value = null;
        error.value = '';
        grabStatus.value = {};
        overridePrompt.value = null;
        confirmRejectedOverride.value = null;
      }
    },
    { immediate: true },
  );

  const allReleases = computed(() => response.value?.releases ?? []);
  const hasQualityProfile = computed(() => response.value?.has_quality_profile !== false);
  const acceptedCount = computed(() => allReleases.value.filter((r) => r.accepted).length);
  const rejectedCount = computed(() => allReleases.value.length - acceptedCount.value);

  const filteredReleases = computed(() => {
    const q = searchQuery.value.trim().toLowerCase();
    const list = allReleases.value.filter((r) => {
      if (filterTab.value === 'accepted' && !r.accepted) return false;
      if (filterTab.value === 'rejected' && r.accepted) return false;
      if (protocolFilter.value !== 'all' && r.protocol !== protocolFilter.value) return false;
      if (q) {
        const hay = `${r.title} ${r.indexer_name} ${r.quality}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });

    if (sortBy.value === 'recommended') {
      return list;
    }

    return [...list].sort((a, b) => {
      switch (sortBy.value) {
        case 'quality':
          return (
            (a.quality_rank ?? 999) - (b.quality_rank ?? 999) ||
            b.custom_format_score - a.custom_format_score
          );
        case 'size':
          return (b.size_bytes ?? 0) - (a.size_bytes ?? 0);
        case 'seeders':
          return (b.seeders ?? -1) - (a.seeders ?? -1);
        case 'age':
          return (a.age_hours ?? Number.MAX_SAFE_INTEGER) - (b.age_hours ?? Number.MAX_SAFE_INTEGER);
        case 'score':
        default:
          if (a.accepted !== b.accepted) return a.accepted ? -1 : 1;
          if (!hasQualityProfile.value) {
            return (b.seeders ?? -1) - (a.seeders ?? -1) || (b.size_bytes ?? 0) - (a.size_bytes ?? 0);
          }
          return (
            b.custom_format_score - a.custom_format_score ||
            (a.quality_rank ?? 999) - (b.quality_rank ?? 999) ||
            (b.seeders ?? -1) - (a.seeders ?? -1)
          );
      }
    });
  });

  const emptyStateMessage = computed(() => {
    if (response.value && response.value.indexers_queried === 0) {
      return 'No eligible indexers were queried (check enabled indexers, tags, or backoff).';
    }
    if (allReleases.value.length === 0) {
      return 'No releases returned by the queried indexers.';
    }
    return 'No releases matched the current filters.';
  });

  function toggleOverrideEpisode(epId: string): void {
    if (!overridePrompt.value) return;
    const list = overridePrompt.value.selectedIds;
    overridePrompt.value = {
      ...overridePrompt.value,
      selectedIds: list.includes(epId) ? list.filter((id) => id !== epId) : [...list, epId],
    };
  }

  async function submitGrab(
    rel: EvaluatedReleaseResponse,
    bypassDelay: boolean,
    episodeIds: string[],
  ): Promise<void> {
    if (!opts.targetId.value || !opts.canGrab.value || grabbingKey.value) return;
    const capturedTargetId = opts.targetId.value;
    const key = releaseKey(rel);
    if (selectedClientId.value) {
      const chosen = downloadClients.value.find(
        (c) => String(c.id) === selectedClientId.value,
      );
      if (chosen && chosen.protocol !== rel.protocol) {
        grabStatus.value[key] = {
          outcome: 'error',
          message: `Selected client "${chosen.name}" (${chosen.protocol}) does not support ${rel.protocol} releases.`,
        };
        overridePrompt.value = null;
        return;
      }
    }
    grabbingKey.value = key;
    try {
      const res = await grabRelease({
        version_target_id: capturedTargetId,
        release_title: rel.title,
        download_url: rel.download_url_redacted,
        protocol: rel.protocol,
        indexer_id: rel.indexer_id,
        indexer_name: rel.indexer_name,
        download_client_id: selectedClientId.value || null,
        info_hash: rel.info_hash ?? null,
        size_bytes: rel.size_bytes ?? null,
        quality: rel.quality,
        custom_format_score: rel.custom_format_score,
        episode_ids: episodeIds,
        is_season_pack: rel.is_season_pack,
        published_at: rel.published_at ?? null,
        bypass_delay: bypassDelay,
      });
      if (!opts.open.value || opts.targetId.value !== capturedTargetId) return;
      grabStatus.value[key] = {
        outcome: res.outcome,
        message: res.outcome === 'delayed' ? 'Queued (Delayed)' : 'Grabbed',
      };
      overridePrompt.value = null;
      opts.onGrabbed();
    } catch (err) {
      if (!opts.open.value || opts.targetId.value !== capturedTargetId) return;
      grabStatus.value[key] = {
        outcome: 'error',
        message: err instanceof ApiClientError ? err.message : 'Grab failed',
      };
    } finally {
      grabbingKey.value = null;
    }
  }

  async function handleGrab(
    rel: EvaluatedReleaseResponse,
    bypassDelay = true,
    confirmed = false,
  ): Promise<void> {
    if (!opts.targetId.value || !opts.canGrab.value || grabbingKey.value) return;
    if (!rel.accepted && !confirmed) {
      overridePrompt.value = null;
      confirmRejectedOverride.value = rel;
      return;
    }
    confirmRejectedOverride.value = null;
    if (opts.mediaType.value === 'movie') {
      await submitGrab(rel, bypassDelay, []);
      return;
    }
    const matched = (rel.matched_episode_ids ?? []).map(String);
    const scopeIds = opts.scopeEpisodeIds.value;
    const preselectedScopeIds = scopeIds.length <= 500 ? [...scopeIds] : [];
    const wrongMatchedOnOverride =
      !rel.accepted &&
      scopeIds.length > 0 &&
      matched.length > 0 &&
      !matched.some((id) => scopeIds.includes(id));
    if (matched.length > 0 && !wrongMatchedOnOverride) {
      await submitGrab(rel, bypassDelay, matched);
      return;
    }
    if (wrongMatchedOnOverride) {
      if (opts.availableEpisodes.value.length > 0) {
        overridePrompt.value = { rel, bypassDelay, selectedIds: preselectedScopeIds };
        return;
      }
      await submitGrab(rel, bypassDelay, preselectedScopeIds);
      return;
    }
    if (scopeIds.length === 1) {
      await submitGrab(rel, bypassDelay, scopeIds);
      return;
    }
    if (scopeIds.length > 1) {
      if (opts.availableEpisodes.value.length > 0) {
        overridePrompt.value = { rel, bypassDelay, selectedIds: preselectedScopeIds };
        return;
      }
      await submitGrab(rel, bypassDelay, preselectedScopeIds);
      return;
    }
    if (opts.availableEpisodes.value.length > 0) {
      overridePrompt.value = {
        rel,
        bypassDelay,
        selectedIds: [String(opts.availableEpisodes.value[0]!.id)],
      };
      return;
    }
    await submitGrab(rel, bypassDelay, []);
  }

  return {
    loading,
    error,
    response,
    filterTab,
    protocolFilter,
    searchQuery,
    customQuery,
    sortBy,
    grabbingKey,
    grabStatus,
    overridePrompt,
    confirmRejectedOverride,
    downloadClients,
    visibleDownloadClients,
    selectedClientId,
    allReleases,
    hasQualityProfile,
    acceptedCount,
    rejectedCount,
    filteredReleases,
    emptyStateMessage,
    runSearch,
    toggleOverrideEpisode,
    submitGrab,
    handleGrab,
  };
}

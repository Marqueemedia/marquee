/**
 * Composable for operational actions and routing suggestions on `MediaDetailView.vue`.
 *
 * Owns automatic search, metadata refresh, rescan, target monitoring/routing pin actions,
 * delayed grab controls, queue removal confirmation state, and inline status banners/toasts.
 */
import { computed, ref, type ComputedRef, type Ref } from 'vue';
import {
  automaticSearch,
  cancelDelayedGrab,
  grabDelayedNow,
  removeQueueItem,
} from '@/api/acquisition';
import {
  refreshMediaMetadata,
  rescanMedia,
  type MediaItemDetailResponse,
} from '@/api/media';
import type { RoutingSuggestionResponse } from '@/api/routing';
import { updateTarget, type VersionTargetDetailResponse } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { useToastStore } from '@/stores/toasts';

export interface MediaBanner {
  tone: 'ok' | 'warn' | 'err';
  text: string;
}

export interface PendingQueueRemoval {
  clientId: string;
  externalId: string;
  blocklist: boolean;
}

export interface UseMediaActionsOptions {
  id: Ref<string>;
  media: Ref<MediaItemDetailResponse | null>;
  targets: Ref<VersionTargetDetailResponse[]>;
  activeTargetId: Ref<string | null>;
  canManage: ComputedRef<boolean>;
  canGrab: ComputedRef<boolean>;
  trackItemJob: (jobId: string, kind: string) => void;
  loadAll: (preferredTargetId?: string) => Promise<void>;
  loadAuxiliary: () => Promise<void>;
  loadItemQueue: () => Promise<void>;
  loadItemHistory: (page?: number, append?: boolean) => Promise<void>;
}

export function useMediaActions(opts: UseMediaActionsOptions) {
  const toasts = useToastStore();
  const busyAction = ref<string | null>(null);
  const banner = ref<MediaBanner | null>(null);
  const manualSuggestion = ref<{ targetId: string; suggestion: RoutingSuggestionResponse } | null>(null);
  const dismissedSuggestionKeys = ref<Set<string>>(new Set());
  const pinningSuggestion = ref(false);

  const pendingSuggestion = computed<{
    targetId: string;
    suggestion: RoutingSuggestionResponse;
  } | null>(() => {
    if (manualSuggestion.value) return manualSuggestion.value;
    if (!opts.canManage.value) return null;
    const active =
      opts.targets.value.find((t) => String(t.summary.id) === opts.activeTargetId.value) ??
      opts.targets.value[0];
    const sug = active?.routing_suggestion ?? null;
    if (!active || !sug) return null;
    const key = `${active.summary.id}:${sug.matched_rule_id}`;
    if (dismissedSuggestionKeys.value.has(key)) return null;
    return { targetId: String(active.summary.id), suggestion: sug };
  });

  const pendingQueueRemoval = ref<PendingQueueRemoval | null>(null);
  const removingQueueEntry = ref(false);
  const removeQueueError = ref<string | null>(null);

  function resetActionState(): void {
    busyAction.value = null;
    banner.value = null;
    manualSuggestion.value = null;
    dismissedSuggestionKeys.value = new Set();
    pendingQueueRemoval.value = null;
    removeQueueError.value = null;
  }

  function dismissSuggestion(): void {
    const cur = pendingSuggestion.value;
    if (cur) {
      const next = new Set(dismissedSuggestionKeys.value);
      next.add(`${cur.targetId}:${cur.suggestion.matched_rule_id}`);
      dismissedSuggestionKeys.value = next;
    }
    manualSuggestion.value = null;
  }

  function handleRoutingSuggestion(payload: { targetId: string; suggestion: RoutingSuggestionResponse }): void {
    if (payload.suggestion.auto_move_job_id) {
      const jobId = String(payload.suggestion.auto_move_job_id);
      opts.trackItemJob(jobId, 'target_move');
      manualSuggestion.value = null;
      const next = new Set(dismissedSuggestionKeys.value);
      next.add(`${payload.targetId}:${payload.suggestion.matched_rule_id}`);
      dismissedSuggestionKeys.value = next;
      banner.value = {
        tone: 'ok',
        text: `Routing rule "${payload.suggestion.matched_rule_name}" automatically queued move to ${payload.suggestion.dest_library_name} (job #${jobId}).`,
      };
      return;
    }
    const next = new Set(dismissedSuggestionKeys.value);
    next.delete(`${payload.targetId}:${payload.suggestion.matched_rule_id}`);
    dismissedSuggestionKeys.value = next;
    manualSuggestion.value = payload;
  }

  async function dismissAndPinSuggestion(): Promise<void> {
    if (!pendingSuggestion.value || !opts.canManage.value) return;
    const itemId = opts.id.value;
    const { targetId } = pendingSuggestion.value;
    pinningSuggestion.value = true;
    try {
      await updateTarget(targetId, { routing_mode: 'pinned' });
      if (opts.id.value !== itemId) return;
      dismissSuggestion();
      banner.value = { tone: 'ok', text: 'Target pinned to its current library.' };
      await opts.loadAll(targetId);
    } catch (err) {
      if (opts.id.value !== itemId) return;
      banner.value = {
        tone: 'err',
        text: err instanceof ApiClientError ? err.message : 'Failed to pin target.',
      };
    } finally {
      if (opts.id.value === itemId) pinningSuggestion.value = false;
    }
  }

  function handleMoveQueued(jobId: string): void {
    dismissSuggestion();
    opts.trackItemJob(jobId, 'target_move');
    banner.value = { tone: 'ok', text: `Version move queued (job #${jobId}).` };
  }

  async function handleAutoSearch(scope?: {
    targetId: string;
    season?: number;
    episode?: number;
  }): Promise<void> {
    const targetId = scope?.targetId ?? opts.activeTargetId.value;
    if (!targetId || !opts.canManage.value || !opts.canGrab.value) return;
    const itemId = opts.id.value;
    const targetObj = opts.targets.value.find((t) => String(t.summary.id) === targetId);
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
      if (opts.id.value !== itemId) return;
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
        void opts.loadAuxiliary();
      }
    } catch (err) {
      if (opts.id.value !== itemId) return;
      banner.value = {
        tone: 'err',
        text: err instanceof ApiClientError ? err.message : 'Automatic search failed.',
      };
    } finally {
      if (opts.id.value === itemId) busyAction.value = null;
    }
  }

  async function handleRescan(): Promise<void> {
    if (!opts.canManage.value) return;
    const itemId = opts.id.value;
    busyAction.value = 'rescan';
    banner.value = null;
    try {
      const res = await rescanMedia(itemId);
      if (opts.id.value !== itemId) return;
      opts.trackItemJob(String(res.job_id), res.kind ?? 'library_rescan');
      banner.value = {
        tone: 'ok',
        text: `Disk rescan queued (job #${res.job_id}).`,
      };
      toasts.info('Disk rescan queued', `Job #${res.job_id}`);
    } catch (err) {
      if (opts.id.value !== itemId) return;
      const msg = err instanceof ApiClientError ? err.message : 'Failed to queue rescan.';
      banner.value = {
        tone: 'err',
        text: msg,
      };
      toasts.error('Rescan failed', msg);
    } finally {
      if (opts.id.value === itemId) busyAction.value = null;
    }
  }

  async function handleRefreshMetadata(): Promise<void> {
    if (!opts.canManage.value) return;
    const itemId = opts.id.value;
    busyAction.value = 'refreshMetadata';
    banner.value = null;
    try {
      const updated = await refreshMediaMetadata(itemId);
      if (opts.id.value !== itemId) return;
      opts.media.value = updated;
      const sourceLabel = (() => {
        if (updated.media_type === 'movie') return 'TMDB';
        const hasTvdb = updated.external_ids.some(
          (e) => e.provider === 'tvdb' && Number(e.external_id) > 0,
        );
        const hasTmdbTv = updated.external_ids.some(
          (e) => e.provider === 'tmdb_tv' && Number(e.external_id) > 0,
        );
        if (hasTvdb) return 'TheTVDB';
        if (hasTmdbTv) return 'TMDB';
        return null;
      })();
      banner.value = {
        tone: 'ok',
        text: sourceLabel
          ? `Metadata refreshed from ${sourceLabel} for "${updated.title}".`
          : `Metadata refreshed for "${updated.title}".`,
      };
      toasts.success('Metadata refreshed', updated.title);
      await opts.loadAll();
    } catch (err) {
      if (opts.id.value !== itemId) return;
      const msg = err instanceof ApiClientError ? err.message : 'Failed to refresh metadata.';
      banner.value = {
        tone: 'err',
        text: msg,
      };
      toasts.error('Metadata refresh failed', msg);
    } finally {
      if (opts.id.value === itemId) busyAction.value = null;
    }
  }

  async function handleGrabDelayedNow(delayedGrabId: string): Promise<void> {
    if (!opts.canGrab.value) return;
    try {
      await grabDelayedNow(delayedGrabId);
      banner.value = { tone: 'ok', text: 'Delayed release sent to download client.' };
      await Promise.all([opts.loadItemQueue(), opts.loadItemHistory(1, false)]);
    } catch (err) {
      banner.value = {
        tone: 'err',
        text: err instanceof ApiClientError ? err.message : 'Failed to grab delayed release.',
      };
    }
  }

  async function handleCancelDelayedGrab(delayedGrabId: string): Promise<void> {
    if (!opts.canGrab.value) return;
    try {
      await cancelDelayedGrab(delayedGrabId);
      banner.value = { tone: 'ok', text: 'Delayed grab cancelled.' };
      await opts.loadItemQueue();
    } catch (err) {
      banner.value = {
        tone: 'err',
        text: err instanceof ApiClientError ? err.message : 'Failed to cancel delayed grab.',
      };
    }
  }

  function handleRemoveQueueEntry(payload: PendingQueueRemoval): void {
    if (!opts.canGrab.value) return;
    pendingQueueRemoval.value = payload;
    removeQueueError.value = null;
  }

  async function confirmRemoveQueueEntry(): Promise<void> {
    if (!pendingQueueRemoval.value || !opts.canGrab.value) return;
    const itemId = opts.id.value;
    const payload = pendingQueueRemoval.value;
    removingQueueEntry.value = true;
    removeQueueError.value = null;
    try {
      await removeQueueItem(payload.clientId, payload.externalId, {
        blocklist: payload.blocklist,
      });
      if (opts.id.value !== itemId) return;
      pendingQueueRemoval.value = null;
      banner.value = {
        tone: 'ok',
        text: payload.blocklist
          ? 'Removed from queue and added to blocklist.'
          : 'Removed from download queue.',
      };
      await Promise.all([opts.loadItemQueue(), opts.loadItemHistory(1, false)]);
    } catch (err) {
      if (opts.id.value !== itemId) return;
      removeQueueError.value =
        err instanceof ApiClientError ? err.message : 'Failed to remove queue item.';
    } finally {
      if (opts.id.value === itemId) removingQueueEntry.value = false;
    }
  }

  return {
    busyAction,
    banner,
    pendingSuggestion,
    pinningSuggestion,
    pendingQueueRemoval,
    removingQueueEntry,
    removeQueueError,
    resetActionState,
    handleRoutingSuggestion,
    dismissSuggestion,
    dismissAndPinSuggestion,
    handleMoveQueued,
    handleAutoSearch,
    handleRescan,
    handleRefreshMetadata,
    handleGrabDelayedNow,
    handleCancelDelayedGrab,
    handleRemoveQueueEntry,
    confirmRemoveQueueEntry,
  };
}

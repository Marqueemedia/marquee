/**
 * Composable for post-mass-edit routing rule reconciliation (`MassEditModal.vue`).
 *
 * Owns `routingMatches`, `movingRouted`, and `moveRoutedFiles` state, previews newly matching
 * routing rules for the edited target IDs, and submits chunked (500/batch) `applyRoutingReconcile`
 * jobs while respecting Read-Only Safe Mode.
 */
import { ref } from 'vue';
import {
  applyRoutingReconcile,
  previewRoutingReconcile,
  type MoveCollisionActionBody,
  type ReconcileApplyItemBody,
  type ReconcileItemPreviewResponse,
} from '@/api/routing';
import { errorMessage } from '@/lib/api';
import { useJobsStore } from '@/stores/jobs';

export interface UseMassEditRoutingOptions {
  mediaType: () => 'movie' | 'series' | 'anime' | null | undefined;
  readOnlyMode: () => boolean;
  onError: (message: string) => void;
  onCompleted: (count: number) => void;
}

export function useMassEditRouting(options: UseMassEditRoutingOptions) {
  const jobsStore = useJobsStore();

  const routingMatches = ref<ReconcileItemPreviewResponse[]>([]);
  const movingRouted = ref(false);
  const moveRoutedFiles = ref(true);

  function resetRoutingState(): void {
    routingMatches.value = [];
    movingRouted.value = false;
    moveRoutedFiles.value = !options.readOnlyMode();
  }

  /**
   * Checks whether any of `editedTargetIds` now match a routing rule after bulk edits.
   * Returns `true` if matches were found and the modal should remain open to show the preview.
   */
  async function checkPostEditRouting(editedTargetIds: string[]): Promise<boolean> {
    try {
      const preview = await previewRoutingReconcile({
        media_type: options.mediaType() ?? undefined,
      });
      const editedSet = new Set(editedTargetIds);
      const matched = (preview ?? []).filter((item) =>
        editedSet.has(String(item.version_target_id)),
      );
      if (matched.length > 0) {
        routingMatches.value = matched;
        moveRoutedFiles.value = !options.readOnlyMode();
        return true;
      }
    } catch {
      // Non-fatal: edits are already saved, close normally if preview is unavailable.
    }
    return false;
  }

  async function runMoveRouted(isBusy: boolean): Promise<void> {
    if (routingMatches.value.length === 0 || isBusy) return;
    movingRouted.value = true;
    options.onError('');
    const effectiveMoveFiles = moveRoutedFiles.value && !options.readOnlyMode();
    try {
      const payloadItems: ReconcileApplyItemBody[] = routingMatches.value.map((item) => {
        const collision_action: MoveCollisionActionBody =
          item.collision.level !== 'none' ? { action: 'keep_both' } : { action: 'fail' };
        return {
          version_target_id: String(item.version_target_id),
          dest_library_id: String(item.dest_library_id),
          dest_root_folder_id: String(item.dest_root_folder_id),
          dest_folder_path: item.suggested_folder_path ?? null,
          new_label: item.suggested_label ?? null,
          routed_by_rule_id: String(item.matched_rule_id),
          collision_action,
          move_files: effectiveMoveFiles,
        };
      });
      for (let i = 0; i < payloadItems.length; i += 500) {
        const job = await applyRoutingReconcile({ items: payloadItems.slice(i, i + 500) });
        jobsStore.track(String(job.job_id), job.kind || 'routing_reconcile_apply');
      }
      options.onCompleted(payloadItems.length);
    } catch (err) {
      options.onError(errorMessage(err, 'Failed to queue routing move.'));
    } finally {
      movingRouted.value = false;
    }
  }

  return {
    routingMatches,
    movingRouted,
    moveRoutedFiles,
    resetRoutingState,
    checkPostEditRouting,
    runMoveRouted,
  };
}

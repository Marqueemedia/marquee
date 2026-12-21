/**
 * Composable for multi-select batch selection state inside `LibraryView.vue`.
 *
 * Tracks selected `version_target_id` sets, enforces single-library eligibility for mass-edit
 * actions, prunes disappeared targets after reloads, and refreshes after bulk removals.
 */
import { computed, ref, type ComputedRef, type Ref } from 'vue';
import type { BrowseTargetCardResponse, LibraryResponse } from '@/api/libraries';

export function useLibrarySelection(opts: {
  items: Ref<BrowseTargetCardResponse[]>;
  libraryId: Ref<string | null>;
  currentLibrary: ComputedRef<LibraryResponse | null>;
  libraries: ComputedRef<LibraryResponse[]>;
  onRefresh: () => void;
}) {
  const selectMode = ref(false);
  const selectedIds = ref<Set<string>>(new Set());

  const allLoadedSelected = computed(
    () =>
      opts.items.value.length > 0 &&
      opts.items.value.every((i) => selectedIds.value.has(String(i.version_target_id))),
  );

  function selectAllLoaded(): void {
    selectedIds.value = new Set(opts.items.value.map((i) => String(i.version_target_id)));
  }

  function toggleSelectAllLoaded(): void {
    if (allLoadedSelected.value) {
      selectedIds.value = new Set();
    } else {
      selectAllLoaded();
    }
  }

  function toggleSelectCard(targetId: string): void {
    const next = new Set(selectedIds.value);
    if (next.has(targetId)) next.delete(targetId);
    else next.add(targetId);
    selectedIds.value = next;
  }

  function clearSelection(): void {
    selectedIds.value = new Set();
    selectMode.value = false;
  }

  function pruneSelection(presentItems: BrowseTargetCardResponse[], hasMore: boolean): void {
    if (selectMode.value && selectedIds.value.size > 0 && !hasMore) {
      const present = new Set(presentItems.map((i) => String(i.version_target_id)));
      const pruned = new Set([...selectedIds.value].filter((id) => present.has(id)));
      if (pruned.size !== selectedIds.value.size) {
        selectedIds.value = pruned;
      }
    }
  }

  const selectedLibraryForMassEdit = computed(() => {
    if (opts.libraryId.value) return opts.currentLibrary.value;
    const libIds = new Set<string>();
    for (const item of opts.items.value) {
      if (selectedIds.value.has(String(item.version_target_id))) {
        libIds.add(String(item.library_id));
      }
    }
    if (libIds.size !== 1) return null;
    const onlyId = Array.from(libIds)[0];
    return opts.libraries.value.find((l) => String(l.id) === onlyId) ?? null;
  });

  function handleMassRemoved(removedIds: string[]): void {
    if (removedIds.length === 0) return;
    const removedSet = new Set(removedIds);
    const remaining = new Set([...selectedIds.value].filter((id) => !removedSet.has(id)));
    selectedIds.value = remaining;
    if (remaining.size === 0) {
      selectMode.value = false;
    }
    opts.onRefresh();
  }

  return {
    selectMode,
    selectedIds,
    allLoadedSelected,
    selectedLibraryForMassEdit,
    selectAllLoaded,
    toggleSelectAllLoaded,
    toggleSelectCard,
    clearSelection,
    pruneSelection,
    handleMassRemoved,
  };
}

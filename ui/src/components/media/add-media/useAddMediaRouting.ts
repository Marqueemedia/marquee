import { computed, ref, watch, type Ref } from 'vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import type { MediaLookupResult, MediaType } from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import { evaluateRouting, type EvaluateRoutingResponse } from '@/api/routing';
import {
  listTargets,
  type MinimumAvailability,
  type MonitorPreset,
} from '@/api/targets';
import { ApiClientError } from '@/lib/api';

export interface LibraryAddSelection {
  selected: boolean;
  rootFolderId: string;
  profileId: string;
}

export interface SelectedLibraryEntry {
  library: LibraryResponse;
  rootFolderId: string;
  profileId: string;
}

export interface UseAddMediaRoutingOptions {
  open: Ref<boolean>;
  libraryId: Ref<string | null>;
  activeType: Ref<MediaType>;
  selected: Ref<MediaLookupResult | null>;
  monitorPreset: Ref<MonitorPreset>;
  minimumAvailability: Ref<MinimumAvailability>;
  onError: (msg: string) => void;
}

export function useAddMediaRouting(opts: UseAddMediaRoutingOptions) {
  const libraries = ref<LibraryResponse[]>([]);
  const profiles = ref<QualityProfileResponse[]>([]);
  const loadingMeta = ref(false);

  const chosenLibraryId = ref<string>('');
  const chosenRootFolderId = ref<string>('');
  const chosenProfileId = ref<string>('');
  const librarySelections = ref<Record<string, LibraryAddSelection>>({});
  const existingLibraryIds = ref<string[]>([]);
  const routingEval = ref<EvaluateRoutingResponse | null>(null);
  const routingOverridden = ref(false);

  let routingEvalSeq = 0;
  let applyingRoutingEval = false;
  let existingTargetsSeq = 0;

  const matchingLibraries = computed(() =>
    libraries.value.filter((l) => l.media_type === opts.activeType.value && l.enabled),
  );

  const isMultiLibrary = computed(() => matchingLibraries.value.length > 1);

  const existingLibraryNames = computed(() =>
    existingLibraryIds.value
      .map((id) => libraries.value.find((l) => String(l.id) === id)?.name)
      .filter((name): name is string => Boolean(name)),
  );

  const selectedLibrary = computed(
    () => matchingLibraries.value.find((l) => String(l.id) === chosenLibraryId.value) ?? null,
  );

  const rootFolders = computed(() => selectedLibrary.value?.root_folders ?? []);

  const selectedLibraryEntries = computed<SelectedLibraryEntry[]>(() => {
    if (!isMultiLibrary.value) {
      if (!selectedLibrary.value || !chosenRootFolderId.value) return [];
      return [
        {
          library: selectedLibrary.value,
          rootFolderId: chosenRootFolderId.value,
          profileId: chosenProfileId.value,
        },
      ];
    }
    return matchingLibraries.value
      .filter((lib) => librarySelections.value[String(lib.id)]?.selected)
      .map((lib) => {
        const sel = librarySelections.value[String(lib.id)];
        return {
          library: lib,
          rootFolderId: sel?.rootFolderId || (lib.root_folders[0] ? String(lib.root_folders[0].id) : ''),
          profileId: sel?.profileId ?? '',
        };
      })
      .filter((entry) => Boolean(entry.rootFolderId));
  });

  function defaultRootFolderIdFor(lib: LibraryResponse): string {
    const def = lib.root_folders.find((r) => r.is_default) ?? lib.root_folders[0];
    return def ? String(def.id) : '';
  }

  function defaultProfileIdFor(lib: LibraryResponse): string {
    if (lib.default_quality_profile_id) return String(lib.default_quality_profile_id);
    return profiles.value[0] ? String(profiles.value[0].id) : '';
  }

  function syncDefaultsForLibrary(): void {
    const existingSet = new Set(existingLibraryIds.value);
    const preferred =
      (opts.libraryId.value
        ? matchingLibraries.value.find((l) => String(l.id) === opts.libraryId.value)
        : null) ??
      selectedLibrary.value ??
      matchingLibraries.value.find((l) => !existingSet.has(String(l.id))) ??
      matchingLibraries.value[0] ??
      null;

    const nextSelections: Record<string, LibraryAddSelection> = {};
    for (const lib of matchingLibraries.value) {
      const id = String(lib.id);
      nextSelections[id] = {
        selected: preferred ? String(preferred.id) === id : false,
        rootFolderId: defaultRootFolderIdFor(lib),
        profileId: defaultProfileIdFor(lib),
      };
    }
    librarySelections.value = nextSelections;

    if (!preferred) {
      chosenLibraryId.value = '';
      chosenRootFolderId.value = '';
      return;
    }
    chosenLibraryId.value = String(preferred.id);
    chosenRootFolderId.value = defaultRootFolderIdFor(preferred);
    chosenProfileId.value = defaultProfileIdFor(preferred);
    opts.monitorPreset.value = preferred.default_monitor_preset ?? 'all';
    opts.minimumAvailability.value = preferred.default_minimum_availability ?? 'released';
  }

  function toggleLibrarySelection(libId: string): void {
    const entry = librarySelections.value[libId];
    if (!entry) return;
    routingOverridden.value = true;
    entry.selected = !entry.selected;
  }

  async function runAddRoutingEval(): Promise<void> {
    if (!opts.selected.value) {
      routingEval.value = null;
      return;
    }
    const seq = ++routingEvalSeq;
    try {
      const res = await evaluateRouting({
        stage: 'add',
        media_item_id: opts.selected.value.local_media_item_id
          ? String(opts.selected.value.local_media_item_id)
          : null,
        media_type: opts.activeType.value,
        quality_profile_id: chosenProfileId.value || null,
      });
      if (seq !== routingEvalSeq || !opts.open.value) return;
      routingEval.value = res;
      if (
        res.evaluation.matched_rule_id &&
        res.evaluation.target_library_id &&
        !routingOverridden.value &&
        !opts.libraryId.value
      ) {
        const destId = String(res.evaluation.target_library_id);
        applyingRoutingEval = true;
        try {
          if (isMultiLibrary.value) {
            const next: Record<string, LibraryAddSelection> = {};
            for (const lib of matchingLibraries.value) {
              const id = String(lib.id);
              const existing = librarySelections.value[id];
              next[id] = {
                selected: id === destId,
                rootFolderId:
                  id === destId && res.evaluation.target_root_folder_id
                    ? String(res.evaluation.target_root_folder_id)
                    : existing?.rootFolderId ?? defaultRootFolderIdFor(lib),
                profileId: existing?.profileId ?? defaultProfileIdFor(lib),
              };
            }
            librarySelections.value = next;
          } else {
            chosenLibraryId.value = destId;
            if (res.evaluation.target_root_folder_id) {
              chosenRootFolderId.value = String(res.evaluation.target_root_folder_id);
            }
          }
        } finally {
          applyingRoutingEval = false;
        }
      }
    } catch {
      if (seq === routingEvalSeq) routingEval.value = null;
    }
  }

  async function loadExistingLibrariesForItem(localMediaItemId: string | null | undefined): Promise<void> {
    const seq = ++existingTargetsSeq;
    if (!localMediaItemId) {
      existingLibraryIds.value = [];
      return;
    }
    try {
      const numericId = Number(localMediaItemId);
      const page = await listTargets({
        media_item_id: Number.isFinite(numericId) ? numericId : undefined,
        page: 1,
        page_size: 100,
      });
      if (seq !== existingTargetsSeq) return;
      existingLibraryIds.value = Array.from(new Set(page.items.map((t) => String(t.library_id))));
      syncDefaultsForLibrary();
    } catch {
      if (seq !== existingTargetsSeq) return;
      existingLibraryIds.value = [];
    }
  }

  async function loadOptions(): Promise<void> {
    loadingMeta.value = true;
    try {
      const [libs, profs] = await Promise.all([listLibraries(), listQualityProfiles()]);
      libraries.value = libs;
      profiles.value = profs;
      if (opts.libraryId.value) {
        const targetLib = libs.find((l) => String(l.id) === opts.libraryId.value);
        if (targetLib) {
          opts.activeType.value = targetLib.media_type;
          chosenLibraryId.value = String(targetLib.id);
        }
      }
      syncDefaultsForLibrary();
    } catch (err) {
      opts.onError(
        err instanceof ApiClientError ? err.message : 'Unable to load libraries and profiles.',
      );
    } finally {
      loadingMeta.value = false;
    }
  }

  function resetRoutingState(): void {
    routingEvalSeq += 1;
    routingEval.value = null;
    routingOverridden.value = false;
    existingLibraryIds.value = [];
  }

  function cancelRoutingEval(): void {
    routingEvalSeq += 1;
  }

  watch(chosenLibraryId, () => {
    if (applyingRoutingEval) return;
    const lib = selectedLibrary.value;
    if (lib && !lib.root_folders.some((r) => String(r.id) === chosenRootFolderId.value)) {
      chosenRootFolderId.value = defaultRootFolderIdFor(lib);
    }
  });

  watch(chosenProfileId, () => {
    if (opts.open.value && opts.selected.value && !isMultiLibrary.value) {
      void runAddRoutingEval();
    }
  });

  return {
    libraries,
    profiles,
    loadingMeta,
    chosenLibraryId,
    chosenRootFolderId,
    chosenProfileId,
    librarySelections,
    existingLibraryIds,
    routingEval,
    routingOverridden,
    matchingLibraries,
    isMultiLibrary,
    existingLibraryNames,
    selectedLibrary,
    rootFolders,
    selectedLibraryEntries,
    syncDefaultsForLibrary,
    toggleLibrarySelection,
    runAddRoutingEval,
    loadExistingLibrariesForItem,
    loadOptions,
    resetRoutingState,
    cancelRoutingEval,
  };
}

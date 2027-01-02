/**
 * Reactive routing & draft-version composable for `AddMediaModal.vue`.
 *
 * Owns library/profile/tag metadata loading, per-draft `evaluateRouting` async requests with
 * sequence-number cancellation, and draft mutation handlers. Pure label/folder-path/validation
 * calculations live in `addMediaRoutingHelpers.ts`.
 */
import { computed, onScopeDispose, ref, type Ref } from 'vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import type { MediaLookupResult, MediaType } from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import {
  evaluateRouting,
  getVersionsSettings,
  type VersionFolderLayout,
} from '@/api/routing';
import { listTags, type TagResponse } from '@/api/tags';
import {
  listTargets,
  type MinimumAvailability,
  type MonitorNewItems,
  type MonitorPreset,
  type RoutingMode,
  type VersionTargetSummaryResponse,
} from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import {
  applyAutoFolderPaths,
  applyAutoLabels,
  defaultProfileIdFor,
  defaultRootFolderIdFor,
  defaultTagIdsFor,
  getSavedLastProfileId,
  hasSameFolderCollision,
  nextDraftKey,
  saveLastProfileId,
  validateDraftTargets,
  type DraftVersionTarget,
} from './addMediaRoutingHelpers';

export { getSavedLastProfileId, saveLastProfileId, type DraftVersionTarget };

export interface UseAddMediaRoutingOptions {
  open: Ref<boolean>;
  libraryId: Ref<string | null>;
  activeType: Ref<MediaType>;
  seriesType?: Ref<string>;
  selected: Ref<MediaLookupResult | null>;
  baseFolderName: Ref<string>;
  minimumAvailability: Ref<MinimumAvailability>;
  useSeasonFolders: Ref<boolean>;
  onError: (msg: string) => void;
}

export function useAddMediaRouting(opts: UseAddMediaRoutingOptions) {
  const libraries = ref<LibraryResponse[]>([]);
  const profiles = ref<QualityProfileResponse[]>([]);
  const tags = ref<TagResponse[]>([]);
  const folderLayout = ref<VersionFolderLayout>('shared_folder');
  const defaultLabelFromLibrary = ref(true);
  const loadingMeta = ref(false);

  const drafts = ref<DraftVersionTarget[]>([]);
  const existingTargets = ref<VersionTargetSummaryResponse[]>([]);

  const routingEvalSeqs = new Map<string, number>();
  const editionTimers = new Map<string, ReturnType<typeof setTimeout>>();
  let existingTargetsSeq = 0;
  let optionsSeq = 0;

  const matchingLibraries = computed(() =>
    libraries.value.filter((l) => l.media_type === opts.activeType.value && l.enabled),
  );

  const compatibleProfiles = computed(() => {
    const filtered = profiles.value.filter(
      (p) => !p.media_type || p.media_type === 'any' || p.media_type === opts.activeType.value,
    );
    return filtered.length > 0 ? filtered : profiles.value;
  });

  const existingLibraryIds = computed(() =>
    Array.from(new Set(existingTargets.value.map((t) => String(t.library_id)))),
  );

  const existingLibraryNames = computed(() =>
    existingLibraryIds.value
      .map((id) => libraries.value.find((l) => String(l.id) === id)?.name)
      .filter((name): name is string => Boolean(name)),
  );

  const hasMonitoredDraft = computed(() => drafts.value.some((d) => d.monitored));

  function libraryById(libId: string): LibraryResponse | null {
    return matchingLibraries.value.find((l) => String(l.id) === libId) ?? null;
  }

  function rootFoldersFor(libId: string) {
    return libraryById(libId)?.root_folders ?? [];
  }

  function profileNameFor(profileId: string): string {
    if (!profileId) return '';
    return profiles.value.find((p) => String(p.id) === profileId)?.name ?? '';
  }

  function profileDefaultLabelFor(profileId: string): string {
    if (!profileId) return '';
    return (profiles.value.find((p) => String(p.id) === profileId)?.default_label ?? '').trim();
  }

  function recomputeAutoLabels(): void {
    applyAutoLabels(drafts.value, {
      existingTargets: existingTargets.value,
      existingLibraryIds: existingLibraryIds.value,
      defaultLabelFromLibrary: defaultLabelFromLibrary.value,
      libraryById,
      profileNameFor,
      profileDefaultLabelFor,
    });
  }

  function recomputeAutoFolderPaths(): void {
    applyAutoFolderPaths(
      drafts.value,
      existingTargets.value,
      existingLibraryIds.value,
      opts.baseFolderName.value,
      folderLayout.value,
    );
  }

  function makeDraftForLibrary(lib: LibraryResponse): DraftVersionTarget {
    const isDaily = opts.activeType.value !== 'movie' && opts.seriesType?.value === 'daily';
    const dailyId = isDaily && lib.default_daily_quality_profile_id
      ? String(lib.default_daily_quality_profile_id)
      : '';
    return {
      key: nextDraftKey(),
      libraryId: String(lib.id),
      rootFolderId: defaultRootFolderIdFor(lib),
      profileId: defaultProfileIdFor(lib, compatibleProfiles.value, profiles.value, isDaily),
      profileTouched: false,
      dailyDefaultApplied: Boolean(dailyId),
      label: 'Default',
      labelTouched: false,
      edition: '',
      preferredLanguage: '',
      monitored: true,
      monitorPreset: (lib.default_monitor_preset ?? 'all') as MonitorPreset,
      monitorNewItems: 'all',
      minimumAvailability: (lib.default_minimum_availability ?? 'released') as MinimumAvailability,
      useSeasonFolders: lib.default_use_season_folders ?? opts.activeType.value !== 'movie',
      tagIds: defaultTagIdsFor(lib),
      tagsTouched: false,
      folderPath: opts.baseFolderName.value.trim(),
      folderPathTouched: false,
      routingMode: 'auto',
      routingOverridden: false,
      routingEval: null,
      evaluatingRouting: false,
      created: false,
      showAdvanced: false,
    };
  }

  function clearDraftTimers(key?: string): void {
    if (key) {
      const timer = editionTimers.get(key);
      if (timer !== undefined) {
        clearTimeout(timer);
        editionTimers.delete(key);
      }
      routingEvalSeqs.set(key, (routingEvalSeqs.get(key) ?? 0) + 1);
      return;
    }
    for (const timer of editionTimers.values()) {
      clearTimeout(timer);
    }
    editionTimers.clear();
    for (const k of routingEvalSeqs.keys()) {
      routingEvalSeqs.set(k, (routingEvalSeqs.get(k) ?? 0) + 1);
    }
  }

  async function runRoutingEvalForDraft(draftKey: string, allowAutoApply = true): Promise<void> {
    if (!opts.selected.value || !opts.open.value) return;
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;

    const seq = (routingEvalSeqs.get(draftKey) ?? 0) + 1;
    routingEvalSeqs.set(draftKey, seq);
    draft.evaluatingRouting = true;

    try {
      const res = await evaluateRouting({
        stage: 'add',
        media_item_id: opts.selected.value.local_media_item_id
          ? String(opts.selected.value.local_media_item_id)
          : null,
        media_type: opts.activeType.value,
        quality_profile_id: draft.profileId || null,
        tag_ids: draft.tagIds,
        edition: draft.edition.trim() || null,
      });
      if (routingEvalSeqs.get(draftKey) !== seq || !opts.open.value) return;
      const live = drafts.value.find((d) => d.key === draftKey);
      if (!live || live.created) return;

      live.routingEval = res;
      const isPinnedInitialLibrary =
        Boolean(opts.libraryId.value) && drafts.value[0]?.key === draftKey;

      if (
        allowAutoApply &&
        res.evaluation.matched_rule_id &&
        res.evaluation.target_library_id &&
        !live.routingOverridden &&
        !isPinnedInitialLibrary
      ) {
        const destId = String(res.evaluation.target_library_id);
        const destLib = libraryById(destId);
        if (destLib) {
          live.libraryId = destId;
          live.rootFolderId = res.evaluation.target_root_folder_id
            ? String(res.evaluation.target_root_folder_id)
            : defaultRootFolderIdFor(destLib);
          live.routingMode = 'auto';
          recomputeAutoLabels();
          recomputeAutoFolderPaths();
        }
      }
    } catch {
      if (routingEvalSeqs.get(draftKey) === seq) {
        const live = drafts.value.find((d) => d.key === draftKey);
        if (live) live.routingEval = null;
      }
    } finally {
      if (routingEvalSeqs.get(draftKey) === seq) {
        const live = drafts.value.find((d) => d.key === draftKey);
        if (live) live.evaluatingRouting = false;
      }
    }
  }

  function syncDraftsForCurrentType(): void {
    clearDraftTimers();
    const matching = matchingLibraries.value;
    if (matching.length === 0) {
      drafts.value = [];
      return;
    }

    const existingSet = new Set(existingLibraryIds.value);
    const preferred =
      (opts.libraryId.value
        ? matching.find((l) => String(l.id) === opts.libraryId.value)
        : null) ??
      matching.find((l) => l.is_default && !existingSet.has(String(l.id))) ??
      matching.find((l) => !existingSet.has(String(l.id))) ??
      matching.find((l) => l.is_default) ??
      matching[0]!;

    opts.minimumAvailability.value = (preferred.default_minimum_availability ??
      'released') as MinimumAvailability;
    opts.useSeasonFolders.value =
      preferred.default_use_season_folders ?? opts.activeType.value !== 'movie';

    const firstDraft = makeDraftForLibrary(preferred);
    const existingProfilesInPreferred = new Set(
      existingTargets.value
        .filter((t) => String(t.library_id) === String(preferred.id))
        .map((t) => (t.quality_profile_id ? String(t.quality_profile_id) : ''))
        .filter(Boolean),
    );
    if (
      existingProfilesInPreferred.size > 0 &&
      existingProfilesInPreferred.has(firstDraft.profileId)
    ) {
      const altProfile = compatibleProfiles.value.find(
        (p) => !existingProfilesInPreferred.has(String(p.id)),
      );
      if (altProfile) {
        firstDraft.profileId = String(altProfile.id);
      }
    }
    drafts.value = [firstDraft];
    recomputeAutoLabels();
    recomputeAutoFolderPaths();
  }

  function addDraftVersion(): void {
    const matching = matchingLibraries.value;
    if (matching.length === 0) return;

    const usedLibIds = new Set<string>([
      ...drafts.value.map((d) => d.libraryId),
      ...existingLibraryIds.value,
    ]);
    const unusedLib =
      matching.find((l) => l.is_default && !usedLibIds.has(String(l.id))) ??
      matching.find((l) => !usedLibIds.has(String(l.id))) ??
      matching.find((l) => l.is_default && !drafts.value.some((d) => d.libraryId === String(l.id))) ??
      matching.find((l) => !drafts.value.some((d) => d.libraryId === String(l.id))) ??
      null;

    const lastDraft = drafts.value[drafts.value.length - 1];
    const targetLib =
      unusedLib ?? (lastDraft ? libraryById(lastDraft.libraryId) : null) ?? matching[0]!;

    const draft = makeDraftForLibrary(targetLib);
    draft.minimumAvailability = opts.minimumAvailability.value;
    draft.useSeasonFolders = opts.useSeasonFolders.value;

    // When reusing a library (or when the library has no default profile), pick an unused
    // compatible quality profile so the user immediately gets a distinct second version.
    if (!unusedLib || !targetLib.default_quality_profile_id) {
      const usedProfilesInLib = new Set(
        drafts.value
          .filter((d) => d.libraryId === draft.libraryId)
          .map((d) => d.profileId)
          .filter(Boolean),
      );
      const altProfile = compatibleProfiles.value.find(
        (p) => !usedProfilesInLib.has(String(p.id)),
      );
      if (altProfile) {
        draft.profileId = String(altProfile.id);
      }
    }

    drafts.value = [...drafts.value, draft];
    recomputeAutoLabels();
    recomputeAutoFolderPaths();
    // Evaluate routing for the new card without overriding an explicitly chosen unused library.
    void runRoutingEvalForDraft(draft.key, !unusedLib);
  }

  function removeDraftVersion(draftKey: string): void {
    if (drafts.value.length <= 1) return;
    clearDraftTimers(draftKey);
    drafts.value = drafts.value.filter((d) => d.key !== draftKey);
    recomputeAutoLabels();
    recomputeAutoFolderPaths();
  }

  function updateDraftLibrary(draftKey: string, nextLibraryId: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    const lib = libraryById(nextLibraryId);
    if (!draft || !lib || draft.created) return;

    draft.libraryId = String(lib.id);
    draft.rootFolderId = defaultRootFolderIdFor(lib);
    if (!draft.tagsTouched) {
      draft.tagIds = defaultTagIdsFor(lib);
    }
    if (!draft.profileTouched) {
      const isDaily = opts.activeType.value !== 'movie' && opts.seriesType?.value === 'daily';
      if (isDaily && lib.default_daily_quality_profile_id) {
        draft.profileId = String(lib.default_daily_quality_profile_id);
        draft.dailyDefaultApplied = true;
      } else if (lib.default_quality_profile_id) {
        draft.profileId = String(lib.default_quality_profile_id);
        draft.dailyDefaultApplied = false;
      } else {
        draft.dailyDefaultApplied = false;
      }
    }
    draft.monitorPreset = (lib.default_monitor_preset ?? 'all') as MonitorPreset;
    // Only pin when overriding an actively matched routing rule; selecting a library
    // when no rule matched keeps the target in 'auto' so future routing rules apply.
    const matchedRule = draft.routingEval?.evaluation.matched_rule_id;
    if (matchedRule) {
      draft.routingOverridden = true;
      draft.routingMode = 'pinned';
    }
    recomputeAutoLabels();
    recomputeAutoFolderPaths();
  }

  function updateDraftRootFolder(draftKey: string, nextRootFolderId: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.rootFolderId = nextRootFolderId;
    if (draft.routingEval?.evaluation.matched_rule_id) {
      draft.routingOverridden = true;
      draft.routingMode = 'pinned';
    }
  }

  function updateDraftProfile(draftKey: string, nextProfileId: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.profileId = nextProfileId;
    draft.profileTouched = true;
    draft.dailyDefaultApplied = false;
    recomputeAutoLabels();
    recomputeAutoFolderPaths();
    void runRoutingEvalForDraft(draftKey);
  }

  function applySeriesTypeDefaults(isDaily: boolean): void {
    if (opts.activeType.value === 'movie') return;
    let changed = false;
    for (const draft of drafts.value) {
      if (draft.created || draft.profileTouched) continue;
      const lib = libraryById(draft.libraryId);
      if (!lib) continue;
      const nextId = defaultProfileIdFor(lib, compatibleProfiles.value, profiles.value, isDaily);
      const nextDailyApplied = Boolean(isDaily && lib.default_daily_quality_profile_id);
      if (draft.profileId !== nextId || draft.dailyDefaultApplied !== nextDailyApplied) {
        draft.profileId = nextId;
        draft.dailyDefaultApplied = nextDailyApplied;
        changed = true;
      }
    }
    if (changed) {
      recomputeAutoLabels();
      recomputeAutoFolderPaths();
    }
  }

  function updateDraftLabel(draftKey: string, nextLabel: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.label = nextLabel;
    draft.labelTouched = true;
    recomputeAutoFolderPaths();
  }

  function updateDraftEdition(draftKey: string, nextEdition: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.edition = nextEdition;
    recomputeAutoLabels();
    recomputeAutoFolderPaths();

    const existingTimer = editionTimers.get(draftKey);
    if (existingTimer !== undefined) clearTimeout(existingTimer);
    editionTimers.set(
      draftKey,
      setTimeout(() => {
        editionTimers.delete(draftKey);
        void runRoutingEvalForDraft(draftKey);
      }, 250),
    );
  }

  function updateDraftPreferredLanguage(draftKey: string, nextLang: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.preferredLanguage = nextLang;
    recomputeAutoLabels();
    recomputeAutoFolderPaths();
  }

  function updateDraftMonitored(draftKey: string, monitored: boolean): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.monitored = monitored;
  }

  function updateDraftMonitorPreset(draftKey: string, preset: MonitorPreset): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.monitorPreset = preset;
  }

  function updateDraftMonitorNewItems(draftKey: string, mode: MonitorNewItems): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.monitorNewItems = mode;
  }

  function toggleDraftTag(draftKey: string, tagId: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.tagsTouched = true;
    const idx = draft.tagIds.indexOf(tagId);
    if (idx >= 0) {
      draft.tagIds = draft.tagIds.filter((id) => id !== tagId);
    } else {
      draft.tagIds = [...draft.tagIds, tagId];
    }
    void runRoutingEvalForDraft(draftKey);
  }

  function updateDraftFolderPath(draftKey: string, nextPath: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.folderPath = nextPath;
    draft.folderPathTouched = nextPath.trim().length > 0;
    if (!draft.folderPathTouched) {
      recomputeAutoFolderPaths();
    }
  }

  function updateDraftRoutingMode(draftKey: string, mode: RoutingMode): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.routingMode = mode;
    draft.routingOverridden = mode === 'pinned';
    if (mode === 'auto') {
      void runRoutingEvalForDraft(draftKey);
    }
  }

  function applyDraftRoutingRule(draftKey: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft || draft.created) return;
    draft.routingOverridden = false;
    draft.routingMode = 'auto';
    void runRoutingEvalForDraft(draftKey);
  }

  function toggleDraftAdvanced(draftKey: string): void {
    const draft = drafts.value.find((d) => d.key === draftKey);
    if (!draft) return;
    draft.showAdvanced = !draft.showAdvanced;
  }

  function syncSharedDefaultsToDrafts(): void {
    for (const d of drafts.value) {
      if (d.created) continue;
      d.minimumAvailability = opts.minimumAvailability.value;
      d.useSeasonFolders = opts.useSeasonFolders.value;
    }
    recomputeAutoFolderPaths();
  }

  const draftValidationErrors = computed<Record<string, string>>(() =>
    validateDraftTargets(drafts.value, existingTargets.value, (libId) => libraryById(libId)?.name),
  );

  const hasValidationErrors = computed(() => Object.keys(draftValidationErrors.value).length > 0);

  const sameFolderCollisionWarning = computed(() =>
    hasSameFolderCollision(drafts.value, existingTargets.value, opts.baseFolderName.value),
  );

  async function loadExistingTargetsForItem(localMediaItemId: string | null | undefined): Promise<void> {
    const seq = ++existingTargetsSeq;
    if (!localMediaItemId) {
      existingTargets.value = [];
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
      existingTargets.value = page.items;
      syncDraftsForCurrentType();
      if (drafts.value[0]) {
        void runRoutingEvalForDraft(drafts.value[0].key);
      }
    } catch {
      if (seq !== existingTargetsSeq) return;
      existingTargets.value = [];
    }
  }

  async function loadOptions(): Promise<void> {
    const seq = ++optionsSeq;
    loadingMeta.value = true;
    try {
      const [libs, profs, loadedTags, versionSettings] = await Promise.all([
        listLibraries(),
        listQualityProfiles(),
        listTags().catch(() => [] as TagResponse[]),
        getVersionsSettings().catch(() => null),
      ]);
      if (seq !== optionsSeq) return;
      libraries.value = libs;
      profiles.value = profs;
      tags.value = loadedTags;
      if (versionSettings) {
        folderLayout.value = versionSettings.folder_layout ?? 'shared_folder';
        defaultLabelFromLibrary.value = versionSettings.default_label_from_library ?? true;
      }
      if (opts.libraryId.value) {
        const targetLib = libs.find((l) => String(l.id) === opts.libraryId.value);
        if (targetLib) {
          opts.activeType.value = targetLib.media_type;
        }
      }
      syncDraftsForCurrentType();
    } catch (err) {
      if (seq !== optionsSeq) return;
      opts.onError(
        err instanceof ApiClientError ? err.message : 'Unable to load libraries and profiles.',
      );
    } finally {
      if (seq === optionsSeq) {
        loadingMeta.value = false;
      }
    }
  }

  onScopeDispose(() => {
    clearDraftTimers();
  });

  function resetRoutingState(): void {
    clearDraftTimers();
    existingTargetsSeq += 1;
    existingTargets.value = [];
    drafts.value = [];
  }

  function cancelRoutingEval(): void {
    clearDraftTimers();
  }

  return {
    libraries,
    profiles,
    compatibleProfiles,
    tags,
    folderLayout,
    loadingMeta,
    drafts,
    existingTargets,
    existingLibraryIds,
    existingLibraryNames,
    matchingLibraries,
    hasMonitoredDraft,
    draftValidationErrors,
    hasValidationErrors,
    sameFolderCollisionWarning,
    libraryById,
    rootFoldersFor,
    profileNameFor,
    syncDraftsForCurrentType,
    syncSharedDefaultsToDrafts,
    recomputeAutoLabels,
    recomputeAutoFolderPaths,
    addDraftVersion,
    removeDraftVersion,
    updateDraftLibrary,
    updateDraftRootFolder,
    updateDraftProfile,
    updateDraftLabel,
    updateDraftEdition,
    updateDraftPreferredLanguage,
    updateDraftMonitored,
    updateDraftMonitorPreset,
    updateDraftMonitorNewItems,
    toggleDraftTag,
    updateDraftFolderPath,
    updateDraftRoutingMode,
    applyDraftRoutingRule,
    toggleDraftAdvanced,
    applySeriesTypeDefaults,
    runRoutingEvalForDraft,
    loadExistingTargetsForItem,
    loadOptions,
    resetRoutingState,
    cancelRoutingEval,
  };
}

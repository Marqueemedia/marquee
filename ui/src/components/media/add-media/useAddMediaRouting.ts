import { computed, ref, type Ref } from 'vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import type { MediaLookupResult, MediaType } from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import {
  evaluateRouting,
  getVersionsSettings,
  type EvaluateRoutingResponse,
  type VersionFolderLayout,
} from '@/api/routing';
import { listTags, type TagResponse } from '@/api/tags';
import {
  listTargets,
  type MinimumAvailability,
  type MonitorPreset,
  type RoutingMode,
  type VersionTargetSummaryResponse,
} from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import {
  suggestLabelFromTargetingFields,
  suggestSeparateVersionFolderPath,
} from '@/lib/targets';

const LAST_PROFILE_KEY = 'marquee.last_quality_profile_id';

export interface DraftVersionTarget {
  key: string;
  libraryId: string;
  rootFolderId: string;
  profileId: string;
  label: string;
  labelTouched: boolean;
  edition: string;
  preferredLanguage: string;
  monitored: boolean;
  monitorPreset: MonitorPreset;
  minimumAvailability: MinimumAvailability;
  useSeasonFolders: boolean;
  tagIds: string[];
  tagsTouched: boolean;
  folderPath: string;
  folderPathTouched: boolean;
  routingMode: RoutingMode;
  routingOverridden: boolean;
  routingEval: EvaluateRoutingResponse | null;
  evaluatingRouting: boolean;
  created: boolean;
  showAdvanced: boolean;
}

export interface UseAddMediaRoutingOptions {
  open: Ref<boolean>;
  libraryId: Ref<string | null>;
  activeType: Ref<MediaType>;
  selected: Ref<MediaLookupResult | null>;
  baseFolderName: Ref<string>;
  minimumAvailability: Ref<MinimumAvailability>;
  useSeasonFolders: Ref<boolean>;
  onError: (msg: string) => void;
}

let draftCounter = 0;

function nextDraftKey(): string {
  draftCounter += 1;
  return `draft-${draftCounter}`;
}

export function getSavedLastProfileId(): string {
  try {
    return typeof localStorage !== 'undefined' ? (localStorage.getItem(LAST_PROFILE_KEY) ?? '') : '';
  } catch {
    return '';
  }
}

export function saveLastProfileId(id: string): void {
  try {
    if (typeof localStorage !== 'undefined' && id) {
      localStorage.setItem(LAST_PROFILE_KEY, id);
    }
  } catch {
    // ignore storage errors
  }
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

  function defaultRootFolderIdFor(lib: LibraryResponse): string {
    const def = lib.root_folders.find((r) => r.is_default) ?? lib.root_folders[0];
    return def ? String(def.id) : '';
  }

  function defaultProfileIdFor(lib: LibraryResponse): string {
    const pool = compatibleProfiles.value;
    if (lib.default_quality_profile_id) {
      const id = String(lib.default_quality_profile_id);
      if (pool.some((p) => String(p.id) === id) || profiles.value.some((p) => String(p.id) === id)) {
        return id;
      }
    }
    const last = getSavedLastProfileId();
    if (last && pool.some((p) => String(p.id) === last)) {
      return last;
    }
    return pool[0] ? String(pool[0].id) : '';
  }

  function profileNameFor(profileId: string): string {
    if (!profileId) return '';
    return profiles.value.find((p) => String(p.id) === profileId)?.name ?? '';
  }

  function defaultTagIdsFor(lib: LibraryResponse): string[] {
    return (lib.default_tags ?? []).map((t) => String(t.id));
  }

  /**
   * Computes non-colliding labels for all untouched drafts while respecting:
   * 1. Explicit targeting fields (Edition / Target Audio Language)
   * 2. Active routing rule label suggestion
   * 3. Owning Library name (when multiple distinct libraries are involved and unique per library)
   * 4. Quality Profile name (when multiple versions share the same library)
   * 5. 'Default' for a single untouched version with no siblings
   */
  function recomputeAutoLabels(): void {
    const list = drafts.value;
    if (list.length === 0) return;

    const existingCountsByLib = new Map<string, number>();
    const usedLabelsByLib = new Map<string, Set<string>>();

    for (const existing of existingTargets.value) {
      const libId = String(existing.library_id);
      existingCountsByLib.set(libId, (existingCountsByLib.get(libId) ?? 0) + 1);
      if (!usedLabelsByLib.has(libId)) usedLabelsByLib.set(libId, new Set());
      usedLabelsByLib.get(libId)!.add((existing.label ?? '').trim().toLowerCase());
    }

    const draftCountsByLib = new Map<string, number>();
    const allLibIds = new Set<string>(existingLibraryIds.value);
    for (const d of list) {
      draftCountsByLib.set(d.libraryId, (draftCountsByLib.get(d.libraryId) ?? 0) + 1);
      if (d.libraryId) allLibIds.add(d.libraryId);
      if (d.labelTouched && d.label.trim()) {
        if (!usedLabelsByLib.has(d.libraryId)) usedLabelsByLib.set(d.libraryId, new Set());
        usedLabelsByLib.get(d.libraryId)!.add(d.label.trim().toLowerCase());
      }
    }

    const isMultiLibContext = allLibIds.size > 1;
    const totalVersions = list.length + existingTargets.value.length;

    for (let i = 0; i < list.length; i += 1) {
      const d = list[i]!;
      if (d.labelTouched || d.created) continue;

      const lib = libraryById(d.libraryId);
      const totalInThisLib =
        (draftCountsByLib.get(d.libraryId) ?? 0) + (existingCountsByLib.get(d.libraryId) ?? 0);
      const targetingLabel = suggestLabelFromTargetingFields(d.edition, d.preferredLanguage);
      const matchedRuleLabel =
        !d.routingOverridden &&
        d.routingEval?.evaluation.matched_rule_id &&
        String(d.routingEval.evaluation.target_library_id) === d.libraryId
          ? (d.routingEval.resolved_label ?? d.routingEval.evaluation.default_label ?? null)
          : null;
      const profName = profileNameFor(d.profileId);

      let candidate: string;
      if (targetingLabel) {
        candidate = targetingLabel;
      } else if (matchedRuleLabel) {
        candidate = matchedRuleLabel;
      } else if (totalInThisLib === 1 && isMultiLibContext && defaultLabelFromLibrary.value && lib) {
        candidate = lib.name;
      } else if (totalInThisLib > 1 && profName) {
        candidate = profName;
      } else if (totalVersions === 1) {
        candidate = 'Default';
      } else if (profName) {
        candidate = profName;
      } else if (lib && defaultLabelFromLibrary.value) {
        candidate = lib.name;
      } else {
        candidate = `Version ${i + 1}`;
      }

      if (!usedLabelsByLib.has(d.libraryId)) usedLabelsByLib.set(d.libraryId, new Set());
      const taken = usedLabelsByLib.get(d.libraryId)!;
      let unique = candidate;
      if (taken.has(unique.toLowerCase())) {
        let suffix = 2;
        while (taken.has(`${candidate} ${suffix}`.toLowerCase())) {
          suffix += 1;
        }
        unique = `${candidate} ${suffix}`;
      }
      taken.add(unique.toLowerCase());
      d.label = unique;
    }
  }

  /** Keeps untouched per-version folder paths in sync with baseFolderName and folderLayout. */
  function recomputeAutoFolderPaths(): void {
    const base = opts.baseFolderName.value.trim();
    const list = drafts.value;
    if (list.length === 0) return;

    const countsByLib = new Map<string, number>();
    for (const existing of existingTargets.value) {
      const libId = String(existing.library_id);
      countsByLib.set(libId, (countsByLib.get(libId) ?? 0) + 1);
    }
    for (const d of list) {
      countsByLib.set(d.libraryId, (countsByLib.get(d.libraryId) ?? 0) + 1);
    }

    const seenFirstInLib = new Set<string>(existingLibraryIds.value);
    for (const d of list) {
      if (d.folderPathTouched || d.created) {
        seenFirstInLib.add(d.libraryId);
        continue;
      }
      const multipleInSameLib = (countsByLib.get(d.libraryId) ?? 0) > 1;
      const isSecondaryInLib = seenFirstInLib.has(d.libraryId);
      if (folderLayout.value === 'separate_folders' && multipleInSameLib && isSecondaryInLib) {
        d.folderPath = suggestSeparateVersionFolderPath(base, d.edition, d.label);
      } else {
        d.folderPath = base;
      }
      seenFirstInLib.add(d.libraryId);
    }
  }

  function makeDraftForLibrary(lib: LibraryResponse): DraftVersionTarget {
    return {
      key: nextDraftKey(),
      libraryId: String(lib.id),
      rootFolderId: defaultRootFolderIdFor(lib),
      profileId: defaultProfileIdFor(lib),
      label: 'Default',
      labelTouched: false,
      edition: '',
      preferredLanguage: '',
      monitored: true,
      monitorPreset: (lib.default_monitor_preset ?? 'all') as MonitorPreset,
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
    if (lib.default_quality_profile_id) {
      draft.profileId = String(lib.default_quality_profile_id);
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
    recomputeAutoLabels();
    recomputeAutoFolderPaths();
    void runRoutingEvalForDraft(draftKey);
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

  /** Maps draft.key -> inline validation error when duplicate (library, label) or missing fields exist. */
  const draftValidationErrors = computed<Record<string, string>>(() => {
    const errors: Record<string, string> = {};
    const existingKeys = new Set(
      existingTargets.value.map((t) => `${t.library_id}::${(t.label ?? '').trim().toLowerCase()}`),
    );
    const seenDraftKeys = new Map<string, string[]>();

    for (const d of drafts.value) {
      if (d.created) continue;
      if (!d.libraryId || !d.rootFolderId) {
        errors[d.key] = 'Select a library and root folder.';
        continue;
      }
      const normLabel = d.label.trim().toLowerCase();
      if (!normLabel) {
        errors[d.key] = 'Version label is required.';
        continue;
      }
      const composite = `${d.libraryId}::${normLabel}`;
      if (existingKeys.has(composite)) {
        const libName = libraryById(d.libraryId)?.name ?? 'this library';
        errors[d.key] = `Label "${d.label.trim()}" already exists in ${libName}. Use a different label.`;
        continue;
      }
      const list = seenDraftKeys.get(composite) ?? [];
      list.push(d.key);
      seenDraftKeys.set(composite, list);
    }

    for (const keys of seenDraftKeys.values()) {
      if (keys.length > 1) {
        for (const k of keys) {
          errors[k] = 'Duplicate version label in the same library. Each version needs a unique label.';
        }
      }
    }
    return errors;
  });

  const hasValidationErrors = computed(() => Object.keys(draftValidationErrors.value).length > 0);

  /** True when 2+ versions (drafts or existing targets) share the exact same destination folder. */
  const sameFolderCollisionWarning = computed(() => {
    const seen = new Set<string>();
    for (const existing of existingTargets.value) {
      const k = `${existing.library_id}::${existing.root_folder_id}::${(existing.folder_path ?? '').trim().toLowerCase()}`;
      seen.add(k);
    }
    for (const d of drafts.value) {
      const folder = (d.folderPath.trim() || opts.baseFolderName.value.trim()).toLowerCase();
      const k = `${d.libraryId}::${d.rootFolderId}::${folder}`;
      if (seen.has(k)) return true;
      seen.add(k);
    }
    return false;
  });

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
    loadingMeta.value = true;
    try {
      const [libs, profs, loadedTags, versionSettings] = await Promise.all([
        listLibraries(),
        listQualityProfiles(),
        listTags().catch(() => [] as TagResponse[]),
        getVersionsSettings().catch(() => null),
      ]);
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
      opts.onError(
        err instanceof ApiClientError ? err.message : 'Unable to load libraries and profiles.',
      );
    } finally {
      loadingMeta.value = false;
    }
  }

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
    toggleDraftTag,
    updateDraftFolderPath,
    updateDraftRoutingMode,
    applyDraftRoutingRule,
    toggleDraftAdvanced,
    runRoutingEvalForDraft,
    loadExistingTargetsForItem,
    loadOptions,
    resetRoutingState,
    cancelRoutingEval,
  };
}

/**
 * Pure routing calculation, auto-labeling, folder-path, and validation helpers for `useAddMediaRouting.ts`.
 *
 * Owns `DraftVersionTarget`, localStorage last-profile persistence, deterministic auto-label and
 * folder-path derivation, duplicate-label validation, and same-folder collision detection.
 * Does *not* own Vue reactive state or async API calls (see `useAddMediaRouting.ts`).
 */
import type { LibraryResponse } from '@/api/libraries';
import type { QualityProfileResponse } from '@/api/quality';
import type { EvaluateRoutingResponse, VersionFolderLayout } from '@/api/routing';
import type {
  MinimumAvailability,
  MonitorNewItems,
  MonitorPreset,
  RoutingMode,
  VersionTargetSummaryResponse,
} from '@/api/targets';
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
  profileTouched: boolean;
  dailyDefaultApplied: boolean;
  label: string;
  labelTouched: boolean;
  edition: string;
  preferredLanguage: string;
  monitored: boolean;
  monitorPreset: MonitorPreset;
  monitorNewItems: MonitorNewItems;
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

let draftCounter = 0;

export function nextDraftKey(): string {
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

export function defaultRootFolderIdFor(lib: LibraryResponse): string {
  const def = lib.root_folders.find((r) => r.is_default) ?? lib.root_folders[0];
  return def ? String(def.id) : '';
}

export function defaultTagIdsFor(lib: LibraryResponse): string[] {
  return (lib.default_tags ?? []).map((t) => String(t.id));
}

export function defaultProfileIdFor(
  lib: LibraryResponse,
  compatibleProfiles: QualityProfileResponse[],
  allProfiles: QualityProfileResponse[],
  isDaily = false,
): string {
  const preferredId =
    isDaily && lib.default_daily_quality_profile_id
      ? lib.default_daily_quality_profile_id
      : lib.default_quality_profile_id;
  if (preferredId) {
    const id = String(preferredId);
    if (
      compatibleProfiles.some((p) => String(p.id) === id) ||
      allProfiles.some((p) => String(p.id) === id)
    ) {
      return id;
    }
  }
  const last = getSavedLastProfileId();
  if (last && compatibleProfiles.some((p) => String(p.id) === last)) {
    return last;
  }
  return compatibleProfiles[0] ? String(compatibleProfiles[0].id) : '';
}

export interface AutoLabelContext {
  existingTargets: VersionTargetSummaryResponse[];
  existingLibraryIds: string[];
  defaultLabelFromLibrary: boolean;
  libraryById: (libId: string) => LibraryResponse | null;
  profileNameFor: (profileId: string) => string;
  profileDefaultLabelFor?: (profileId: string) => string;
}

/**
 * Computes non-colliding labels for all untouched drafts while respecting:
 * 1. Explicit targeting fields (Edition / Target Audio Language)
 * 2. Active routing rule explicit `default_label`
 * 3. Quality Profile `default_label`
 * 4. Owning Library name (when multiple distinct libraries are involved and unique per library)
 * 5. Quality Profile name (when multiple versions share the same library)
 * 6. 'Default' for a single untouched version with no siblings
 */
export function applyAutoLabels(drafts: DraftVersionTarget[], ctx: AutoLabelContext): void {
  if (drafts.length === 0) return;

  const existingCountsByLib = new Map<string, number>();
  const usedLabelsByLib = new Map<string, Set<string>>();

  for (const existing of ctx.existingTargets) {
    const libId = String(existing.library_id);
    existingCountsByLib.set(libId, (existingCountsByLib.get(libId) ?? 0) + 1);
    if (!usedLabelsByLib.has(libId)) usedLabelsByLib.set(libId, new Set());
    usedLabelsByLib.get(libId)!.add((existing.label ?? '').trim().toLowerCase());
  }

  const draftCountsByLib = new Map<string, number>();
  const allLibIds = new Set<string>(ctx.existingLibraryIds);
  for (const d of drafts) {
    draftCountsByLib.set(d.libraryId, (draftCountsByLib.get(d.libraryId) ?? 0) + 1);
    if (d.libraryId) allLibIds.add(d.libraryId);
    if (d.labelTouched && d.label.trim()) {
      if (!usedLabelsByLib.has(d.libraryId)) usedLabelsByLib.set(d.libraryId, new Set());
      usedLabelsByLib.get(d.libraryId)!.add(d.label.trim().toLowerCase());
    }
  }

  const isMultiLibContext = allLibIds.size > 1;
  const totalVersions = drafts.length + ctx.existingTargets.length;

  for (let i = 0; i < drafts.length; i += 1) {
    const d = drafts[i]!;
    if (d.labelTouched || d.created) continue;

    const lib = ctx.libraryById(d.libraryId);
    const totalInThisLib =
      (draftCountsByLib.get(d.libraryId) ?? 0) + (existingCountsByLib.get(d.libraryId) ?? 0);
    const targetingLabel = suggestLabelFromTargetingFields(d.edition, d.preferredLanguage);
    const matchedRuleLabel =
      !d.routingOverridden &&
      d.routingEval?.evaluation.matched_rule_id &&
      String(d.routingEval.evaluation.target_library_id) === d.libraryId
        ? (d.routingEval.evaluation.default_label ?? null)
        : null;
    const matchedRuleFallbackLabel =
      !d.routingOverridden &&
      d.routingEval?.evaluation.matched_rule_id &&
      String(d.routingEval.evaluation.target_library_id) === d.libraryId
        ? (d.routingEval.resolved_label ?? null)
        : null;
    const profDefaultLabel = ctx.profileDefaultLabelFor?.(d.profileId) || '';
    const profName = ctx.profileNameFor(d.profileId);

    let candidate: string;
    if (targetingLabel) {
      candidate = targetingLabel;
    } else if (matchedRuleLabel) {
      candidate = matchedRuleLabel;
    } else if (profDefaultLabel) {
      candidate = profDefaultLabel;
    } else if (matchedRuleFallbackLabel) {
      candidate = matchedRuleFallbackLabel;
    } else if (totalInThisLib === 1 && isMultiLibContext && ctx.defaultLabelFromLibrary && lib) {
      candidate = lib.name;
    } else if (totalInThisLib > 1 && profName) {
      candidate = profName;
    } else if (totalVersions === 1) {
      candidate = 'Default';
    } else if (profName) {
      candidate = profName;
    } else if (lib && ctx.defaultLabelFromLibrary) {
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

/** Keeps untouched per-version folder paths in sync with `baseFolderName` and `folderLayout`. */
export function applyAutoFolderPaths(
  drafts: DraftVersionTarget[],
  existingTargets: VersionTargetSummaryResponse[],
  existingLibraryIds: string[],
  baseFolderName: string,
  folderLayout: VersionFolderLayout,
): void {
  const base = baseFolderName.trim();
  if (drafts.length === 0) return;

  const countsByLib = new Map<string, number>();
  for (const existing of existingTargets) {
    const libId = String(existing.library_id);
    countsByLib.set(libId, (countsByLib.get(libId) ?? 0) + 1);
  }
  for (const d of drafts) {
    countsByLib.set(d.libraryId, (countsByLib.get(d.libraryId) ?? 0) + 1);
  }

  const seenFirstInLib = new Set<string>(existingLibraryIds);
  for (const d of drafts) {
    if (d.folderPathTouched || d.created) {
      seenFirstInLib.add(d.libraryId);
      continue;
    }
    const multipleInSameLib = (countsByLib.get(d.libraryId) ?? 0) > 1;
    const isSecondaryInLib = seenFirstInLib.has(d.libraryId);
    if (folderLayout === 'separate_folders' && multipleInSameLib && isSecondaryInLib) {
      d.folderPath = suggestSeparateVersionFolderPath(base, d.edition, d.label);
    } else {
      d.folderPath = base;
    }
    seenFirstInLib.add(d.libraryId);
  }
}

/** Maps `draft.key` -> inline validation error when duplicate `(library, label)` or missing fields exist. */
export function validateDraftTargets(
  drafts: DraftVersionTarget[],
  existingTargets: VersionTargetSummaryResponse[],
  libraryNameById: (libId: string) => string | undefined,
): Record<string, string> {
  const errors: Record<string, string> = {};
  const existingKeys = new Set(
    existingTargets.map((t) => `${t.library_id}::${(t.label ?? '').trim().toLowerCase()}`),
  );
  const seenDraftKeys = new Map<string, string[]>();

  for (const d of drafts) {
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
      const libName = libraryNameById(d.libraryId) ?? 'this library';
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
}

/** True when 2+ versions (drafts or existing targets) share the exact same destination folder. */
export function hasSameFolderCollision(
  drafts: DraftVersionTarget[],
  existingTargets: VersionTargetSummaryResponse[],
  baseFolderName: string,
): boolean {
  const seen = new Set<string>();
  for (const existing of existingTargets) {
    const k = `${existing.library_id}::${existing.root_folder_id}::${(existing.folder_path ?? '').trim().toLowerCase()}`;
    seen.add(k);
  }
  for (const d of drafts) {
    const folder = (d.folderPath.trim() || baseFolderName.trim()).toLowerCase();
    const k = `${d.libraryId}::${d.rootFolderId}::${folder}`;
    if (seen.has(k)) return true;
    seen.add(k);
  }
  return false;
}

/**
 * Quality profile draft conversion helpers, cached Simple Mode catalog loader, and active size strategy detection.
 */
import { ref, type Ref } from 'vue';
import {
  getSimpleCatalog,
  type QualityDefinitionResponse,
  type QualityProfileResponse,
  type QualityTierConfig,
  type SimpleAnimePresetDef,
  type SimpleCatalog,
  type SimpleProfileConfig,
  type SimpleQuickFillTemplate,
  type SimpleSizeTierDef,
} from '@/api/quality';
import type { VirtualMediaType } from '@/api/libraries';
import { qualityDisplayLabel } from '@/lib/quality';

export type SizeStrategyKey = 'trash' | 'balanced' | 'compact' | 'relaxed';

export interface SizeStrategyPresetDef {
  key: SizeStrategyKey;
  name: string;
  badge: string;
  tagline: string;
  tiers: readonly SimpleSizeTierDef[];
}

export interface LifecycleStage {
  id: string;
  label: string;
  shortLabel: string;
  hint: string;
  canonical: string;
  tiers: string[];
  group?: string | null;
}

export interface SimplePreset {
  id: string;
  label: string;
  desc: string;
  startStage: string;
  targetStage: string;
}

export interface QuickFillTemplate {
  name: string;
  media: VirtualMediaType;
  preset: string;
}

export interface DraftState {
  id: string;
  name: string;
  media_type: VirtualMediaType;
  language: string;
  mode: 'simple' | 'advanced';
  source: string;
  upgrade_allowed: boolean;
  cutoff_quality: string;
  min_format_score: number;
  cutoff_format_score: number;
  min_upgrade_increment: number;
  qualities: QualityTierConfig[];
  format_scores: Record<string, number>;
  simple_config: SimpleProfileConfig;
}

export const CANONICAL_ORDER = [
  'Remux-2160p',
  'Bluray-2160p',
  'WEBDL-2160p',
  'WEBRip-2160p',
  'Remux-1080p',
  'Bluray-1080p',
  'WEBDL-1080p',
  'WEBRip-1080p',
  'Bluray-720p',
  'WEBDL-720p',
  'WEBRip-720p',
  'HDTV-1080p',
  'HDTV-720p',
  'SD',
  'Telesync',
  'CAM',
] as const;

const simpleCatalogRef = ref<SimpleCatalog | null>(null);
let inflightCatalog: Promise<SimpleCatalog | null> | null = null;

/**
 * Fetches and caches the backend-owned Simple Lifecycle Mode catalog
 * (`GET /api/v1/quality/simple-catalog`) so all quality views share one
 * single source of truth without duplicating stage/preset tables in TypeScript.
 */
export function ensureSimpleCatalog(): Promise<SimpleCatalog | null> {
  if (simpleCatalogRef.value) return Promise.resolve(simpleCatalogRef.value);
  if (!inflightCatalog) {
    inflightCatalog = getSimpleCatalog()
      .then((cat) => {
        simpleCatalogRef.value = cat;
        return cat;
      })
      .catch(() => null)
      .finally(() => {
        inflightCatalog = null;
      });
  }
  return inflightCatalog;
}

export function useSimpleCatalog(): {
  catalog: Ref<SimpleCatalog | null>;
  ensureCatalog: () => Promise<SimpleCatalog | null>;
} {
  void ensureSimpleCatalog();
  return { catalog: simpleCatalogRef, ensureCatalog: ensureSimpleCatalog };
}

export function resetSimpleCatalogCacheForTests(): void {
  simpleCatalogRef.value = null;
  inflightCatalog = null;
}

export function catalogStages(
  catalog: SimpleCatalog | null,
  mediaType: VirtualMediaType | string | undefined,
): LifecycleStage[] {
  if (!catalog) return [];
  const isTv = mediaType === 'series' || mediaType === 'anime';
  const raw = isTv ? catalog.tv_stages : catalog.movie_stages;
  return (raw ?? []).map((s) => ({
    id: s.id,
    label: s.label,
    shortLabel: s.short_label,
    hint: s.hint,
    canonical: s.canonical,
    tiers: s.tiers,
    group: s.group ?? null,
  }));
}

export function catalogPresets(
  catalog: SimpleCatalog | null,
  mediaType: VirtualMediaType | string | undefined,
): SimplePreset[] {
  if (!catalog) return [];
  const raw = mediaType === 'series' ? catalog.tv_presets : catalog.movie_presets;
  return (raw ?? []).map((p) => ({
    id: p.id,
    label: p.label,
    desc: p.desc,
    startStage: p.start_stage,
    targetStage: p.target_stage,
  }));
}

export function catalogQuickFillTemplates(catalog: SimpleCatalog | null): QuickFillTemplate[] {
  return ((catalog?.quick_fill_templates ?? []) as SimpleQuickFillTemplate[]).map((t) => ({
    name: t.name,
    media: t.media as VirtualMediaType,
    preset: t.preset,
  }));
}

export function catalogAnimePresets(catalog: SimpleCatalog | null): SimpleAnimePresetDef[] {
  return catalog?.anime_presets ?? [];
}

export function catalogSizeStrategies(catalog: SimpleCatalog | null): SizeStrategyPresetDef[] {
  return (catalog?.size_strategies ?? []).map((s) => ({
    key: s.key as SizeStrategyKey,
    name: s.name,
    badge: s.badge,
    tagline: s.tagline,
    tiers: s.tiers,
  }));
}

function approxEq(a: number | null | undefined, b: number | null | undefined): boolean {
  if (a == null && b == null) return true;
  if (a == null || b == null) return false;
  return Math.abs(a - b) < 0.2;
}

export function detectActiveSizeStrategy(
  definitions: QualityDefinitionResponse[],
  strategies: readonly SizeStrategyPresetDef[] = catalogSizeStrategies(simpleCatalogRef.value),
): SizeStrategyKey | 'custom' {
  if (!definitions.length || !strategies.length) return 'custom';
  const defByTier = new Map<string, QualityDefinitionResponse>();
  for (const d of definitions) {
    defByTier.set(d.quality_name.toLowerCase(), d);
  }
  for (const preset of strategies) {
    let checked = 0;
    let allMatch = true;
    for (const tier of preset.tiers) {
      const def = defByTier.get(tier.name.toLowerCase());
      if (!def) continue;
      checked++;
      if (
        !approxEq(def.min_mb_per_min, tier.min_mb_per_min) ||
        !approxEq(def.max_mb_per_min, tier.max_mb_per_min)
      ) {
        allMatch = false;
        break;
      }
    }
    if (allMatch && checked > 0) {
      return preset.key;
    }
  }
  return 'custom';
}

export function defaultSimpleConfig(enabled: boolean): SimpleProfileConfig {
  return {
    enabled,
    codec: 'any',
    language: 'english_prefer',
    prefer_hdr: true,
    avoid_incompatible: true,
    prefer_surround: false,
    block_junk: true,
    block_known_bad_groups: true,
    avoid_groups: [],
    prefer_groups: [],
    anime_preset: null,
    prefer_seadex: false,
  };
}

export function stageGroupForTier(stages: LifecycleStage[], tierName: string): string | null {
  const lower = tierName.toLowerCase();
  const stage = stages.find((s) => s.tiers.some((t) => t.toLowerCase() === lower));
  return stage?.group ?? null;
}

export function defaultTiers(allowedNames: string[], stages?: LifecycleStage[]): QualityTierConfig[] {
  const allowedSet = new Set(allowedNames.map((n) => n.toLowerCase()));
  return CANONICAL_ORDER.map((name) => ({
    name,
    allowed: allowedSet.has(name.toLowerCase()),
    min_mb_per_min: null,
    max_mb_per_min: null,
    preferred_mb_per_min: null,
    group: stages ? stageGroupForTier(stages, name) : null,
  }));
}

export function toDraft(
  p: QualityProfileResponse,
  stages: LifecycleStage[] = catalogStages(simpleCatalogRef.value, p.media_type),
): DraftState {
  let existingQualities: QualityTierConfig[];
  if (p.mode === 'simple') {
    const byName = new Map<string, QualityTierConfig>();
    for (const q of p.qualities ?? []) {
      byName.set(q.name.toLowerCase(), { ...q });
    }
    const canonicalSet = new Set<string>(CANONICAL_ORDER.map((n) => n.toLowerCase()));
    existingQualities = CANONICAL_ORDER.map((name) => {
      const existing = byName.get(name.toLowerCase());
      const resolvedGroup = stages.length > 0 ? stageGroupForTier(stages, name) : (existing?.group ?? null);
      if (existing) {
        return { ...existing, group: resolvedGroup };
      }
      return {
        name,
        allowed: false,
        min_mb_per_min: null,
        max_mb_per_min: null,
        preferred_mb_per_min: null,
        group: resolvedGroup,
      };
    });
    for (const q of p.qualities ?? []) {
      if (!canonicalSet.has(q.name.toLowerCase())) {
        existingQualities.push({
          ...q,
          group: stages.length > 0 ? stageGroupForTier(stages, q.name) : (q.group ?? null),
        });
      }
    }
  } else {
    existingQualities = p.qualities?.length ? p.qualities.map((q) => ({ ...q })) : [];
    for (const name of CANONICAL_ORDER) {
      if (!existingQualities.some((q) => q.name.toLowerCase() === name.toLowerCase())) {
        existingQualities.push({
          name,
          allowed: false,
          min_mb_per_min: null,
          max_mb_per_min: null,
          preferred_mb_per_min: null,
          group: null,
        });
      }
    }
  }
  const simpleCfg = p.simple_config
    ? {
        ...defaultSimpleConfig(p.mode === 'simple'),
        ...p.simple_config,
        avoid_groups: [...(p.simple_config.avoid_groups ?? [])],
        prefer_groups: [...(p.simple_config.prefer_groups ?? [])],
      }
    : defaultSimpleConfig(p.mode === 'simple');

  return {
    id: String(p.id),
    name: p.name,
    media_type: p.media_type,
    language: p.language || 'any',
    mode: p.mode,
    source: p.source,
    upgrade_allowed: p.upgrade_allowed,
    cutoff_quality: p.cutoff_quality,
    min_format_score: p.min_format_score,
    cutoff_format_score: p.cutoff_format_score,
    min_upgrade_increment: p.min_upgrade_increment || 1,
    qualities: existingQualities,
    format_scores: { ...(p.format_scores ?? {}) },
    simple_config: simpleCfg,
  };
}

export function isCutoffAllowed(qualities: QualityTierConfig[], cutoff: string): boolean {
  const target = cutoff.trim().toLowerCase();
  if (!target) return false;
  const direct = qualities.find((q) => q.name.toLowerCase() === target);
  if (direct) return direct.allowed;
  return qualities.some((q) => q.allowed && q.group?.trim().toLowerCase() === target);
}

export function resolveEffectiveCutoff(
  qualities: QualityTierConfig[],
  cutoff: string,
  stages: LifecycleStage[] = [],
): string {
  const target = cutoff.trim();
  if (isCutoffAllowed(qualities, target)) return target;
  const lower = target.toLowerCase();
  const disallowedTier = qualities.find((q) => q.name.toLowerCase() === lower);
  const groupName = disallowedTier?.group?.trim().toLowerCase();
  if (groupName) {
    const sibling = qualities.find(
      (q) => q.allowed && q.group?.trim().toLowerCase() === groupName,
    );
    if (sibling) return sibling.name;
  }
  const allowedStages = stages.filter((s) => {
    const tierSet = new Set(s.tiers.map((t) => t.toLowerCase()));
    return qualities.some((q) => q.allowed && tierSet.has(q.name.toLowerCase()));
  });
  const topStage = allowedStages[allowedStages.length - 1];
  if (topStage) {
    const canonicalAllowed = topStage.tiers.find(
      (t) =>
        t.toLowerCase() === topStage.canonical.toLowerCase() &&
        qualities.some((q) => q.allowed && q.name.toLowerCase() === t.toLowerCase()),
    );
    if (canonicalAllowed) return canonicalAllowed;
    const firstAllowed = topStage.tiers.find((t) =>
      qualities.some((q) => q.allowed && q.name.toLowerCase() === t.toLowerCase()),
    );
    if (firstAllowed) return firstAllowed;
  }
  const highest = qualities.find((q) => q.allowed);
  return highest?.name ?? target;
}

export function profileTargetLabel(p: QualityProfileResponse): string {
  const allowed = (p.qualities ?? []).filter((q) => q.allowed);
  if (!allowed.length) return 'No qualities';
  const effectiveCutoff = resolveEffectiveCutoff(p.qualities ?? [], p.cutoff_quality);
  const highest = qualityDisplayLabel(allowed[0].name);
  const lowest = allowed[allowed.length - 1].name;
  if (
    allowed.length > 1 &&
    effectiveCutoff.toLowerCase() === lowest.toLowerCase() &&
    p.mode !== 'simple' &&
    p.cutoff_format_score > 0
  ) {
    return `Up to ${highest}`;
  }
  return `Target: ${qualityDisplayLabel(effectiveCutoff)}`;
}

export function stageIndexForTier(stages: LifecycleStage[], tierName: string): number {
  const lower = tierName.trim().toLowerCase();
  const idx = stages.findIndex(
    (s) =>
      s.tiers.some((t) => t.toLowerCase() === lower) ||
      (s.group !== null && s.group !== undefined && s.group.trim().toLowerCase() === lower),
  );
  return idx >= 0 ? idx : Math.min(3, stages.length - 1);
}

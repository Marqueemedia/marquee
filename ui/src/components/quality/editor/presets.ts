/**
 * Quality profile draft conversion helpers, cached Simple Mode catalog v2 loader, and
 * media-scoped active size strategy detection.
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
export type SizeScopeKey = 'movie' | 'tv_weekly' | 'tv_daily' | 'anime';

export interface SizeStrategyPresetDef {
  key: SizeStrategyKey;
  name: string;
  badge: string;
  tagline: string;
  tiers: readonly SimpleSizeTierDef[];
  tiersByScope: Record<SizeScopeKey, readonly SimpleSizeTierDef[]>;
}

export interface LifecycleStage {
  id: string;
  label: string;
  shortLabel: string;
  hint: string;
  canonical: string;
  tiers: string[];
  defaultAllowedTiers: string[] | null;
  group?: string | null;
}

export interface SimplePreset {
  id: string;
  label: string;
  defaultLabel: string | null;
  desc: string;
  startStage: string;
  targetStage: string;
}

export interface QuickFillTemplate {
  name: string;
  media: VirtualMediaType;
  preset: string;
  defaultLabel: string | null;
}

export interface DraftState {
  id: string;
  name: string;
  default_label: string;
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
  'HDTV-2160p',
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

export const FALLBACK_LANGUAGES = [
  'English',
  'Spanish',
  'Spanish (Latino)',
  'French',
  'German',
  'Italian',
  'Portuguese',
  'Portuguese (Brazil)',
  'Japanese',
  'Korean',
  'Chinese',
  'Dutch',
  'Polish',
  'Swedish',
  'Norwegian',
  'Danish',
  'Finnish',
  'Russian',
  'Ukrainian',
  'Turkish',
  'Arabic',
  'Hindi',
] as const;

const simpleCatalogRef = ref<SimpleCatalog | null>(null);
let inflightCatalog: Promise<SimpleCatalog | null> | null = null;

/** Fetches and caches `GET /api/v1/quality/simple-catalog`. */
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

export function sizeScopeForDraft(
  mediaType: VirtualMediaType | string | undefined,
  archetype?: string,
): SizeScopeKey {
  const arch = (archetype ?? '').trim().toLowerCase();
  if (arch === 'tv_daily') return 'tv_daily';
  if (arch === 'anime_series' || arch === 'anime_movie' || mediaType === 'anime') return 'anime';
  if (arch === 'tv_weekly' || mediaType === 'series') return 'tv_weekly';
  return 'movie';
}

export function catalogStages(
  catalog: SimpleCatalog | null,
  mediaType: VirtualMediaType | string | undefined,
  archetype?: string,
): LifecycleStage[] {
  if (!catalog) return [];
  const arch = (archetype ?? '').trim().toLowerCase();
  const isDaily = arch === 'tv_daily' && (catalog.daily_tv_stages?.length ?? 0) > 0;
  const isTv = mediaType === 'series' || mediaType === 'anime';
  const raw = isDaily ? catalog.daily_tv_stages : isTv ? catalog.tv_stages : catalog.movie_stages;
  return (raw ?? []).map((s) => ({
    id: s.id,
    label: s.label,
    shortLabel: s.short_label,
    hint: s.hint,
    canonical: s.canonical,
    tiers: s.tiers,
    defaultAllowedTiers: s.default_allowed_tiers ?? null,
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
    defaultLabel: p.default_label ?? null,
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
    defaultLabel: t.default_label ?? null,
  }));
}

export function catalogAnimePresets(catalog: SimpleCatalog | null): SimpleAnimePresetDef[] {
  return catalog?.anime_presets ?? [];
}

export function catalogSupportedLanguages(catalog: SimpleCatalog | null): readonly string[] {
  return catalog?.supported_languages?.length ? catalog.supported_languages : FALLBACK_LANGUAGES;
}

export function catalogSizeStrategies(catalog: SimpleCatalog | null): SizeStrategyPresetDef[] {
  return (catalog?.size_strategies ?? []).map((s) => ({
    key: s.key as SizeStrategyKey,
    name: s.name,
    badge: s.badge,
    tagline: s.tagline,
    tiers: s.tiers,
    tiersByScope: {
      movie: s.tiers_by_scope?.movie ?? s.tiers,
      tv_weekly: s.tiers_by_scope?.tv_weekly ?? s.tiers,
      tv_daily: s.tiers_by_scope?.tv_daily ?? s.tiers_by_scope?.tv_weekly ?? s.tiers,
      anime: s.tiers_by_scope?.anime ?? s.tiers_by_scope?.tv_weekly ?? s.tiers,
    },
  }));
}

function approxEq(a: number | null | undefined, b: number | null | undefined): boolean {
  if (a == null && b == null) return true;
  if (a == null || b == null) return false;
  return Math.abs(a - b) < 0.2;
}

/**
 * Matches global `quality_definitions` against the backend-calibrated `tiers_by_scope` curve
 * for the active `mediaType` (`movie` vs `tv_weekly` / `anime`) so TV/Anime never falsely badge `CUSTOM`.
 */
export function detectActiveSizeStrategy(
  definitions: QualityDefinitionResponse[],
  strategies: readonly SizeStrategyPresetDef[] = catalogSizeStrategies(simpleCatalogRef.value),
  scope: SizeScopeKey = 'movie',
): SizeStrategyKey | 'custom' {
  if (!definitions.length || !strategies.length) return 'custom';
  const defByTier = new Map<string, QualityDefinitionResponse>();
  for (const d of definitions) {
    defByTier.set(d.quality_name.toLowerCase(), d);
  }
  for (const preset of strategies) {
    const scopeTiers = preset.tiersByScope?.[scope] ?? preset.tiers;
    let checked = 0;
    let allMatch = true;
    for (const tier of scopeTiers) {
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
  return defaultSimpleConfigForMedia('movie', enabled);
}

export function defaultSimpleConfigForMedia(
  mediaType: VirtualMediaType | string | undefined,
  enabled = true,
  presetId?: string,
): SimpleProfileConfig {
  const isAnime = mediaType === 'anime';
  const isSeries = mediaType === 'series';
  const archetype =
    presetId === 'tv_daily'
      ? 'tv_daily'
      : presetId === 'anime_movie'
        ? 'anime_movie'
        : presetId === 'kids_movie' || presetId === 'kids_tv'
          ? 'kids_family'
          : isAnime
            ? 'anime_series'
            : isSeries
              ? 'tv_weekly'
              : 'movie';
  return {
    enabled,
    archetype,
    size_strategy:
      presetId === 'kids_movie' || presetId === 'kids_tv' || presetId === 'tv_daily'
        ? 'compact'
        : presetId === 'movie_4k_living' || presetId === 'movie_4k_only' || presetId === 'movie_collector' || isAnime
          ? 'trash'
          : 'balanced',
    include_remux: presetId === 'movie_collector' || presetId === 'archival_bd',
    preference_upgrade_mode:
      presetId === 'tv_daily' || presetId === 'subbed_fast' ? 'tiebreak_only' : 'major_improvements',
    codec:
      presetId === 'kids_movie' || presetId === 'kids_tv'
        ? 'h264'
        : isAnime || presetId === 'anime_movie'
          ? 'h265'
          : 'smart',
    hdr_mode:
      presetId === 'movie_4k_living' || presetId === 'movie_4k_only' || presetId === 'movie_collector' || presetId === 'tv_4k_prestige'
        ? 'prefer_dv_hdr10_fallback'
        : 'neutral',
    block_av1: true,
    audio_mode:
      presetId === 'movie_collector'
        ? 'home_theater_lossless'
        : presetId === 'kids_movie' || presetId === 'kids_tv'
          ? 'stereo_safe'
          : presetId === 'tv_daily' || presetId === 'movie_asap'
            ? 'any'
            : 'streaming_surround',
    primary_language: 'English',
    foreign_audio_policy:
      presetId === 'kids_movie' || presetId === 'kids_tv' || presetId === 'dub_only'
        ? 'require_primary'
        : 'original_with_subs',
    edition_preference: 'any',
    block_junk: true,
    block_known_bad_groups: true,
    avoid_groups: [],
    prefer_groups: [],
    anime_preset: isAnime ? (presetId ?? 'subbed_fast') : null,
    prefer_seadex: isAnime || presetId === 'anime_movie',
  };
}

export function isRemuxTier(tierName: string): boolean {
  return tierName.trim().toLowerCase().startsWith('remux-');
}

export function stageDefaultAllowedTiers(stage: LifecycleStage, includeRemux: boolean): string[] {
  if (includeRemux) return [...stage.tiers];
  if (stage.defaultAllowedTiers?.length) return [...stage.defaultAllowedTiers];
  const nonRemux = stage.tiers.filter((t) => !isRemuxTier(t));
  return nonRemux.length ? nonRemux : [...stage.tiers];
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
  stages: LifecycleStage[] = catalogStages(
    simpleCatalogRef.value,
    p.media_type,
    p.simple_config?.archetype,
  ),
): DraftState {
  const baseSimple = defaultSimpleConfigForMedia(p.media_type, p.mode === 'simple');
  const simpleCfg: SimpleProfileConfig = p.simple_config
    ? {
        ...baseSimple,
        ...p.simple_config,
        avoid_groups: [...(p.simple_config.avoid_groups ?? [])],
        prefer_groups: [...(p.simple_config.prefer_groups ?? [])],
      }
    : baseSimple;
  const resolvedStages =
    stages.length > 0
      ? stages
      : catalogStages(simpleCatalogRef.value, p.media_type, simpleCfg.archetype);

  let existingQualities: QualityTierConfig[];
  if (p.mode === 'simple') {
    const byName = new Map<string, QualityTierConfig>();
    for (const q of p.qualities ?? []) {
      byName.set(q.name.toLowerCase(), { ...q });
    }
    const canonicalSet = new Set<string>(CANONICAL_ORDER.map((n) => n.toLowerCase()));
    existingQualities = CANONICAL_ORDER.map((name) => {
      const existing = byName.get(name.toLowerCase());
      const resolvedGroup =
        resolvedStages.length > 0
          ? stageGroupForTier(resolvedStages, name)
          : (existing?.group ?? null);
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
          group:
            resolvedStages.length > 0
              ? stageGroupForTier(resolvedStages, q.name)
              : (q.group ?? null),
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

  return {
    id: String(p.id),
    name: p.name,
    default_label: p.default_label ?? '',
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
  return idx >= 0 ? idx : Math.min(3, Math.max(0, stages.length - 1));
}

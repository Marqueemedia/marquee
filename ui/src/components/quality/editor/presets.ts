import type {
  AnimeSimplePreset,
  QualityDefinitionResponse,
  QualityProfileResponse,
  QualityTierConfig,
  SimpleProfileConfig,
  SimpleSizeTierDef,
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

export const SIZE_STRATEGY_PRESETS: SizeStrategyPresetDef[] = [
  {
    key: 'trash',
    name: 'TRaSH Guides',
    badge: 'Recommended',
    tagline:
      'Community-tested floors & ceilings that block micro-encodes without clipping high-bitrate discs.',
    tiers: [
      { name: 'Remux-2160p', min_mb_per_min: 187.4, max_mb_per_min: null },
      { name: 'Bluray-2160p', min_mb_per_min: 102.0, max_mb_per_min: null },
      { name: 'WEBDL-2160p', min_mb_per_min: 34.5, max_mb_per_min: null },
      { name: 'WEBRip-2160p', min_mb_per_min: 34.5, max_mb_per_min: null },
      { name: 'Remux-1080p', min_mb_per_min: 102.0, max_mb_per_min: null },
      { name: 'Bluray-1080p', min_mb_per_min: 50.8, max_mb_per_min: 255.0 },
      { name: 'WEBDL-1080p', min_mb_per_min: 12.5, max_mb_per_min: 137.3 },
      { name: 'WEBRip-1080p', min_mb_per_min: 12.5, max_mb_per_min: 137.3 },
      { name: 'Bluray-720p', min_mb_per_min: 25.7, max_mb_per_min: 137.3 },
      { name: 'WEBDL-720p', min_mb_per_min: 12.5, max_mb_per_min: 137.3 },
      { name: 'WEBRip-720p', min_mb_per_min: 12.5, max_mb_per_min: 137.3 },
      { name: 'HDTV-1080p', min_mb_per_min: 15.0, max_mb_per_min: 137.3 },
      { name: 'HDTV-720p', min_mb_per_min: 10.0, max_mb_per_min: 68.0 },
      { name: 'SD', min_mb_per_min: 2.0, max_mb_per_min: 40.0 },
      { name: 'Telesync', min_mb_per_min: 0.5, max_mb_per_min: 30.0 },
      { name: 'CAM', min_mb_per_min: 0.5, max_mb_per_min: 25.0 },
    ],
  },
  {
    key: 'balanced',
    name: 'Balanced',
    badge: 'Everyday',
    tagline: 'Moderate caps for mixed 1080p/4K libraries with predictable disk usage.',
    tiers: [
      { name: 'Remux-2160p', min_mb_per_min: 180.0, max_mb_per_min: 520.0 },
      { name: 'Bluray-2160p', min_mb_per_min: 80.0, max_mb_per_min: 260.0 },
      { name: 'WEBDL-2160p', min_mb_per_min: 30.0, max_mb_per_min: 180.0 },
      { name: 'WEBRip-2160p', min_mb_per_min: 25.0, max_mb_per_min: 160.0 },
      { name: 'Remux-1080p', min_mb_per_min: 90.0, max_mb_per_min: 260.0 },
      { name: 'Bluray-1080p', min_mb_per_min: 35.0, max_mb_per_min: 150.0 },
      { name: 'WEBDL-1080p', min_mb_per_min: 12.0, max_mb_per_min: 95.0 },
      { name: 'WEBRip-1080p', min_mb_per_min: 12.0, max_mb_per_min: 85.0 },
      { name: 'Bluray-720p', min_mb_per_min: 18.0, max_mb_per_min: 80.0 },
      { name: 'WEBDL-720p', min_mb_per_min: 10.0, max_mb_per_min: 60.0 },
      { name: 'WEBRip-720p', min_mb_per_min: 10.0, max_mb_per_min: 55.0 },
      { name: 'HDTV-1080p', min_mb_per_min: 10.0, max_mb_per_min: 80.0 },
      { name: 'HDTV-720p', min_mb_per_min: 8.0, max_mb_per_min: 50.0 },
      { name: 'SD', min_mb_per_min: 2.0, max_mb_per_min: 30.0 },
      { name: 'Telesync', min_mb_per_min: 0.5, max_mb_per_min: 30.0 },
      { name: 'CAM', min_mb_per_min: 0.5, max_mb_per_min: 25.0 },
    ],
  },
  {
    key: 'compact',
    name: 'Compact',
    badge: 'Space Saver',
    tagline: 'Tighter ceilings tuned for x265 / smaller NAS pools.',
    tiers: [
      { name: 'Remux-2160p', min_mb_per_min: 150.0, max_mb_per_min: 400.0 },
      { name: 'Bluray-2160p', min_mb_per_min: 40.0, max_mb_per_min: 160.0 },
      { name: 'WEBDL-2160p', min_mb_per_min: 20.0, max_mb_per_min: 110.0 },
      { name: 'WEBRip-2160p', min_mb_per_min: 18.0, max_mb_per_min: 100.0 },
      { name: 'Remux-1080p', min_mb_per_min: 70.0, max_mb_per_min: 180.0 },
      { name: 'Bluray-1080p', min_mb_per_min: 15.0, max_mb_per_min: 85.0 },
      { name: 'WEBDL-1080p', min_mb_per_min: 8.0, max_mb_per_min: 55.0 },
      { name: 'WEBRip-1080p', min_mb_per_min: 8.0, max_mb_per_min: 45.0 },
      { name: 'Bluray-720p', min_mb_per_min: 10.0, max_mb_per_min: 45.0 },
      { name: 'WEBDL-720p', min_mb_per_min: 6.0, max_mb_per_min: 35.0 },
      { name: 'WEBRip-720p', min_mb_per_min: 6.0, max_mb_per_min: 30.0 },
      { name: 'HDTV-1080p', min_mb_per_min: 8.0, max_mb_per_min: 50.0 },
      { name: 'HDTV-720p', min_mb_per_min: 5.0, max_mb_per_min: 30.0 },
      { name: 'SD', min_mb_per_min: 1.5, max_mb_per_min: 20.0 },
      { name: 'Telesync', min_mb_per_min: 0.5, max_mb_per_min: 25.0 },
      { name: 'CAM', min_mb_per_min: 0.5, max_mb_per_min: 20.0 },
    ],
  },
  {
    key: 'relaxed',
    name: 'Relaxed',
    badge: 'Permissive',
    tagline:
      'Safety floors only — unlimited maximums so Remux & IMAX releases never get rejected.',
    tiers: [
      { name: 'Remux-2160p', min_mb_per_min: 60.0, max_mb_per_min: null },
      { name: 'Bluray-2160p', min_mb_per_min: 10.0, max_mb_per_min: null },
      { name: 'WEBDL-2160p', min_mb_per_min: 8.0, max_mb_per_min: null },
      { name: 'WEBRip-2160p', min_mb_per_min: 8.0, max_mb_per_min: null },
      { name: 'Remux-1080p', min_mb_per_min: 40.0, max_mb_per_min: null },
      { name: 'Bluray-1080p', min_mb_per_min: 5.0, max_mb_per_min: null },
      { name: 'WEBDL-1080p', min_mb_per_min: 4.0, max_mb_per_min: null },
      { name: 'WEBRip-1080p', min_mb_per_min: 4.0, max_mb_per_min: null },
      { name: 'Bluray-720p', min_mb_per_min: 3.0, max_mb_per_min: null },
      { name: 'WEBDL-720p', min_mb_per_min: 2.0, max_mb_per_min: null },
      { name: 'WEBRip-720p', min_mb_per_min: 2.0, max_mb_per_min: null },
      { name: 'HDTV-1080p', min_mb_per_min: 3.0, max_mb_per_min: null },
      { name: 'HDTV-720p', min_mb_per_min: 2.0, max_mb_per_min: null },
      { name: 'SD', min_mb_per_min: 1.0, max_mb_per_min: null },
      { name: 'Telesync', min_mb_per_min: 0.5, max_mb_per_min: null },
      { name: 'CAM', min_mb_per_min: 0.5, max_mb_per_min: null },
    ],
  },
];

function approxEq(a: number | null | undefined, b: number | null | undefined): boolean {
  if (a == null && b == null) return true;
  if (a == null || b == null) return false;
  return Math.abs(a - b) < 0.2;
}

export function detectActiveSizeStrategy(
  definitions: QualityDefinitionResponse[],
): SizeStrategyKey | 'custom' {
  if (!definitions.length) return 'custom';
  const defByTier = new Map<string, QualityDefinitionResponse>();
  for (const d of definitions) {
    defByTier.set(d.quality_name.toLowerCase(), d);
  }
  for (const preset of SIZE_STRATEGY_PRESETS) {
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

export interface LifecycleStage {
  id: string;
  label: string;
  shortLabel: string;
  hint: string;
  canonical: string;
  tiers: string[];
  group?: string | null;
}

export const MOVIE_STAGES: LifecycleStage[] = [
  { id: 'cam', label: 'CAM / Workprint', shortLabel: 'CAM / WP', hint: 'Rough theater / workprint rips', canonical: 'CAM', tiers: ['CAM'] },
  { id: 'telesync', label: 'Telesync / Screener', shortLabel: 'TS / Screener', hint: 'TS, TC, DVDSCR early leaks', canonical: 'Telesync', tiers: ['Telesync'] },
  { id: 'sd', label: 'SD / DVD', shortLabel: 'SD / DVD', hint: '480p / DVD releases', canonical: 'SD', tiers: ['SD'] },
  { id: '720p', label: '720p HD', shortLabel: '720p', hint: '720p WEB / Blu-ray', canonical: 'WEBDL-720p', tiers: ['Bluray-720p', 'WEBDL-720p', 'WEBRip-720p'], group: '720p HD' },
  { id: '1080p_web', label: '1080p WEB-DL', shortLabel: '1080p WEB', hint: 'Streaming release (Netflix, Apple, Amazon)', canonical: 'WEBDL-1080p', tiers: ['WEBDL-1080p', 'WEBRip-1080p'], group: 'WEB 1080p' },
  { id: '1080p_bluray', label: '1080p Blu-ray', shortLabel: '1080p Disc', hint: 'Physical disc encode & remux', canonical: 'Bluray-1080p', tiers: ['Remux-1080p', 'Bluray-1080p'], group: 'Bluray 1080p' },
  { id: '4k_web', label: '4K WEB-DL', shortLabel: '4K WEB', hint: '4K HDR streaming release', canonical: 'WEBDL-2160p', tiers: ['WEBDL-2160p', 'WEBRip-2160p'], group: 'WEB 2160p' },
  { id: '4k_bluray', label: '4K Blu-ray', shortLabel: '4K Disc', hint: 'UHD Blu-ray encode', canonical: 'Bluray-2160p', tiers: ['Bluray-2160p'] },
  { id: '4k_remux', label: '4K Remux', shortLabel: '4K Remux', hint: 'Lossless untouched UHD disc', canonical: 'Remux-2160p', tiers: ['Remux-2160p'] },
];

export const TV_STAGES: LifecycleStage[] = [
  { id: 'sd_tv', label: 'SD / 720p HDTV', shortLabel: 'SD / HDTV', hint: 'Fastest broadcast capture', canonical: 'HDTV-720p', tiers: ['HDTV-720p', 'SD'], group: 'SD / HDTV' },
  { id: '720p_web', label: '720p WEB-DL', shortLabel: '720p WEB', hint: 'Compact 720p streaming', canonical: 'WEBDL-720p', tiers: ['Bluray-720p', 'WEBDL-720p', 'WEBRip-720p'], group: 'WEB 720p' },
  { id: '1080p_hdtv', label: '1080p HDTV', shortLabel: '1080p TV', hint: 'Air-night 1080p broadcast', canonical: 'HDTV-1080p', tiers: ['HDTV-1080p'] },
  { id: '1080p_web', label: '1080p WEB-DL', shortLabel: '1080p WEB', hint: 'Clean streaming episode (recommended)', canonical: 'WEBDL-1080p', tiers: ['WEBDL-1080p', 'WEBRip-1080p'], group: 'WEB 1080p' },
  { id: '1080p_bluray', label: '1080p Blu-ray', shortLabel: '1080p Disc', hint: 'Season boxset Blu-ray upgrade', canonical: 'Bluray-1080p', tiers: ['Remux-1080p', 'Bluray-1080p'], group: 'Bluray 1080p' },
  { id: '4k_web', label: '4K WEB-DL', shortLabel: '4K WEB', hint: '4K HDR streaming (Apple TV+, Netflix)', canonical: 'WEBDL-2160p', tiers: ['WEBDL-2160p', 'WEBRip-2160p'], group: 'WEB 2160p' },
  { id: '4k_bluray', label: '4K Blu-ray', shortLabel: '4K Disc', hint: '4K UHD season boxset', canonical: 'Bluray-2160p', tiers: ['Remux-2160p', 'Bluray-2160p'], group: 'Bluray 2160p' },
];

export interface SimplePreset {
  id: string;
  label: string;
  desc: string;
  startStage: string;
  targetStage: string;
}

export const MOVIE_PRESETS: SimplePreset[] = [
  { id: 'movie_asap', label: 'Watch ASAP', desc: 'CAM → 1080p WEB', startStage: 'cam', targetStage: '1080p_web' },
  { id: 'movie_1080p', label: '1080p Only', desc: '1080p WEB → 1080p Disc', startStage: '1080p_web', targetStage: '1080p_bluray' },
  { id: 'movie_4k_only', label: '4K Only', desc: '4K WEB → 4K Disc', startStage: '4k_web', targetStage: '4k_bluray' },
  { id: 'movie_4k_living', label: '4K Living Room', desc: '1080p WEB → 4K WEB', startStage: '1080p_web', targetStage: '4k_web' },
  { id: 'movie_collector', label: 'Collector', desc: '1080p WEB → 4K Remux', startStage: '1080p_web', targetStage: '4k_remux' },
];

export const TV_PRESETS: SimplePreset[] = [
  { id: 'tv_airnight', label: 'Air-Night Fast', desc: '720p WEB → 1080p WEB', startStage: '720p_web', targetStage: '1080p_web' },
  { id: 'tv_1080p_stream', label: '1080p Streaming', desc: '1080p WEB only', startStage: '1080p_web', targetStage: '1080p_web' },
  { id: 'tv_1080p_archive', label: '1080p Archive', desc: '1080p WEB → 1080p Disc', startStage: '1080p_web', targetStage: '1080p_bluray' },
  { id: 'tv_4k_prestige', label: '4K Prestige TV', desc: '1080p WEB → 4K WEB', startStage: '1080p_web', targetStage: '4k_web' },
];

export const QUICK_FILL_TEMPLATES = [
  { name: '1080p Movies', media: 'movie' as VirtualMediaType, preset: 'movie_1080p' },
  { name: '4K Movies', media: 'movie' as VirtualMediaType, preset: 'movie_4k_only' },
  { name: 'Watch ASAP (Movies)', media: 'movie' as VirtualMediaType, preset: 'movie_asap' },
  { name: '4K Living Room', media: 'movie' as VirtualMediaType, preset: 'movie_4k_living' },
  { name: 'TV Air-Night', media: 'series' as VirtualMediaType, preset: 'tv_airnight' },
  { name: '4K Prestige TV', media: 'series' as VirtualMediaType, preset: 'tv_4k_prestige' },
  { name: 'Anime Subbed Fast', media: 'anime' as VirtualMediaType, preset: 'subbed_fast' },
  { name: 'Anime Dual Audio', media: 'anime' as VirtualMediaType, preset: 'dual_audio' },
];

export const ANIME_PRESETS_FALLBACK: AnimeSimplePreset[] = [
  {
    id: 'subbed_fast',
    name: 'Anime — Subbed Fast (Weekly)',
    description:
      'Grabs trusted weekly simulcast groups (SubsPlease, Erai-raws, EMBER, Judas) immediately on air and blocks raw/low-quality uploads.',
    recommended_cutoff: 'WEBDL-1080p',
    config: {
      enabled: true,
      codec: 'any',
      language: 'any',
      prefer_hdr: false,
      avoid_incompatible: true,
      prefer_surround: false,
      block_junk: true,
      block_known_bad_groups: true,
      avoid_groups: [],
      prefer_groups: [
        'SubsPlease',
        'Erai-raws',
        'ASW',
        'EMBER',
        'VARYG',
        'Judas',
        'DKB',
        'Tsundere-Raws',
      ],
      anime_preset: 'subbed_fast',
      prefer_seadex: false,
    },
  },
  {
    id: 'dual_audio',
    name: 'Anime — Subbed → Dual Audio Upgrade',
    description:
      'Grabs weekly subbed releases on air day, then automatically upgrades when a Dual Audio or Blu-ray release drops (+2000 Dual Audio boost).',
    recommended_cutoff: 'Bluray-1080p',
    config: {
      enabled: true,
      codec: 'any',
      language: 'any',
      prefer_hdr: false,
      avoid_incompatible: true,
      prefer_surround: false,
      block_junk: true,
      block_known_bad_groups: true,
      avoid_groups: [],
      prefer_groups: [
        'SubsPlease',
        'Erai-raws',
        'ASW',
        'EMBER',
        'VARYG',
        'Judas',
        'DKB',
        'Tsundere-Raws',
      ],
      anime_preset: 'dual_audio',
      prefer_seadex: true,
    },
  },
  {
    id: 'archival_bd',
    name: 'Anime — Archival / SeaDex Best',
    description:
      'Prioritizes SeaDex-verified Best Blu-ray releases (+3000), 10-bit encodes, FLAC audio, and Uncensored cuts.',
    recommended_cutoff: 'Bluray-1080p',
    config: {
      enabled: true,
      codec: 'any',
      language: 'any',
      prefer_hdr: false,
      avoid_incompatible: true,
      prefer_surround: false,
      block_junk: true,
      block_known_bad_groups: true,
      avoid_groups: [],
      prefer_groups: [],
      anime_preset: 'archival_bd',
      prefer_seadex: true,
    },
  },
];

export interface DraftState {
  id: string;
  name: string;
  media_type: VirtualMediaType;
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
    group: stages ? stageGroupForTier(stages, name) : null,
  }));
}

export function toDraft(p: QualityProfileResponse): DraftState {
  const stages = p.media_type === 'series' || p.media_type === 'anime' ? TV_STAGES : MOVIE_STAGES;
  const existingQualities = p.qualities?.length ? p.qualities.map((q) => ({ ...q })) : [];
  for (const name of CANONICAL_ORDER) {
    if (!existingQualities.some((q) => q.name.toLowerCase() === name.toLowerCase())) {
      existingQualities.push({
        name,
        allowed: false,
        min_mb_per_min: null,
        max_mb_per_min: null,
        group: p.mode === 'simple' ? stageGroupForTier(stages, name) : null,
      });
    }
  }
  if (p.mode === 'simple') {
    for (const q of existingQualities) {
      if (!q.group) {
        q.group = stageGroupForTier(stages, q.name);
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

export function profileTargetLabel(p: QualityProfileResponse): string {
  const allowed = (p.qualities ?? []).filter((q) => q.allowed);
  if (!allowed.length) return 'No qualities';
  const highest = qualityDisplayLabel(allowed[0].name);
  const lowest = allowed[allowed.length - 1].name;
  if (
    allowed.length > 1 &&
    p.cutoff_quality.toLowerCase() === lowest.toLowerCase() &&
    p.mode !== 'simple' &&
    p.cutoff_format_score > 0
  ) {
    return `Up to ${highest}`;
  }
  return `Target: ${qualityDisplayLabel(p.cutoff_quality)}`;
}

export function stageIndexForTier(stages: LifecycleStage[], tierName: string): number {
  const lower = tierName.toLowerCase();
  const idx = stages.findIndex((s) => s.tiers.some((t) => t.toLowerCase() === lower));
  return idx >= 0 ? idx : Math.min(3, stages.length - 1);
}

/**
 * Pure display and scoring helpers for quality tiers, profiles, custom formats, and size limits.
 *
 * Maps numeric custom-format scores to stance presets, groups quality categories, formats MB/min
 * size limits, and provides condition-type metadata for the Quality Settings editors.
 */
export interface StanceOption {
  key: 'never' | 'avoid' | 'ignore' | 'prefer' | 'top';
  label: string;
  score: number;
}

export const STANCES: StanceOption[] = [
  { key: 'never', label: 'Never', score: -10000 },
  { key: 'avoid', label: 'Avoid', score: -1000 },
  { key: 'ignore', label: 'Ignore', score: 0 },
  { key: 'prefer', label: 'Prefer', score: 500 },
  { key: 'top', label: 'Top Priority', score: 1800 },
];

export function scoreToStance(score: number): StanceOption['key'] {
  if (score <= -5000) return 'never';
  if (score < 0) return 'avoid';
  if (score === 0) return 'ignore';
  if (score < 1200) return 'prefer';
  return 'top';
}

export const CATEGORY_ORDER = [
  'junk',
  'video_hdr',
  'audio',
  'release_groups',
  'streaming',
  'editions',
  'other',
] as const;

export const CATEGORY_LABELS: Record<string, string> = {
  junk: 'Junk Protection',
  video_hdr: 'Video & HDR',
  audio: 'Audio',
  release_groups: 'Release Groups',
  streaming: 'Streaming Services',
  editions: 'Editions & Cuts',
  other: 'Other Formats',
};

export function qualityDisplayLabel(canonical: string): string {
  switch (canonical) {
    case 'Remux-2160p':
      return '4K Remux';
    case 'Bluray-2160p':
      return '4K Blu-ray';
    case 'WEBDL-2160p':
      return '4K WEB-DL';
    case 'WEBRip-2160p':
      return '4K WEBRip';
    case 'HDTV-2160p':
      return '4K HDTV';
    case 'Remux-1080p':
      return '1080p Remux';
    case 'Bluray-1080p':
      return '1080p Blu-ray';
    case 'WEBDL-1080p':
      return '1080p WEB-DL';
    case 'WEBRip-1080p':
      return '1080p WEBRip';
    case 'Bluray-720p':
      return '720p Blu-ray';
    case 'WEBDL-720p':
      return '720p WEB-DL';
    case 'WEBRip-720p':
      return '720p WEBRip';
    case 'HDTV-1080p':
      return '1080p HDTV';
    case 'HDTV-720p':
      return '720p HDTV';
    case 'SD':
      return 'SD / DVD';
    case 'Telesync':
      return 'Telesync / Screener';
    case 'CAM':
      return 'CAM / Workprint';
    default:
      return canonical;
  }
}

export function qualityProfileOptionLabel(profile: {
  name: string;
  mode?: string | null;
}): string {
  const modeLabel = profile.mode === 'simple' ? 'Simple' : 'Advanced';
  return `${profile.name} (${modeLabel})`;
}

export interface ConditionTypeOption {
  value: string;
  label: string;
  placeholder: string;
}

export const CONDITION_TYPE_OPTIONS: readonly ConditionTypeOption[] = [
  { value: 'release_title', label: 'Release Title (Regex)', placeholder: 'e.g. \\bIMAX\\b' },
  { value: 'release_group', label: 'Release Group', placeholder: 'e.g. ^FraMeSToR$' },
  { value: 'resolution', label: 'Resolution', placeholder: 'e.g. 2160p' },
  { value: 'source', label: 'Source', placeholder: 'e.g. BluRay|WEB-?DL' },
  { value: 'quality_modifier', label: 'Quality Modifier', placeholder: 'e.g. REMUX|BRDISK' },
  { value: 'hdr', label: 'HDR Format', placeholder: 'e.g. DV|HDR10\\+' },
  { value: 'audio_codec', label: 'Audio Codec', placeholder: 'e.g. TrueHD|Atmos' },
  { value: 'video_codec', label: 'Video Codec', placeholder: 'e.g. HEVC|x265' },
  { value: 'edition', label: 'Edition', placeholder: 'e.g. Director.?s Cut|Extended' },
  { value: 'language', label: 'Language', placeholder: 'e.g. English|Original' },
  { value: 'language_except', label: 'Language (Except)', placeholder: 'e.g. English (matches non-English)' },
  { value: 'release_type', label: 'Release Type', placeholder: 'single_episode | multi_episode | season_pack' },
  { value: 'size', label: 'Size (GB range)', placeholder: 'e.g. 10..50 or >=20' },
  { value: 'year', label: 'Release Year', placeholder: 'e.g. 2020..2025 or >=2020' },
  { value: 'audio_channels', label: 'Audio Channels', placeholder: 'e.g. 5\\.1|7\\.1' },
  { value: 'indexer_flag', label: 'Indexer Flag', placeholder: 'e.g. G_Freeleech|G_Internal' },
] as const;

export function conditionPatternPlaceholder(conditionType: string): string {
  return (
    CONDITION_TYPE_OPTIONS.find((opt) => opt.value === conditionType)?.placeholder ??
    'e.g. DV|DoVi'
  );
}

export function formatSizeFromMbMin(mbPerMin: number | null | undefined, mins: number): string {
  if (mbPerMin === null || mbPerMin === undefined) return 'Unlimited';
  const totalMb = mbPerMin * mins;
  if (totalMb >= 1024) {
    return `${(totalMb / 1024).toFixed(1)} GB`;
  }
  return `${Math.round(totalMb)} MB`;
}

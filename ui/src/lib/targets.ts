/**
 * Shared constants and pure helpers for version-target forms (AddMediaModal & VersionTargetFormModal).
 */
import type { MinimumAvailability, MonitorPreset } from '@/api/targets';

export const TARGET_LANGUAGE_OPTIONS = [
  'English',
  'French',
  'Spanish',
  'German',
  'Italian',
  'Japanese',
  'Korean',
  'Chinese',
  'Portuguese',
  'Russian',
  'Dutch',
  'Polish',
  'Swedish',
  'Norwegian',
  'Danish',
  'Finnish',
  'Hindi',
  'Arabic',
  'Turkish',
  'Czech',
  'Hungarian',
  'Greek',
  'Hebrew',
  'Thai',
  'Vietnamese',
  'Ukrainian',
] as const;

export const EDITION_PRESETS = [
  "Director's Cut",
  'Extended',
  'IMAX',
  'Unrated',
  'Theatrical',
  'Open Matte',
  'Remastered',
] as const;

export const MINIMUM_AVAILABILITY_OPTIONS: ReadonlyArray<{
  value: MinimumAvailability;
  label: string;
}> = [
  { value: 'announced', label: 'Announced' },
  { value: 'in_cinemas', label: 'In Cinemas' },
  { value: 'released', label: 'Released' },
];

export const MONITOR_PRESET_OPTIONS: ReadonlyArray<{
  value: MonitorPreset;
  label: string;
}> = [
  { value: 'all', label: 'All Episodes' },
  { value: 'future', label: 'Future Episodes' },
  { value: 'missing', label: 'Missing Episodes' },
  { value: 'existing', label: 'Existing Episodes' },
  { value: 'first_season', label: 'First Season' },
  { value: 'latest_season', label: 'Latest Season' },
  { value: 'pilot', label: 'Pilot Only' },
  { value: 'none', label: 'None' },
];

/** Derives a human-readable version label from targeting inputs (edition and/or audio language). */
export function suggestLabelFromTargetingFields(
  edition: string | null | undefined,
  preferredLanguage: string | null | undefined,
): string | null {
  const ed = (edition ?? '').trim();
  const lang = (preferredLanguage ?? '').trim();
  if (ed && lang) return `${ed} (${lang})`;
  if (lang) return lang;
  if (ed) return ed;
  return null;
}

function sanitizePathToken(raw: string): string {
  return raw
    .replace(/[\\/*?"<>|:]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

/**
 * Produces a distinct folder path for a version when `separate_folders` layout is active
 * and multiple versions share the same library.
 */
export function suggestSeparateVersionFolderPath(
  baseFolder: string,
  edition: string | null | undefined,
  label: string | null | undefined,
): string {
  const base = baseFolder.trim() || 'Untitled';
  const ed = sanitizePathToken(edition ?? '');
  if (ed) {
    return `${base} {edition-${ed}}`;
  }
  const cleanLabel = sanitizePathToken(label ?? '');
  if (cleanLabel && cleanLabel.toLowerCase() !== 'default' && cleanLabel.toLowerCase() !== 'standard') {
    return `${base} [${cleanLabel}]`;
  }
  return base;
}

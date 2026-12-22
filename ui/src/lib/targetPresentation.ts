/**
 * Pure presentation helpers for multi-version target cards and file specifications.
 *
 * Computes display paths, lifecycle tones, status labels, codec/HDR spec chips, release groups,
 * and custom-format cutoff badges from `VersionTargetDetailResponse` records.
 */
import type { LifecycleTone } from '@/components/primitives/types';
import type { MediaType } from '@/api/media';
import type { VersionTargetDetailResponse } from '@/api/targets';

export function targetDisplayPath(
  target: VersionTargetDetailResponse,
  rootFolderPathMap: Record<string, string>,
): string | null {
  const folder = target.summary.folder_path?.trim();
  const root = rootFolderPathMap[String(target.summary.root_folder_id)]?.replace(/\/+$/, '');
  if (!folder) return root || null;
  if (folder.startsWith('/') || !root) return folder;
  return `${root}/${folder.replace(/^\/+/, '')}`;
}

export function targetCfCutoff(
  target: VersionTargetDetailResponse,
  profileCutoffMap: Record<string, number>,
): number | null {
  const pid = target.summary.quality_profile_id ? String(target.summary.quality_profile_id) : null;
  return pid && pid in profileCutoffMap ? profileCutoffMap[pid]! : null;
}

export function targetHasUpgradeableEpisode(target: VersionTargetDetailResponse): boolean {
  return target.episodes.some((ep) => ep.monitored && ep.has_file && !ep.cutoff_met);
}

export function isTargetUnaired(
  target: VersionTargetDetailResponse,
  mediaType: MediaType,
): boolean {
  const s = target.summary;
  return (
    mediaType !== 'movie' &&
    s.monitored &&
    !s.cutoff_met &&
    s.file_count === 0 &&
    (s.missing_monitored_count ?? 0) === 0 &&
    (s.monitored_episode_count ?? 0) > 0
  );
}

export function targetTone(
  target: VersionTargetDetailResponse,
  mediaType: MediaType,
): LifecycleTone {
  const s = target.summary;
  if (!s.monitored) return 'muted';
  if (s.cutoff_met) return 'ok';
  if (mediaType !== 'movie' && (s.missing_monitored_count ?? 0) > 0) return 'err';
  if (isTargetUnaired(target, mediaType)) return 'muted';
  if (s.file_count > 0) {
    if (mediaType !== 'movie' && target.episodes.length > 0 && !targetHasUpgradeableEpisode(target)) {
      return 'ok';
    }
    return 'warn';
  }
  return 'err';
}

export function targetStatusLabel(
  target: VersionTargetDetailResponse,
  mediaType: MediaType,
): string {
  const s = target.summary;
  if (!s.monitored) return 'Unmonitored';
  if (s.cutoff_met) return 'Cutoff Met';
  if (mediaType !== 'movie' && (s.missing_monitored_count ?? 0) > 0) {
    return `Missing (${s.missing_monitored_count})`;
  }
  if (isTargetUnaired(target, mediaType)) return 'Unaired';
  if (s.file_count > 0) {
    if (mediaType !== 'movie' && target.episodes.length > 0 && !targetHasUpgradeableEpisode(target)) {
      return 'Cutoff Met';
    }
    return 'Upgrade Wanted';
  }
  return 'Missing';
}

export function targetSpecs(
  target: VersionTargetDetailResponse,
  mediaType: MediaType,
): string | null {
  if (mediaType === 'movie') {
    const first = target.files[0];
    if (first) {
      const parts = [
        first.resolution,
        first.hdr_format,
        first.video_codec,
        first.audio_codec,
        first.audio_channels,
      ].filter((x): x is string => Boolean(x));
      if (parts.length) return parts.join(' · ');
    }
  } else {
    const rollup = [
      target.summary.best_resolution,
      target.summary.best_hdr,
      target.summary.file_count > 0
        ? `${target.summary.file_count} file${target.summary.file_count === 1 ? '' : 's'}`
        : null,
    ].filter((x): x is string => Boolean(x));
    if (rollup.length) return rollup.join(' · ');
  }
  const fallback = [target.summary.best_resolution, target.summary.best_hdr].filter(
    (x): x is string => Boolean(x),
  );
  return fallback.length ? fallback.join(' · ') : null;
}

export function targetReleaseGroup(
  target: VersionTargetDetailResponse,
  mediaType: MediaType,
): string | null {
  if (mediaType !== 'movie') return null;
  return target.files[0]?.release_group ?? null;
}

export function targetCfScore(target: VersionTargetDetailResponse): number | null {
  const scores = target.files
    .map((f) => f.custom_format_score)
    .filter((v): v is number => typeof v === 'number');
  if (!scores.length) return null;
  return Math.max(...scores);
}

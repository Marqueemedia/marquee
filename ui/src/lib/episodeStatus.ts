/**
 * Pure presentation and status helpers for TV/anime seasons and episodes.
 *
 * Owns monitoring preset options, timezone-safe air-date formatting, episode lifecycle tones,
 * scene numbering badges, file quality labels, and queue status badges used by media detail views.
 */
import type { LifecycleTone } from '@/components/primitives/types';
import type { PendingDelayedGrabResponse, QueueEntryResponse } from '@/api/acquisition';
import type {
  EpisodeResponse,
  MediaFileResponse,
  SeasonWithEpisodesResponse,
} from '@/api/media';
import type { MonitorPreset, TargetEpisodeResponse } from '@/api/targets';

export const MONITOR_PRESET_OPTIONS: Array<{ value: MonitorPreset; label: string }> = [
  { value: 'all', label: 'All Episodes' },
  { value: 'future', label: 'Future Episodes' },
  { value: 'missing', label: 'Missing Episodes' },
  { value: 'existing', label: 'Existing Episodes' },
  { value: 'first_season', label: 'First Season' },
  { value: 'latest_season', label: 'Latest Season' },
  { value: 'pilot', label: 'Pilot Episode' },
  { value: 'none', label: 'None' },
];

export function pad2(n: number): string {
  return String(n).padStart(2, '0');
}

export function parseLocalAirDate(airDate: string | null | undefined): Date | null {
  if (!airDate) return null;
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(airDate.trim());
  if (!m) {
    const parsed = new Date(airDate);
    return Number.isNaN(parsed.getTime()) ? null : parsed;
  }
  return new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]), 12, 0, 0);
}

export function isEpisodeUpcoming(ep: EpisodeResponse): boolean {
  if (ep.air_timestamp) {
    const ts = Date.parse(ep.air_timestamp);
    if (!Number.isNaN(ts)) return ts > Date.now();
  }
  const d = parseLocalAirDate(ep.air_date);
  if (!d) return false;
  const now = new Date();
  const todayNoon = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 12, 0, 0);
  return d.getTime() > todayNoon.getTime();
}

export function formatEpisodeAirDate(airDate: string | null | undefined): string {
  const d = parseLocalAirDate(airDate);
  if (!d) return airDate || '';
  try {
    return new Intl.DateTimeFormat(undefined, {
      month: 'short',
      day: 'numeric',
      year: 'numeric',
    }).format(d);
  } catch {
    return airDate || '';
  }
}

export function formatEpisodeAirRelative(ep: EpisodeResponse): string | null {
  const d = parseLocalAirDate(ep.air_date);
  if (!d) return null;
  const now = new Date();
  const todayNoon = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 12, 0, 0);
  const diffDays = Math.round((d.getTime() - todayNoon.getTime()) / 86_400_000);
  if (diffDays === 0) return 'Today';
  if (diffDays === 1) return 'Tomorrow';
  if (diffDays === -1) return 'Yesterday';
  if (diffDays > 1 && diffDays <= 90) return `In ${diffDays}d`;
  if (diffDays < -1 && diffDays >= -30) return `${Math.abs(diffDays)}d ago`;
  if (diffDays < -30 && diffDays >= -330) return `${Math.round(Math.abs(diffDays) / 30)}mo ago`;
  return null;
}

export function fileQualityLabel(f: MediaFileResponse): string | null {
  if (f.quality_source && f.resolution) return `${f.quality_source}-${f.resolution}`;
  return f.quality_tier || f.resolution || f.quality_source || null;
}

export function episodeSceneBadge(ep: EpisodeResponse): string | null {
  const hasSceneSe =
    ep.scene_season_number != null &&
    ep.scene_episode_number != null &&
    (ep.scene_season_number !== ep.season_number || ep.scene_episode_number !== ep.episode_number);
  if (hasSceneSe) {
    return `Scene S${pad2(ep.scene_season_number!)}E${pad2(ep.scene_episode_number!)}`;
  }
  if (
    ep.scene_absolute_number != null &&
    ep.scene_absolute_number !== ep.absolute_number
  ) {
    return `Scene #${ep.scene_absolute_number}`;
  }
  return null;
}

export function episodeTone(
  state: TargetEpisodeResponse | null,
  ep: EpisodeResponse,
): LifecycleTone {
  if (!state || !state.monitored) return 'muted';
  if (state.cutoff_met) return 'ok';
  if (state.has_file) return 'warn';
  if (isEpisodeUpcoming(ep)) return 'muted';
  return 'err';
}

export function episodeRowBorderClass(
  state: TargetEpisodeResponse | null,
  hasFile: boolean,
  ep: EpisodeResponse,
): string {
  if (hasFile) {
    if (state?.monitored && !state.cutoff_met) return 'border-l-warn';
    return 'border-l-ok';
  }
  if (!state?.monitored) return 'border-l-border';
  if (isEpisodeUpcoming(ep)) return 'border-l-info';
  return 'border-l-err';
}

export function episodeQueueBadge(
  epId: string | number,
  activeTargetId: string | null,
  queueEntries: QueueEntryResponse[],
  delayedGrabs: PendingDelayedGrabResponse[],
): { label: string; tone: 'accent' | 'warn' } | null {
  const key = String(epId);
  const q = queueEntries.find((entry) => {
    const entryTid = entry.tracked_download?.version_target_id;
    if (activeTargetId && entryTid && String(entryTid) !== activeTargetId) return false;
    return entry.tracked_download?.episode_ids?.some((id) => String(id) === key);
  });
  if (q) {
    if (q.tracked_download?.state === 'needs_manual_import') {
      return { label: 'Manual Import', tone: 'warn' };
    }
    if (q.item.is_stalled) {
      return { label: 'Stalled', tone: 'warn' };
    }
    return {
      label: `Downloading ${Math.round(q.item.progress_pct ?? 0)}%`,
      tone: 'accent',
    };
  }
  const dg = delayedGrabs.find((d) => {
    if (activeTargetId && d.version_target_id && String(d.version_target_id) !== activeTargetId) {
      return false;
    }
    return d.episode_ids.some((id) => String(id) === key);
  });
  if (dg) {
    return { label: 'Delayed', tone: 'warn' };
  }
  return null;
}

export function seasonLabel(season: SeasonWithEpisodesResponse): string {
  return season.name || (season.season_number === 0 ? 'Specials' : `Season ${season.season_number}`);
}

export function seasonYear(season: SeasonWithEpisodesResponse): string | null {
  if (!season.air_date) return null;
  return season.air_date.slice(0, 4);
}

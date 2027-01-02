/**
 * Self-service Marquee Rewind endpoint (`GET /api/v1/account/rewind`).
 *
 * Returns the caller's personal watch recap and privacy-safe aggregate household Tastemaker Score.
 */
import { api, type Schema } from '@/lib/http';

export type PersonalRewindResponse = Schema<'PersonalRewindResponse'>;
export type RewindFormatBucketResponse = Schema<'RewindFormatBucketResponse'>;
export type RewindGenreBucketResponse = Schema<'RewindGenreBucketResponse'>;
export type RewindPersonHighlightResponse = Schema<'RewindPersonHighlightResponse'>;
export type RewindTitleHighlightResponse = Schema<'RewindTitleHighlightResponse'>;
export type RewindBingeHighlightResponse = Schema<'RewindBingeHighlightResponse'>;
export type RewindCrowdPleaserResponse = Schema<'RewindCrowdPleaserResponse'>;
export type RewindTastemakerResponse = Schema<'RewindTastemakerResponse'>;

export function getPersonalRewind(
  period?: string,
  signal?: AbortSignal,
): Promise<PersonalRewindResponse> {
  return api.get('/api/v1/account/rewind', {
    query: period ? { period } : undefined,
    signal,
  });
}

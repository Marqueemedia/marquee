/**
 * Read-only Library Codec, HDR, Resolution, Audio, Bitrate, and Health Analytics API client.
 *
 * Calls `GET /api/v1/analytics/library` through the typed OpenAPI client (`@/lib/http`).
 */
import { api, type Schemas } from '@/lib/http';

export type LibraryAnalyticsResponse = Schemas['LibraryAnalyticsResponse'];
export type AnalyticsBucketResponse = Schemas['AnalyticsBucketResponse'];
export type LibraryStorageSummaryResponse = Schemas['LibraryStorageSummaryResponse'];
export type AnalyticsOutlierResponse = Schemas['AnalyticsOutlierResponse'];

export function getLibraryAnalytics(params?: {
  library_id?: string | null;
  limit?: number;
}): Promise<LibraryAnalyticsResponse> {
  return api.get('/api/v1/analytics/library', {
    query: {
      library_id: params?.library_id ? params.library_id : undefined,
      limit: params?.limit,
    },
  });
}

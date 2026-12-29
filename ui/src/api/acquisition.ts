/**
 * Acquisition pipeline: indexers, search & grab, download clients, queue,
 * tracked downloads, delayed grabs, history and blocklist.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type AsyncJobAcceptedResponse = Schema<'AsyncJobAcceptedResponse'>;

export type IndexerResponse = Schema<'IndexerResponse'>;
export type SaveIndexerBody = Schema<'SaveIndexerBody'>;
export type IndexerCapabilities = Schema<'IndexerCapabilities'>;
export type IndexerCategory = Schema<'IndexerCategory'>;
export type IndexerProtocol = Schema<'IndexerProtocol'>;
export type FreeleechMode = Schema<'FreeleechMode'>;
export type SearchTargetBody = Schema<'SearchTargetBody'>;
export type BulkSearchTargetsBody = Schema<'BulkSearchTargetsBody'>;
export type TargetSearchResponse = Schema<'TargetSearchResponse'>;
export type EvaluatedReleaseResponse = Schema<'EvaluatedReleaseResponse'>;
export type GrabReleaseBody = Schema<'GrabReleaseBody'>;
export type GrabOutcomeResponse = Schema<'GrabOutcomeResponse'>;

export type DownloadClientResponse = Schema<'DownloadClientResponse'>;
export type SaveDownloadClientBody = Schema<'SaveDownloadClientBody'>;
export type DownloadClientType = Schema<'DownloadClientType'>;
export type DownloadProtocol = Schema<'DownloadProtocol'>;
export type ClientTestResult = Schema<'ClientTestResult'>;
export type RemotePathMappingResponse = Schema<'RemotePathMappingResponse'>;
export type SaveRemotePathMappingBody = Schema<'SaveRemotePathMappingBody'>;

export type QueueEntryResponse = Schema<'QueueEntryResponse'>;
export type QueueItem = Schema<'QueueItem'>;
export type TrackedDownloadResponse = Schema<'TrackedDownloadResponse'>;
export type DownloadState = Schema<'DownloadState'>;
export type ManualImportBody = Schema<'ManualImportBody'>;
export type ImportFileResultResponse = Schema<'ImportFileResultResponse'>;

export type PendingDelayedGrabResponse = Schema<'PendingDelayedGrabResponse'>;
export type PendingDelayedGrabPage = Schema<'Paginated_PendingDelayedGrabResponse'>;
export type DelayedGrabState = Schema<'DelayedGrabState'>;

export type ActivityHistoryResponse = Schema<'ActivityHistoryResponse'>;
export type ActivityHistoryPage = Schema<'Paginated_ActivityHistoryResponse'>;
export type ActivityEventType = Schema<'ActivityEventType'>;

export type BlocklistEntryResponse = Schema<'BlocklistEntryResponse'>;
export type BlocklistPage = Schema<'Paginated_BlocklistEntryResponse'>;
export type AddBlocklistBody = Schema<'AddBlocklistBody'>;
export type DeletedCountResponse = Schema<'DeletedCountResponse'>;
export type OrphanEntryResponse = Schema<'OrphanEntryResponse'>;
export type OrphanScanRootCandidateResponse = Schema<'OrphanScanRootCandidateResponse'>;
export type OrphanScanReportResponse = Schema<'OrphanScanReportResponse'>;
export type OrphanReportSnapshotResponse = Schema<'OrphanReportSnapshotResponse'>;
export type OrphanScanAcceptedResponse = Schema<'OrphanScanAcceptedResponse'>;
export type OrphanDeleteOutcomeResponse = Schema<'OrphanDeleteOutcomeResponse'>;
export type UpdateOrphanConfigBody = Schema<'UpdateOrphanConfigBody'>;
export type TestDownloadClientConfigBody = Schema<'TestDownloadClientConfigBody'>;
export type TestIndexerConfigBody = Schema<'TestIndexerConfigBody'>;
export type ProwlarrConfigResponse = Schema<'ProwlarrConfigResponse'>;
export type SaveProwlarrConfigBody = Schema<'SaveProwlarrConfigBody'>;
export type ProwlarrActionBody = Schema<'ProwlarrActionBody'>;
export type ProwlarrTestResponse = Schema<'ProwlarrTestResponse'>;

export type RemoveQueueItemOptions = NonNullable<
  QueryParams<Operation<'/api/v1/downloads/queue/{client_id}/{external_id}', 'delete'>>
>;
export type DelayedGrabQuery = NonNullable<QueryParams<Operation<'/api/v1/downloads/delayed', 'get'>>>;
export type HistoryQuery = NonNullable<QueryParams<Operation<'/api/v1/downloads/history', 'get'>>>;
export type BlocklistQuery = NonNullable<QueryParams<Operation<'/api/v1/downloads/blocklist', 'get'>>>;

// ── Indexers ─────────────────────────────────────────────────────────────

export function listIndexers(): Promise<IndexerResponse[]> {
  return api.get('/api/v1/indexers');
}

export function getIndexer(id: string): Promise<IndexerResponse> {
  return api.get('/api/v1/indexers/{id}', { path: { id } });
}

export function createIndexer(body: SaveIndexerBody): Promise<IndexerResponse> {
  return api.post('/api/v1/indexers', { body });
}

export function updateIndexer(id: string, body: SaveIndexerBody): Promise<IndexerResponse> {
  return api.patch('/api/v1/indexers/{id}', { path: { id }, body });
}

export async function deleteIndexer(id: string): Promise<void> {
  await api.delete('/api/v1/indexers/{id}', { path: { id } });
}

/** Tests a saved indexer and returns its discovered capabilities. */
export function testIndexer(id: string, signal?: AbortSignal): Promise<IndexerCapabilities> {
  return api.post('/api/v1/indexers/{id}/test', { path: { id }, signal, timeoutMs: 30_000 });
}

/** Tests an unsaved (or currently-being-edited) indexer and returns discovered capabilities. */
export function testIndexerConfig(
  body: TestIndexerConfigBody,
  signal?: AbortSignal,
): Promise<IndexerCapabilities> {
  return api.post('/api/v1/indexers/test', { body, signal, timeoutMs: 30_000 });
}

/** Resets consecutive failure counters and backoff timer on an indexer. */
export function resetIndexerHealth(id: string): Promise<IndexerResponse> {
  return api.post('/api/v1/indexers/{id}/reset-health', { path: { id } });
}

// ── Prowlarr sync ────────────────────────────────────────────────────────

export function getProwlarrConfig(): Promise<ProwlarrConfigResponse> {
  return api.get('/api/v1/indexers/prowlarr');
}

export function saveProwlarrConfig(body: SaveProwlarrConfigBody): Promise<ProwlarrConfigResponse> {
  return api.put('/api/v1/indexers/prowlarr', { body });
}

export function testProwlarr(
  body: ProwlarrActionBody = {},
  signal?: AbortSignal,
): Promise<ProwlarrTestResponse> {
  return api.post('/api/v1/indexers/prowlarr/test', { body, signal, timeoutMs: 45_000 });
}

export function syncProwlarr(body: ProwlarrActionBody = {}): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/indexers/prowlarr/sync', { body });
}

/**
 * Searches all enabled indexers for a version target and returns scored releases.
 * `interactive: true` returns the full evaluated list without auto-grabbing;
 * otherwise the backend picks and grabs the best acceptable release.
 */
export function searchTarget(body: SearchTargetBody, signal?: AbortSignal): Promise<TargetSearchResponse> {
  return api.post('/api/v1/indexers/search', { body, signal, timeoutMs: 120_000 });
}

/** Interactive (manual) search convenience wrapper. */
export function interactiveSearch(
  body: Omit<SearchTargetBody, 'interactive'>,
  signal?: AbortSignal,
): Promise<TargetSearchResponse> {
  return searchTarget({ ...body, interactive: true } as SearchTargetBody, signal);
}

/** Automatic search convenience wrapper (backend grabs best match). */
export function automaticSearch(
  body: Omit<SearchTargetBody, 'interactive'>,
  signal?: AbortSignal,
): Promise<TargetSearchResponse> {
  return searchTarget({ ...body, interactive: false } as SearchTargetBody, signal);
}

/** Enqueues a paced background automatic search across multiple version targets. 202 → `{ job_id }`. */
export function bulkAutoSearch(body: BulkSearchTargetsBody): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/indexers/search-bulk', { body });
}

/** Enqueues an RSS sync across indexers. 202 → `{ job_id }`. */
export function runRssSync(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/indexers/rss-sync');
}

/** Enqueues a wanted-list search sweep. 202 → `{ job_id }`. */
export function runSearchSweep(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/indexers/sweep');
}

/** Sends a chosen release to a download client. */
export function grabRelease(body: GrabReleaseBody): Promise<GrabOutcomeResponse> {
  return api.post('/api/v1/downloads/grab', { body, timeoutMs: 60_000 });
}

// ── Download clients ─────────────────────────────────────────────────────

export function listDownloadClients(): Promise<DownloadClientResponse[]> {
  return api.get('/api/v1/downloads/clients');
}

export function getDownloadClient(id: string): Promise<DownloadClientResponse> {
  return api.get('/api/v1/downloads/clients/{id}', { path: { id } });
}

export function createDownloadClient(body: SaveDownloadClientBody): Promise<DownloadClientResponse> {
  return api.post('/api/v1/downloads/clients', { body });
}

export function updateDownloadClient(id: string, body: SaveDownloadClientBody): Promise<DownloadClientResponse> {
  return api.patch('/api/v1/downloads/clients/{id}', { path: { id }, body });
}

export async function deleteDownloadClient(id: string): Promise<void> {
  await api.delete('/api/v1/downloads/clients/{id}', { path: { id } });
}

export function testDownloadClient(id: string): Promise<ClientTestResult> {
  return api.post('/api/v1/downloads/clients/{id}/test', { path: { id } });
}

/** Tests an unsaved (or currently-being-edited) download client connection. */
export function testDownloadClientConfig(body: TestDownloadClientConfigBody): Promise<ClientTestResult> {
  return api.post('/api/v1/downloads/clients/test', { body });
}

// ── Remote path mappings ─────────────────────────────────────────────────

export function listRemotePathMappings(): Promise<RemotePathMappingResponse[]> {
  return api.get('/api/v1/downloads/mappings');
}

export function createRemotePathMapping(body: SaveRemotePathMappingBody): Promise<RemotePathMappingResponse> {
  return api.post('/api/v1/downloads/mappings', { body });
}

export function updateRemotePathMapping(
  id: string,
  body: SaveRemotePathMappingBody,
): Promise<RemotePathMappingResponse> {
  return api.patch('/api/v1/downloads/mappings/{id}', { path: { id }, body });
}

export async function deleteRemotePathMapping(id: string): Promise<void> {
  await api.delete('/api/v1/downloads/mappings/{id}', { path: { id } });
}

// ── Queue & tracked downloads ────────────────────────────────────────────

/** Live queue across all clients, joined with Marquee's tracked-download state. */
export function getQueue(signal?: AbortSignal): Promise<QueueEntryResponse[]> {
  return api.get('/api/v1/downloads/queue', { signal });
}

/** Removes an item from its download client (optionally deleting data and/or blocklisting). */
export async function removeQueueItem(
  clientId: string,
  externalId: string,
  options?: RemoveQueueItemOptions,
): Promise<void> {
  await api.delete('/api/v1/downloads/queue/{client_id}/{external_id}', {
    path: { client_id: clientId, external_id: externalId },
    query: options,
  });
}

/** Resolves a `needs_manual_import` tracked download by importing chosen files. */
export function manualImportTrackedDownload(id: string, body: ManualImportBody): Promise<ImportFileResultResponse> {
  return api.post('/api/v1/downloads/tracked/{id}/manual-import', { path: { id }, body, timeoutMs: 120_000 });
}

/** Enqueues a Completed Download Handling pass. 202 → `{ job_id }`. */
export function runCompletedDownloadHandling(): Promise<AsyncJobAcceptedResponse> {
  return api.post('/api/v1/downloads/cdh/run');
}

// ── Delayed grabs ────────────────────────────────────────────────────────

export function listDelayedGrabs(
  query?: DelayedGrabQuery,
  signal?: AbortSignal,
): Promise<PendingDelayedGrabPage> {
  return api.get('/api/v1/downloads/delayed', { query, signal });
}

/** Bypasses the delay profile and grabs the pending release immediately. */
export function grabDelayedNow(id: string): Promise<TrackedDownloadResponse> {
  return api.post('/api/v1/downloads/delayed/{id}/grab-now', { path: { id } });
}

export async function cancelDelayedGrab(id: string): Promise<void> {
  await api.delete('/api/v1/downloads/delayed/{id}', { path: { id } });
}

// ── History ──────────────────────────────────────────────────────────────

export function listHistory(query?: HistoryQuery, signal?: AbortSignal): Promise<ActivityHistoryPage> {
  return api.get('/api/v1/downloads/history', { query, signal });
}

// ── Blocklist ────────────────────────────────────────────────────────────

export function listBlocklist(query?: BlocklistQuery): Promise<BlocklistPage> {
  return api.get('/api/v1/downloads/blocklist', { query });
}

export function addBlocklistEntry(body: AddBlocklistBody): Promise<BlocklistEntryResponse> {
  return api.post('/api/v1/downloads/blocklist', { body });
}

export async function removeBlocklistEntry(id: string): Promise<void> {
  await api.delete('/api/v1/downloads/blocklist/{id}', { path: { id } });
}

/** Clears the entire blocklist; returns the number of removed entries. */
export function clearBlocklist(): Promise<DeletedCountResponse> {
  return api.delete('/api/v1/downloads/blocklist');
}

// ── Orphan /downloads storage hygiene ────────────────────────────────────

/** Fetches the latest cached orphan downloads report, root candidates, and config. */
export function getOrphanDownloadsReport(): Promise<OrphanReportSnapshotResponse> {
  return api.get('/api/v1/downloads/orphans/report');
}

/** Enqueues a fail-closed DiskIo orphan scan across opted-in download roots. 202 → `{ job_id }`. */
export function triggerOrphanDownloadsScan(): Promise<OrphanScanAcceptedResponse> {
  return api.post('/api/v1/downloads/orphans/scan');
}

/** Manually deletes selected verified orphan paths (requires interactive session with queue.manage + library.delete). */
export function deleteOrphanDownloads(paths: string[]): Promise<OrphanDeleteOutcomeResponse> {
  return api.post('/api/v1/downloads/orphans/delete', { body: { paths }, timeoutMs: 120_000 });
}

/** Updates opted-in orphan scan roots and thresholds (requires interactive Admin session). */
export function updateOrphanHygieneConfig(
  body: UpdateOrphanConfigBody,
): Promise<OrphanReportSnapshotResponse> {
  return api.put('/api/v1/downloads/orphans/config', { body });
}

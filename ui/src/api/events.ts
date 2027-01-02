/**
 * Typed `/api/v1/events` Server-Sent Events contract (mirrors
 * `marquee_core::events::DomainEvent`). The shell store owns the single
 * EventSource; views subscribe through `useSseEvent()`.
 */

export interface SseEventMap {
  'job.started': { type: 'job_started'; job_id: string; kind: string; library_id: string | null };
  'job.progress': {
    type: 'job_progress';
    job_id: string;
    kind: string;
    current: number;
    total: number;
    message: string | null;
  };
  'job.completed': { type: 'job_completed'; job_id: string; kind: string };
  'job.failed': { type: 'job_failed'; job_id: string; kind: string; error: string };
  'media.updated': { type: 'media_updated'; media_item_id: string; reason: string };
  'queue.updated': { type: 'queue_updated' };
  'download.imported': {
    type: 'download_imported';
    tracked_download_id: string;
    media_item_id: string | null;
    title: string;
    is_upgrade: boolean;
  };
  'download.failed': {
    type: 'download_failed';
    tracked_download_id: string;
    media_item_id: string | null;
    title: string;
    reason: string;
  };
  'health.updated': { type: 'health_updated' };
  'request.created': { type: 'request_created'; request_id: string; user_id: string };
  'request.updated': {
    type: 'request_updated';
    request_id: string;
    user_id: string;
    status: string;
  };
  'request.progress': {
    type: 'request_progress_updated';
    version_target_id: string;
    episode_id: string | null;
    stage: string;
    progress_pct: number;
    eta_secs: number | null;
  };
  'issue.updated': {
    type: 'issue_updated';
    issue_id: number;
    media_item_id: string;
  };
  'watchlist.updated': { type: 'watchlist_updated'; user_id: string };
  'import_list.synced': {
    type: 'import_list_synced';
    import_list_id: string;
    owner_user_id: string | null;
    item_count: number;
  };
  'activity.updated': {
    type: 'activity_updated';
    active_streams: number;
    transcode_count: number;
    total_bandwidth_kbps: number;
    monitor_count: number;
  };
  'matchmaker.room_updated': {
    type: 'matchmaker_room_updated';
    room_code: string;
    participant_count: number;
    match_count: number;
    closed: boolean;
  };
  'matchmaker.matched': {
    type: 'matchmaker_matched';
    room_code: string;
    media_type: string;
    tmdb_id: number;
    title: string;
    media_item_id: string | null;
  };
  /** Emitted when the client lagged behind the broadcast buffer; refetch everything. */
  'system.resync': { resync: boolean };
}

export type SseEventName = keyof SseEventMap;

export const SSE_EVENT_NAMES: SseEventName[] = [
  'job.started',
  'job.progress',
  'job.completed',
  'job.failed',
  'media.updated',
  'queue.updated',
  'download.imported',
  'download.failed',
  'health.updated',
  'request.created',
  'request.updated',
  'request.progress',
  'issue.updated',
  'watchlist.updated',
  'import_list.synced',
  'activity.updated',
  'matchmaker.room_updated',
  'matchmaker.matched',
  'system.resync',
];

export type SseHandler<K extends SseEventName> = (payload: SseEventMap[K]) => void;

/** Small typed emitter used by the shell store to fan SSE events out to views. */
export class SseEmitter {
  private readonly handlers = new Map<SseEventName, Set<(payload: unknown) => void>>();

  on<K extends SseEventName>(name: K, handler: SseHandler<K>): () => void {
    let set = this.handlers.get(name);
    if (!set) {
      set = new Set();
      this.handlers.set(name, set);
    }
    const wrapped = handler as (payload: unknown) => void;
    set.add(wrapped);
    return () => {
      set?.delete(wrapped);
    };
  }

  emit<K extends SseEventName>(name: K, payload: SseEventMap[K]): void {
    const set = this.handlers.get(name);
    if (!set) return;
    for (const handler of [...set]) {
      try {
        handler(payload);
      } catch (err) {
        console.error(`[sse] handler for ${name} failed`, err);
      }
    }
  }

  clear(): void {
    this.handlers.clear();
  }
}

export function parseSsePayload<K extends SseEventName>(raw: string): SseEventMap[K] | null {
  try {
    return JSON.parse(raw) as SseEventMap[K];
  } catch {
    return null;
  }
}

/**
 * Composable for subscribing to typed `/api/v1/events` SSE domain events with automatic cleanup.
 *
 * Registers handlers on `useShellStore().onEvent` and unsubscribes on `onScopeDispose` when
 * invoked inside an active Vue component or effect scope.
 */
import { getCurrentScope, onScopeDispose } from 'vue';
import type { SseEventName, SseHandler } from '@/api/events';
import { useShellStore } from '@/stores/shell';

/**
 * Subscribe to a typed `/api/v1/events` SSE domain event for the lifetime of the
 * current component / effect scope.
 *
 *   useSseEvent('media.updated', (e) => { if (e.media_item_id === id) reload(); });
 */
export function useSseEvent<K extends SseEventName>(name: K, handler: SseHandler<K>): () => void {
  const shell = useShellStore();
  const off = shell.onEvent(name, handler);
  if (getCurrentScope()) onScopeDispose(off);
  return off;
}

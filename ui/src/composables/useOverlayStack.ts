/**
 * Composable coordinating stacked modals, slide-over drawers, and inspectors.
 *
 * Reference-counts `document.body` scroll locking across nested overlays and routes `Escape`
 * key presses exclusively to the top-most active overlay entry.
 */
import { onScopeDispose, watch, type Ref } from 'vue';

interface OverlayEntry {
  id: symbol;
  lockScroll: boolean;
  onEscape?: () => void;
}

const overlayStack: OverlayEntry[] = [];
let previousBodyOverflow: string | null = null;
let escapeListenerAttached = false;

function syncScrollLock(): void {
  if (typeof document === 'undefined') return;
  const shouldLock = overlayStack.some((entry) => entry.lockScroll);
  if (shouldLock) {
    if (previousBodyOverflow === null) {
      previousBodyOverflow = document.body.style.overflow;
    }
    document.body.style.overflow = 'hidden';
  } else if (previousBodyOverflow !== null) {
    document.body.style.overflow = previousBodyOverflow;
    previousBodyOverflow = null;
  }
}

function handleGlobalEscape(event: KeyboardEvent): void {
  if (event.key !== 'Escape' || overlayStack.length === 0) return;
  const top = overlayStack[overlayStack.length - 1];
  if (top?.onEscape) {
    event.preventDefault();
    top.onEscape();
  }
}

function syncEscapeListener(): void {
  if (typeof window === 'undefined') return;
  if (overlayStack.length > 0 && !escapeListenerAttached) {
    window.addEventListener('keydown', handleGlobalEscape);
    escapeListenerAttached = true;
  } else if (overlayStack.length === 0 && escapeListenerAttached) {
    window.removeEventListener('keydown', handleGlobalEscape);
    escapeListenerAttached = false;
  }
}

export function hasActiveOverlay(): boolean {
  return overlayStack.length > 0;
}

/**
 * Coordinates stacked modals, drawers, and inspectors:
 * - Ref-counts `document.body` scroll locking so closing a child modal doesn't unlock a parent drawer.
 * - Dispatches `Escape` strictly to the top-most active overlay.
 */
export function useOverlayStack(
  active: Ref<boolean>,
  options: {
    lockScroll?: boolean;
    onEscape?: () => void;
  } = {},
): void {
  const id = Symbol('overlay');
  const lockScroll = options.lockScroll ?? true;

  function register(): void {
    const idx = overlayStack.findIndex((e) => e.id === id);
    if (idx !== -1) {
      overlayStack.splice(idx, 1);
    }
    overlayStack.push({ id, lockScroll, onEscape: options.onEscape });
    syncScrollLock();
    syncEscapeListener();
  }

  function unregister(): void {
    const idx = overlayStack.findIndex((e) => e.id === id);
    if (idx !== -1) {
      overlayStack.splice(idx, 1);
      syncScrollLock();
      syncEscapeListener();
    }
  }

  watch(
    active,
    (isActive) => {
      if (isActive) {
        register();
      } else {
        unregister();
      }
    },
    { immediate: true, flush: 'sync' },
  );

  onScopeDispose(() => {
    unregister();
  });
}

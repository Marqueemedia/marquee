/**
 * Accessibility composable that traps keyboard `Tab` focus inside the top-most active overlay.
 *
 * Maintains a LIFO trap stack so nested modals do not fight over focus, skips hidden/inert controls,
 * and restores focus to the previously focused trigger element when the overlay closes.
 */
import { onBeforeUnmount, watch, type Ref } from 'vue';

const FOCUSABLE_SELECTOR = [
  'a[href]:not([tabindex="-1"])',
  'area[href]:not([tabindex="-1"])',
  'button:not([disabled]):not([tabindex="-1"])',
  'input:not([disabled]):not([type="hidden"]):not([tabindex="-1"])',
  'select:not([disabled]):not([tabindex="-1"])',
  'textarea:not([disabled]):not([tabindex="-1"])',
  '[tabindex]:not([tabindex="-1"])',
].join(', ');

const activeTrapStack: symbol[] = [];

function isElementVisible(el: HTMLElement, stopAt: HTMLElement): boolean {
  if (el.closest('[inert], [hidden], [aria-hidden="true"], fieldset:disabled')) {
    return false;
  }
  if (typeof window === 'undefined' || typeof window.getComputedStyle !== 'function') {
    return true;
  }
  let node: HTMLElement | null = el;
  while (node) {
    const style = window.getComputedStyle(node);
    if (style.display === 'none' || style.visibility === 'hidden') {
      return false;
    }
    if (node === stopAt) break;
    node = node.parentElement;
  }
  return true;
}

function getFocusableElements(container: HTMLElement): HTMLElement[] {
  return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter((el) =>
    isElementVisible(el, container),
  );
}

function focusContainerFallback(container: HTMLElement): void {
  if (!container.hasAttribute('tabindex')) {
    container.setAttribute('tabindex', '-1');
  }
  container.focus();
}

/**
 * Traps keyboard Tab navigation inside the top-most active modal/drawer container
 * and restores focus to the trigger element when closed.
 */
export function useFocusTrap(
  containerRef: Ref<HTMLElement | null>,
  active: Ref<boolean>,
): void {
  const trapId = Symbol('focus-trap');
  let previouslyFocused: HTMLElement | null = null;
  let listenerAttached = false;

  function isTopTrap(): boolean {
    return activeTrapStack.length > 0 && activeTrapStack[activeTrapStack.length - 1] === trapId;
  }

  function pushTrap(): void {
    const idx = activeTrapStack.indexOf(trapId);
    if (idx !== -1) activeTrapStack.splice(idx, 1);
    activeTrapStack.push(trapId);
  }

  function removeTrap(): void {
    const idx = activeTrapStack.indexOf(trapId);
    if (idx !== -1) activeTrapStack.splice(idx, 1);
  }

  function handleKeydown(event: KeyboardEvent): void {
    if (event.key !== 'Tab' || !active.value || !isTopTrap()) return;
    const container = containerRef.value;
    if (!container) return;

    const focusables = getFocusableElements(container);
    if (focusables.length === 0) {
      event.preventDefault();
      focusContainerFallback(container);
      return;
    }

    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    const current = document.activeElement as HTMLElement | null;
    const inside = current !== null && container.contains(current);

    if (event.shiftKey) {
      if (!inside || current === first) {
        event.preventDefault();
        last.focus();
      }
    } else if (!inside || current === last) {
      event.preventDefault();
      first.focus();
    }
  }

  function attach(): void {
    if (typeof document === 'undefined' || listenerAttached) return;
    document.addEventListener('keydown', handleKeydown);
    listenerAttached = true;
  }

  function detach(): void {
    if (typeof document === 'undefined' || !listenerAttached) return;
    document.removeEventListener('keydown', handleKeydown);
    listenerAttached = false;
  }

  function restoreFocus(): void {
    const target = previouslyFocused;
    previouslyFocused = null;
    if (target && target.isConnected) {
      target.focus();
    }
  }

  function moveFocusIntoContainer(container: HTMLElement): void {
    const current = document.activeElement as HTMLElement | null;
    if (!current || !container.contains(current)) {
      const focusables = getFocusableElements(container);
      if (focusables[0]) {
        focusables[0].focus();
      } else {
        focusContainerFallback(container);
      }
    }
  }

  watch(
    [active, containerRef],
    ([isActive, container], [wasActive]) => {
      if (typeof document === 'undefined') return;
      if (isActive) {
        if (!wasActive) {
          previouslyFocused =
            document.activeElement instanceof HTMLElement ? document.activeElement : null;
          pushTrap();
        }
        attach();
        if (container && isTopTrap()) {
          moveFocusIntoContainer(container);
        }
      } else if (wasActive) {
        detach();
        removeTrap();
        restoreFocus();
      }
    },
    { immediate: true, flush: 'post' },
  );

  onBeforeUnmount(() => {
    detach();
    removeTrap();
    if (active.value) {
      restoreFocus();
    }
  });
}

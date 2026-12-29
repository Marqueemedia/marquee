/**
 * Pinia store for transient global toast notifications (`ok`, `info`, `warn`, `err`).
 *
 * Caps visible toasts at 4, deduplicates identical notifications within a 1.5s window,
 * and supports hover pause/resume timers and optional navigation or callback actions.
 */
import { ref } from 'vue';
import { defineStore } from 'pinia';

export type ToastTone = 'ok' | 'info' | 'warn' | 'err';

export interface ToastAction {
  label: string;
  to?: string;
  onClick?: () => void;
}

export interface ToastInput {
  title: string;
  description?: string;
  tone?: ToastTone;
  durationMs?: number;
  action?: ToastAction;
}

export interface ToastItem {
  id: string;
  title: string;
  description?: string;
  tone: ToastTone;
  durationMs: number;
  createdAt: number;
  action?: ToastAction;
}

const MAX_VISIBLE_TOASTS = 4;
const DEDUPE_WINDOW_MS = 1500;

export const useToastStore = defineStore('toasts', () => {
  const items = ref<ToastItem[]>([]);
  const timers = new Map<
    string,
    { handle: ReturnType<typeof setTimeout>; remaining: number; startedAt: number; paused: boolean }
  >();
  let seq = 0;

  function clearTimer(id: string): void {
    const entry = timers.get(id);
    if (entry) {
      clearTimeout(entry.handle);
      timers.delete(id);
    }
  }

  function scheduleDismiss(id: string, durationMs: number): void {
    if (durationMs <= 0) return;
    clearTimer(id);
    const startedAt = Date.now();
    const handle = setTimeout(() => {
      timers.delete(id);
      dismiss(id);
    }, durationMs);
    timers.set(id, { handle, remaining: durationMs, startedAt, paused: false });
  }

  function pause(id: string): void {
    const entry = timers.get(id);
    if (!entry || entry.paused) return;
    clearTimeout(entry.handle);
    const elapsed = Date.now() - entry.startedAt;
    entry.remaining = Math.max(800, entry.remaining - elapsed);
    entry.paused = true;
  }

  function resume(id: string): void {
    const entry = timers.get(id);
    if (!entry || !entry.paused) return;
    scheduleDismiss(id, entry.remaining);
  }

  function dismiss(id: string): void {
    clearTimer(id);
    items.value = items.value.filter((t) => t.id !== id);
  }

  function clear(): void {
    for (const id of Array.from(timers.keys())) {
      clearTimer(id);
    }
    items.value = [];
  }

  function push(input: ToastInput): string {
    const tone: ToastTone = input.tone ?? 'info';
    const title = input.title.trim();
    const description = input.description?.trim() || undefined;
    const durationMs = input.durationMs ?? (tone === 'err' ? 6000 : 4000);
    const now = Date.now();

    const existing = items.value.find(
      (t) =>
        t.tone === tone &&
        t.title === title &&
        t.description === description &&
        now - t.createdAt < DEDUPE_WINDOW_MS,
    );
    if (existing) {
      scheduleDismiss(existing.id, durationMs);
      return existing.id;
    }

    const id = `toast-${++seq}-${now}`;
    const nextItem: ToastItem = {
      id,
      title,
      description,
      tone,
      durationMs,
      createdAt: now,
      action: input.action,
    };

    const next = [...items.value, nextItem];
    while (next.length > MAX_VISIBLE_TOASTS) {
      const removed = next.shift();
      if (removed) clearTimer(removed.id);
    }
    items.value = next;
    scheduleDismiss(id, durationMs);
    return id;
  }

  function success(title: string, description?: string, action?: ToastAction): string {
    return push({ title, description, tone: 'ok', action });
  }

  function info(title: string, description?: string, action?: ToastAction): string {
    return push({ title, description, tone: 'info', action });
  }

  function warn(title: string, description?: string, action?: ToastAction): string {
    return push({ title, description, tone: 'warn', action });
  }

  function error(title: string, description?: string, action?: ToastAction): string {
    return push({ title, description, tone: 'err', action });
  }

  return {
    items,
    push,
    success,
    info,
    warn,
    error,
    dismiss,
    pause,
    resume,
    clear,
  };
});

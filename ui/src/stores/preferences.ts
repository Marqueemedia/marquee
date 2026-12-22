/**
 * Pinia store coordinating the per-user UI preferences document (`GET/PUT /api/v1/auth/me/preferences`).
 *
 * Merges feature-owned top-level sections (`appearance`, `dashboard`, etc.) into debounced,
 * serialized full-document PUTs capped below the server's 64 KiB limit, preserving pre-load
 * local mutations and degrading gracefully to local-only mode when unauthenticated.
 */
import { ref } from 'vue';
import { defineStore } from 'pinia';
import { getPreferences, putPreferences } from '@/api/auth';

type PrefsDoc = Record<string, unknown>;

const PUT_DEBOUNCE_MS = 450;
/** Server cap is 64 KiB; stay safely below it. */
const MAX_PREFS_BYTES = 60 * 1024;

function isPlainObject(value: unknown): value is PrefsDoc {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function utf8ByteLength(str: string): number {
  if (typeof TextEncoder !== 'undefined') {
    return new TextEncoder().encode(str).byteLength;
  }
  return str.length;
}

/**
 * Per-user UI preference document synced to `GET/PUT /api/v1/auth/me/preferences`.
 *
 * The server stores one JSON document (PUT replaces it), so every feature writes
 * its own top-level namespace (`appearance`, `dashboard`, `library`, `discover`, …)
 * through `setSection()` and this store merges + serializes debounced full-document PUTs.
 * PUT requires cookie-session auth; failures degrade silently to local-only.
 */
export const usePreferencesStore = defineStore('preferences', () => {
  const doc = ref<PrefsDoc>({});
  const loaded = ref(false);
  const syncState = ref<'idle' | 'saving' | 'synced' | 'local'>('idle');
  let generation = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let loadPromise: Promise<PrefsDoc> | null = null;
  let flushInFlight: Promise<boolean> | null = null;
  let dirtyWhileFlushing = false;
  let dirtyKeysBeforeLoad = new Set<string>();
  let pendingResolvers: Array<(ok: boolean) => void> = [];
  const listeners = new Set<(doc: PrefsDoc) => void>();

  function resolveBatch(batch: Array<(ok: boolean) => void>, ok: boolean): void {
    for (const resolve of batch) resolve(ok);
  }

  async function load(): Promise<PrefsDoc> {
    if (loadPromise) return loadPromise;
    const gen = generation;
    const promise = (async () => {
      let serverDoc: PrefsDoc = {};
      try {
        const raw = await getPreferences();
        serverDoc = isPlainObject(raw) ? raw : {};
      } catch {
        serverDoc = {};
      }
      if (gen !== generation) return {};

      // Preserve any local mutations written while initial load() was in flight.
      if (dirtyKeysBeforeLoad.size > 0) {
        const merged: PrefsDoc = { ...serverDoc };
        for (const key of dirtyKeysBeforeLoad) {
          if (key in doc.value) {
            merged[key] = doc.value[key];
          } else {
            delete merged[key];
          }
        }
        doc.value = merged;
        dirtyKeysBeforeLoad = new Set();
      } else {
        doc.value = serverDoc;
      }

      loaded.value = true;
      for (const listener of listeners) listener(doc.value);
      return doc.value;
    })();
    loadPromise = promise.finally(() => {
      if (loadPromise === promise) loadPromise = null;
    });
    return loadPromise;
  }

  /** Called with the full document after every successful load (hydrate feature stores). */
  function onLoaded(listener: (doc: PrefsDoc) => void): () => void {
    listeners.add(listener);
    if (loaded.value) listener(doc.value);
    return () => listeners.delete(listener);
  }

  function getSection<T = unknown>(key: string): T | undefined {
    return doc.value[key] as T | undefined;
  }

  async function runSerializedFlush(): Promise<boolean> {
    const gen = generation;
    // Wait for any in-flight initial load so PUT never clobbers unread server sections.
    if (loadPromise) {
      await loadPromise.catch(() => undefined);
      if (gen !== generation) return false;
    }

    let lastOk = true;
    do {
      dirtyWhileFlushing = false;
      const batch = pendingResolvers;
      pendingResolvers = [];

      const body = JSON.parse(JSON.stringify(doc.value)) as PrefsDoc;
      const serialized = JSON.stringify(body);
      if (utf8ByteLength(serialized) > MAX_PREFS_BYTES) {
        if (gen === generation) syncState.value = 'local';
        resolveBatch(batch, false);
        lastOk = false;
        continue;
      }

      if (gen === generation) syncState.value = 'saving';
      try {
        await putPreferences(body);
        if (gen !== generation) {
          resolveBatch(batch, false);
          return false;
        }
        if (!dirtyWhileFlushing) {
          syncState.value = 'synced';
        }
        resolveBatch(batch, true);
        lastOk = true;
      } catch {
        if (gen === generation) syncState.value = 'local';
        resolveBatch(batch, false);
        lastOk = false;
      }
    } while (dirtyWhileFlushing && gen === generation);

    return lastOk;
  }

  async function flush(): Promise<boolean> {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    if (flushInFlight) {
      dirtyWhileFlushing = true;
      return flushInFlight;
    }
    const promise = runSerializedFlush();
    flushInFlight = promise.finally(() => {
      if (flushInFlight === promise) flushInFlight = null;
    });
    return flushInFlight;
  }

  /** Reverts one top-level section in local state without triggering a server PUT. */
  function restoreSection(key: string, value: unknown): void {
    const next = { ...doc.value };
    if (value === undefined) delete next[key];
    else next[key] = JSON.parse(JSON.stringify(value));
    doc.value = next;
  }

  /** Replace one top-level section and schedule a debounced PUT of the whole document. */
  function setSection(key: string, value: unknown, immediate = false): Promise<boolean> {
    // Plain JSON copy: never hand Vue reactive proxies to serializers/structuredClone.
    const plain = value === undefined ? undefined : JSON.parse(JSON.stringify(value));
    const next = { ...doc.value };
    if (plain === undefined) delete next[key];
    else next[key] = plain;
    doc.value = next;
    if (!loaded.value) {
      dirtyKeysBeforeLoad.add(key);
    }

    if (immediate) {
      return new Promise((resolve) => {
        pendingResolvers.push(resolve);
        void flush();
      });
    }

    if (timer) clearTimeout(timer);
    return new Promise((resolve) => {
      pendingResolvers.push(resolve);
      timer = setTimeout(() => {
        timer = null;
        void flush();
      }, PUT_DEBOUNCE_MS);
    });
  }

  function reset(): void {
    generation += 1;
    if (timer) clearTimeout(timer);
    timer = null;
    loadPromise = null;
    flushInFlight = null;
    dirtyWhileFlushing = false;
    dirtyKeysBeforeLoad = new Set();
    const batch = pendingResolvers;
    pendingResolvers = [];
    resolveBatch(batch, false);
    doc.value = {};
    loaded.value = false;
    syncState.value = 'idle';
  }

  return {
    doc,
    loaded,
    syncState,
    load,
    onLoaded,
    getSection,
    setSection,
    restoreSection,
    flush,
    reset,
  };
});

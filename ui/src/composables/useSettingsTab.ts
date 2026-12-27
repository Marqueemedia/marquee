/**
 * URL-synchronized tab state composable for Settings views (`?tab=...`).
 *
 * Uses Vue Router's injection keys (`routeLocationKey` / `routerKey`) instead of bare
 * `useRoute()`/`useRouter()` so Settings views mounted standalone in unit tests without a
 * router instance work cleanly without warnings or errors.
 */
import { inject, ref, watch, type Ref } from 'vue';
import { routeLocationKey, routerKey } from 'vue-router';

export function useSettingsTab<T extends string>(
  validTabs: () => readonly T[],
  defaultTab?: T | (() => T),
): Ref<T> {
  const route = inject(routeLocationKey, null);
  const router = inject(routerKey, null);

  function resolveFallback(allowed: readonly T[]): T {
    const candidate = typeof defaultTab === 'function' ? defaultTab() : defaultTab;
    if (candidate && allowed.includes(candidate)) return candidate;
    return allowed[0] ?? (candidate as T);
  }

  function resolveFromQuery(allowed: readonly T[]): T | null {
    const raw = route?.query?.tab;
    if (typeof raw === 'string' && allowed.includes(raw as T)) {
      return raw as T;
    }
    return null;
  }

  const initialAllowed = validTabs();
  const activeTab = ref<T>(
    resolveFromQuery(initialAllowed) ?? resolveFallback(initialAllowed),
  ) as Ref<T>;

  if (route) {
    watch(
      () => route.query.tab,
      (raw) => {
        const allowed = validTabs();
        if (typeof raw === 'string' && allowed.includes(raw as T) && activeTab.value !== raw) {
          activeTab.value = raw as T;
        }
      },
    );
  }

  watch(
    validTabs,
    (allowed) => {
      if (allowed.length > 0 && !allowed.includes(activeTab.value)) {
        activeTab.value = resolveFallback(allowed);
      }
    },
    { deep: true },
  );

  watch(activeTab, (next) => {
    if (!router || !route) return;
    if (route.query.tab === next) return;
    try {
      void Promise.resolve(
        router.replace({ query: { ...route.query, tab: next } }),
      ).catch(() => {
        // Ignore navigation duplication or mock router rejections.
      });
    } catch {
      // Ignore synchronous rejections from minimal router stubs.
    }
  });

  return activeTab;
}

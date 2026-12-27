/**
 * Pinia store for operator Dashboard widget layout, presets, visibility, and width preferences.
 *
 * Persists layout configuration to `localStorage` and synchronizes the `dashboard` namespace
 * with `usePreferencesStore`, normalizing unknown or newly introduced widget IDs on hydration.
 */
import { computed, onScopeDispose, ref } from 'vue';
import { defineStore } from 'pinia';
import { usePreferencesStore } from './preferences';

export type DashboardWidgetId =
  | 'kpi'
  | 'watchlist'
  | 'requests'
  | 'discover'
  | 'recent'
  | 'overnight'
  | 'upcoming'
  | 'triage'
  | 'storage'
  | 'queue'
  | 'services'
  | 'activity';

export type DashboardPresetId = 'balanced' | 'focused' | 'discover' | 'complete';
export type DashboardViewport = 'desktop' | 'mobile';

export interface DashboardWidgetConfig {
  id: DashboardWidgetId;
  title: string;
  width: 'full' | 'half';
  enabled: boolean;
}

interface DashboardLayoutSlot {
  preset: DashboardPresetId;
  widgets: DashboardWidgetConfig[];
  updatedAt: number;
}

interface PersistedDashboardDoc {
  version: 2;
  desktop: DashboardLayoutSlot;
  mobile: DashboardLayoutSlot;
  checklistDismissed: boolean;
}

const STORAGE_KEY = 'marquee.dashboard.v1';

const WIDGET_TITLES: Record<DashboardWidgetId, string> = {
  kpi: 'Library Summary',
  watchlist: 'Your Watchlist',
  requests: 'Pending Requests',
  discover: 'Discover',
  recent: 'Recently Added',
  overnight: 'Overnight Activity',
  upcoming: 'Upcoming Releases (14d)',
  triage: 'Needs Attention',
  storage: 'Storage & Libraries',
  queue: 'Active Downloads & Queue',
  services: 'Services & Health',
  activity: 'Background Tasks',
};

const ALL_WIDGET_IDS: DashboardWidgetId[] = [
  'kpi',
  'watchlist',
  'requests',
  'discover',
  'recent',
  'overnight',
  'upcoming',
  'triage',
  'storage',
  'queue',
  'services',
  'activity',
];

function makePreset(preset: DashboardPresetId): DashboardWidgetConfig[] {
  const mk = (id: DashboardWidgetId, width: 'full' | 'half', enabled: boolean): DashboardWidgetConfig => ({
    id,
    title: WIDGET_TITLES[id],
    width,
    enabled,
  });

  switch (preset) {
    case 'focused':
      return [
        mk('kpi', 'full', true),
        mk('queue', 'half', true),
        mk('triage', 'half', true),
        mk('requests', 'half', true),
        mk('overnight', 'half', true),
        mk('services', 'half', true),
        mk('activity', 'half', true),
        mk('storage', 'half', true),
        mk('upcoming', 'half', false),
        mk('recent', 'full', false),
        mk('watchlist', 'full', false),
        mk('discover', 'full', false),
      ];
    case 'discover':
      return [
        mk('kpi', 'full', true),
        mk('watchlist', 'full', true),
        mk('discover', 'full', true),
        mk('recent', 'full', true),
        mk('requests', 'half', true),
        mk('upcoming', 'half', true),
        mk('queue', 'half', true),
        mk('triage', 'half', true),
        mk('overnight', 'half', false),
        mk('storage', 'half', false),
        mk('services', 'half', false),
        mk('activity', 'half', false),
      ];
    case 'complete':
      return [
        mk('kpi', 'full', true),
        mk('watchlist', 'full', true),
        mk('discover', 'full', true),
        mk('recent', 'full', true),
        mk('requests', 'half', true),
        mk('overnight', 'half', true),
        mk('upcoming', 'half', true),
        mk('triage', 'half', true),
        mk('storage', 'half', true),
        mk('queue', 'half', true),
        mk('services', 'half', true),
        mk('activity', 'half', true),
      ];
    case 'balanced':
    default:
      return [
        mk('kpi', 'full', true),
        mk('watchlist', 'full', true),
        mk('recent', 'full', true),
        mk('requests', 'half', true),
        mk('overnight', 'half', true),
        mk('upcoming', 'half', true),
        mk('triage', 'half', true),
        mk('storage', 'half', true),
        mk('queue', 'half', true),
        mk('services', 'half', true),
        mk('discover', 'full', false),
        mk('activity', 'half', false),
      ];
  }
}

function normalizeWidgets(raw: unknown): DashboardWidgetConfig[] | null {
  if (!Array.isArray(raw)) return null;
  const seen = new Set<DashboardWidgetId>();
  const out: DashboardWidgetConfig[] = [];
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const obj = item as Partial<DashboardWidgetConfig>;
    if (!obj.id || !ALL_WIDGET_IDS.includes(obj.id) || seen.has(obj.id)) continue;
    seen.add(obj.id);
    out.push({
      id: obj.id,
      title: WIDGET_TITLES[obj.id],
      width: obj.width === 'full' ? 'full' : 'half',
      enabled: Boolean(obj.enabled),
    });
  }
  // Ensure any newly introduced widget IDs are appended disabled
  for (const id of ALL_WIDGET_IDS) {
    if (!seen.has(id)) {
      out.push({ id, title: WIDGET_TITLES[id], width: id === 'kpi' || id === 'recent' || id === 'discover' ? 'full' : 'half', enabled: false });
    }
  }
  return out.length > 0 ? out : null;
}

function normalizePreset(raw: unknown): DashboardPresetId {
  return raw === 'focused' || raw === 'discover' || raw === 'complete' ? raw : 'balanced';
}

function makeDefaultSlot(preset: DashboardPresetId = 'balanced'): DashboardLayoutSlot {
  return {
    preset,
    widgets: makePreset(preset),
    updatedAt: 0,
  };
}

function normalizeSlot(raw: unknown): DashboardLayoutSlot | null {
  if (!raw || typeof raw !== 'object') return null;
  const obj = raw as { preset?: unknown; widgets?: unknown; updatedAt?: unknown };
  const widgets = normalizeWidgets(obj.widgets);
  if (!widgets) return null;
  const updatedAt =
    typeof obj.updatedAt === 'number' && Number.isFinite(obj.updatedAt) && obj.updatedAt >= 0
      ? obj.updatedAt
      : 0;
  return {
    preset: normalizePreset(obj.preset),
    widgets,
    updatedAt,
  };
}

function normalizePersistedDoc(raw: unknown): PersistedDashboardDoc | null {
  if (!raw || typeof raw !== 'object') return null;
  const obj = raw as {
    version?: unknown;
    desktop?: unknown;
    mobile?: unknown;
    preset?: unknown;
    widgets?: unknown;
    checklistDismissed?: unknown;
    updatedAt?: unknown;
  };

  // v2 shape with independent desktop & mobile slots
  const desktopSlot = normalizeSlot(obj.desktop);
  const mobileSlot = normalizeSlot(obj.mobile);
  if (desktopSlot || mobileSlot) {
    return {
      version: 2,
      desktop: desktopSlot ?? makeDefaultSlot('balanced'),
      mobile: mobileSlot ?? makeDefaultSlot('balanced'),
      checklistDismissed: Boolean(obj.checklistDismissed),
    };
  }

  // Legacy v1 flat shape -> migrate cleanly into both desktop and mobile slots
  const legacySlot = normalizeSlot(obj);
  if (legacySlot) {
    return {
      version: 2,
      desktop: { ...legacySlot, widgets: legacySlot.widgets.map((w) => ({ ...w })) },
      mobile: { ...legacySlot, widgets: legacySlot.widgets.map((w) => ({ ...w })) },
      checklistDismissed: Boolean(obj.checklistDismissed),
    };
  }

  return null;
}

function detectViewport(): DashboardViewport {
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    return window.matchMedia('(max-width: 767px)').matches ? 'mobile' : 'desktop';
  }
  return 'desktop';
}

function loadLocal(): PersistedDashboardDoc {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) {
      return {
        version: 2,
        desktop: makeDefaultSlot('balanced'),
        mobile: makeDefaultSlot('balanced'),
        checklistDismissed: false,
      };
    }
    const parsed = JSON.parse(raw) as unknown;
    return (
      normalizePersistedDoc(parsed) ?? {
        version: 2,
        desktop: makeDefaultSlot('balanced'),
        mobile: makeDefaultSlot('balanced'),
        checklistDismissed: false,
      }
    );
  } catch {
    return {
      version: 2,
      desktop: makeDefaultSlot('balanced'),
      mobile: makeDefaultSlot('balanced'),
      checklistDismissed: false,
    };
  }
}

function serializeSlot(slot: DashboardLayoutSlot): {
  preset: DashboardPresetId;
  widgets: Array<{ id: DashboardWidgetId; width: 'full' | 'half'; enabled: boolean }>;
  updatedAt: number;
} {
  return {
    preset: slot.preset,
    widgets: slot.widgets.map((w) => ({ id: w.id, width: w.width, enabled: w.enabled })),
    updatedAt: slot.updatedAt,
  };
}

export const useDashboardStore = defineStore('dashboard', () => {
  const initial = loadLocal();
  const layouts = ref<Record<DashboardViewport, DashboardLayoutSlot>>({
    desktop: initial.desktop,
    mobile: initial.mobile,
  });
  const checklistDismissed = ref<boolean>(initial.checklistDismissed);
  const customizeMode = ref<boolean>(false);

  const detectedViewport = ref<DashboardViewport>(detectViewport());
  const editingViewportOverride = ref<DashboardViewport | null>(null);

  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    const mq = window.matchMedia('(max-width: 767px)');
    const onMqChange = (ev: MediaQueryListEvent) => {
      detectedViewport.value = ev.matches ? 'mobile' : 'desktop';
    };
    if (typeof mq.addEventListener === 'function') {
      mq.addEventListener('change', onMqChange);
      onScopeDispose(() => {
        mq.removeEventListener('change', onMqChange);
      });
    }
  }

  const activeViewport = computed<DashboardViewport>(() =>
    customizeMode.value && editingViewportOverride.value
      ? editingViewportOverride.value
      : detectedViewport.value,
  );

  const activeSlot = computed<DashboardLayoutSlot>(() => layouts.value[activeViewport.value]);
  const preset = computed<DashboardPresetId>(() => activeSlot.value.preset);
  const widgets = computed<DashboardWidgetConfig[]>({
    get: () => activeSlot.value.widgets,
    set: (next) => {
      const vp = activeViewport.value;
      layouts.value = {
        ...layouts.value,
        [vp]: {
          ...layouts.value[vp],
          widgets: next,
          updatedAt: Date.now(),
        },
      };
    },
  });

  const preferences = usePreferencesStore();
  let hydrated = false;

  function buildPayload() {
    return {
      version: 2 as const,
      desktop: serializeSlot(layouts.value.desktop),
      mobile: serializeSlot(layouts.value.mobile),
      checklistDismissed: checklistDismissed.value,
    };
  }

  function writeLocal(payload: ReturnType<typeof buildPayload>): void {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
    } catch {
      // Ignore storage quota errors
    }
  }

  function persist(immediate = true): void {
    const payload = buildPayload();
    writeLocal(payload);
    void preferences.setSection('dashboard', payload, immediate);
  }

  let unsubPrefsLoaded: (() => void) | null = null;

  function hydrateFromPreferences(): void {
    if (hydrated) return;
    hydrated = true;
    unsubPrefsLoaded?.();
    unsubPrefsLoaded = preferences.onLoaded((doc) => {
      const serverDoc = normalizePersistedDoc(doc.dashboard);
      if (!serverDoc) {
        // If user already has local customizations not yet on the server, push them up.
        if (layouts.value.desktop.updatedAt > 0 || layouts.value.mobile.updatedAt > 0) {
          void preferences.setSection('dashboard', buildPayload(), true);
        }
        return;
      }

      let localWasNewer = false;
      const mergedDesktop =
        serverDoc.desktop.updatedAt >= layouts.value.desktop.updatedAt
          ? serverDoc.desktop
          : ((localWasNewer = true), layouts.value.desktop);
      const mergedMobile =
        serverDoc.mobile.updatedAt >= layouts.value.mobile.updatedAt
          ? serverDoc.mobile
          : ((localWasNewer = true), layouts.value.mobile);

      layouts.value = {
        desktop: mergedDesktop,
        mobile: mergedMobile,
      };
      if (serverDoc.checklistDismissed) {
        checklistDismissed.value = true;
      }

      const payload = buildPayload();
      writeLocal(payload);
      if (localWasNewer) {
        void preferences.setSection('dashboard', payload, true);
      }
    });
  }

  const enabledWidgets = computed(() => activeSlot.value.widgets.filter((w) => w.enabled));
  const hiddenWidgets = computed(() => activeSlot.value.widgets.filter((w) => !w.enabled));

  function updateActiveSlot(patch: Partial<DashboardLayoutSlot>): void {
    const vp = activeViewport.value;
    layouts.value = {
      ...layouts.value,
      [vp]: {
        ...layouts.value[vp],
        ...patch,
        updatedAt: Date.now(),
      },
    };
    persist(true);
  }

  function setCustomizeMode(next: boolean): void {
    customizeMode.value = next;
    if (!next) {
      editingViewportOverride.value = null;
      void preferences.flush();
    }
  }

  function setEditingViewport(vp: DashboardViewport): void {
    editingViewportOverride.value = vp;
  }

  function applyPreset(next: DashboardPresetId): void {
    updateActiveSlot({
      preset: next,
      widgets: makePreset(next),
    });
  }

  function resetDefaults(): void {
    applyPreset('balanced');
  }

  function setEnabled(id: DashboardWidgetId, enabled: boolean): void {
    updateActiveSlot({
      widgets: activeSlot.value.widgets.map((w) => (w.id === id ? { ...w, enabled } : w)),
    });
  }

  function toggleWidth(id: DashboardWidgetId): void {
    updateActiveSlot({
      widgets: activeSlot.value.widgets.map((w) =>
        w.id === id ? { ...w, width: w.width === 'full' ? 'half' : 'full' } : w,
      ),
    });
  }

  function moveWidget(id: DashboardWidgetId, direction: -1 | 1): void {
    const current = activeSlot.value.widgets;
    const visible = current.filter((w) => w.enabled);
    const idx = visible.findIndex((w) => w.id === id);
    const swapIdx = idx + direction;
    if (idx < 0 || swapIdx < 0 || swapIdx >= visible.length) return;
    const targetId = visible[swapIdx].id;
    const next = [...current];
    const fullIdxA = next.findIndex((w) => w.id === id);
    const fullIdxB = next.findIndex((w) => w.id === targetId);
    if (fullIdxA < 0 || fullIdxB < 0) return;
    [next[fullIdxA], next[fullIdxB]] = [next[fullIdxB], next[fullIdxA]];
    updateActiveSlot({ widgets: next });
  }

  function dismissChecklist(): void {
    checklistDismissed.value = true;
    persist(true);
  }

  function reset(): void {
    layouts.value = {
      desktop: makeDefaultSlot('balanced'),
      mobile: makeDefaultSlot('balanced'),
    };
    checklistDismissed.value = false;
    customizeMode.value = false;
    editingViewportOverride.value = null;
    unsubPrefsLoaded?.();
    unsubPrefsLoaded = null;
    hydrated = false;
    try {
      localStorage.removeItem(STORAGE_KEY);
    } catch {
      // Ignore storage access errors
    }
  }

  return {
    activeViewport,
    preset,
    widgets,
    enabledWidgets,
    hiddenWidgets,
    checklistDismissed,
    customizeMode,
    hydrateFromPreferences,
    setCustomizeMode,
    setEditingViewport,
    applyPreset,
    resetDefaults,
    setEnabled,
    toggleWidth,
    moveWidget,
    dismissChecklist,
    reset,
  };
});

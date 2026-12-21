/**
 * Pinia store for operator Dashboard widget layout, presets, visibility, and width preferences.
 *
 * Persists layout configuration to `localStorage` and synchronizes the `dashboard` namespace
 * with `usePreferencesStore`, normalizing unknown or newly introduced widget IDs on hydration.
 */
import { computed, ref } from 'vue';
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

export interface DashboardWidgetConfig {
  id: DashboardWidgetId;
  title: string;
  width: 'full' | 'half';
  enabled: boolean;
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

function loadLocal(): { preset: DashboardPresetId; widgets: DashboardWidgetConfig[]; checklistDismissed: boolean } {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return { preset: 'balanced', widgets: makePreset('balanced'), checklistDismissed: false };
    const parsed = JSON.parse(raw) as {
      preset?: DashboardPresetId;
      widgets?: unknown;
      checklistDismissed?: boolean;
    };
    const widgets = normalizeWidgets(parsed.widgets) ?? makePreset('balanced');
    const preset: DashboardPresetId =
      parsed.preset === 'focused' || parsed.preset === 'discover' || parsed.preset === 'complete'
        ? parsed.preset
        : 'balanced';
    return { preset, widgets, checklistDismissed: Boolean(parsed.checklistDismissed) };
  } catch {
    return { preset: 'balanced', widgets: makePreset('balanced'), checklistDismissed: false };
  }
}

export const useDashboardStore = defineStore('dashboard', () => {
  const initial = loadLocal();
  const preset = ref<DashboardPresetId>(initial.preset);
  const widgets = ref<DashboardWidgetConfig[]>(initial.widgets);
  const checklistDismissed = ref<boolean>(initial.checklistDismissed);
  const customizeMode = ref<boolean>(false);

  const preferences = usePreferencesStore();
  let hydrated = false;

  function persist(): void {
    const payload = {
      preset: preset.value,
      widgets: widgets.value.map((w) => ({ id: w.id, width: w.width, enabled: w.enabled })),
      checklistDismissed: checklistDismissed.value,
    };
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
    } catch {
      // Ignore storage quota errors
    }
    void preferences.setSection('dashboard', payload);
  }

  function hydrateFromPreferences(): void {
    if (hydrated) return;
    hydrated = true;
    preferences.onLoaded((doc) => {
      const section = doc.dashboard as
        | { preset?: DashboardPresetId; widgets?: unknown; checklistDismissed?: boolean }
        | undefined;
      if (!section) return;
      const normalized = normalizeWidgets(section.widgets);
      if (normalized) widgets.value = normalized;
      if (
        section.preset === 'balanced' ||
        section.preset === 'focused' ||
        section.preset === 'discover' ||
        section.preset === 'complete'
      ) {
        preset.value = section.preset;
      }
      if (typeof section.checklistDismissed === 'boolean') {
        checklistDismissed.value = section.checklistDismissed;
      }
    });
  }

  const enabledWidgets = computed(() => widgets.value.filter((w) => w.enabled));
  const hiddenWidgets = computed(() => widgets.value.filter((w) => !w.enabled));

  function applyPreset(next: DashboardPresetId): void {
    preset.value = next;
    widgets.value = makePreset(next);
    persist();
  }

  function resetDefaults(): void {
    applyPreset('balanced');
  }

  function setEnabled(id: DashboardWidgetId, enabled: boolean): void {
    widgets.value = widgets.value.map((w) => (w.id === id ? { ...w, enabled } : w));
    persist();
  }

  function toggleWidth(id: DashboardWidgetId): void {
    widgets.value = widgets.value.map((w) =>
      w.id === id ? { ...w, width: w.width === 'full' ? 'half' : 'full' } : w,
    );
    persist();
  }

  function moveWidget(id: DashboardWidgetId, direction: -1 | 1): void {
    const visible = widgets.value.filter((w) => w.enabled);
    const idx = visible.findIndex((w) => w.id === id);
    const swapIdx = idx + direction;
    if (idx < 0 || swapIdx < 0 || swapIdx >= visible.length) return;
    const targetId = visible[swapIdx].id;
    const next = [...widgets.value];
    const fullIdxA = next.findIndex((w) => w.id === id);
    const fullIdxB = next.findIndex((w) => w.id === targetId);
    if (fullIdxA < 0 || fullIdxB < 0) return;
    [next[fullIdxA], next[fullIdxB]] = [next[fullIdxB], next[fullIdxA]];
    widgets.value = next;
    persist();
  }

  function dismissChecklist(): void {
    checklistDismissed.value = true;
    persist();
  }

  function reset(): void {
    preset.value = 'balanced';
    widgets.value = makePreset('balanced');
    checklistDismissed.value = false;
    customizeMode.value = false;
    try {
      localStorage.removeItem(STORAGE_KEY);
    } catch {
      // Ignore storage access errors
    }
  }

  return {
    preset,
    widgets,
    enabledWidgets,
    hiddenWidgets,
    checklistDismissed,
    customizeMode,
    hydrateFromPreferences,
    applyPreset,
    resetDefaults,
    setEnabled,
    toggleWidth,
    moveWidget,
    dismissChecklist,
    reset,
  };
});

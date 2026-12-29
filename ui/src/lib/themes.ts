/**
 * Theme preset definitions, corner-radius tokens, DOM application, and `localStorage` persistence.
 *
 * Owns the built-in color palettes, system dark-mode resolution, and strict normalization of saved
 * appearance preferences before applying `data-theme` / `data-radius` attributes to `documentElement`.
 */
export type ThemePresetId =
  | 'neutral'
  | 'amber'
  | 'cobalt'
  | 'emerald'
  | 'violet'
  | 'crimson'
  | 'oled';
export type ColorMode = 'dark' | 'light' | 'system';
export type ResolvedColorMode = 'dark' | 'light';
export type CornerRadius = 'sharp' | 'compact' | 'standard' | 'rounded';

export interface AppearancePreferences {
  preset: ThemePresetId;
  colorMode: ColorMode;
  radius: CornerRadius;
  locale: string;
}

export interface ThemeSwatchTokens {
  bg: string;
  rail: string;
  card: string;
  obi: string;
  accent: string;
  border: string;
}

export interface ThemePresetDefinition {
  id: ThemePresetId;
  isDefault?: boolean;
  nameKey: string;
  descKey: string;
  dark: ThemeSwatchTokens;
  light: ThemeSwatchTokens;
}

export interface CornerRadiusDefinition {
  id: CornerRadius;
  px: string;
  cssValue: string;
  labelKey: string;
  valueKey: string;
}

export const APPEARANCE_STORAGE_KEY = 'marquee.appearance.v2';

export const DEFAULT_APPEARANCE: AppearancePreferences = {
  preset: 'neutral',
  colorMode: 'dark',
  radius: 'compact',
  locale: 'auto',
};

export const THEME_PRESETS: ThemePresetDefinition[] = [
  {
    id: 'neutral',
    isDefault: true,
    nameKey: 'appearance.presets.items.neutral.name',
    descKey: 'appearance.presets.items.neutral.desc',
    dark: {
      bg: '#09090B',
      rail: '#111114',
      card: '#131316',
      obi: '#1D1D21',
      accent: '#FAFAFA',
      border: '#27272A',
    },
    light: {
      bg: '#FFFFFF',
      rail: '#F8F8F9',
      card: '#FFFFFF',
      obi: '#F4F4F5',
      accent: '#18181B',
      border: '#E4E4E7',
    },
  },
  {
    id: 'amber',
    nameKey: 'appearance.presets.items.amber.name',
    descKey: 'appearance.presets.items.amber.desc',
    dark: {
      bg: '#0D0B09',
      rail: '#14110E',
      card: '#161310',
      obi: '#201C17',
      accent: '#F59E0B',
      border: '#2C261F',
    },
    light: {
      bg: '#FFFDF9',
      rail: '#FAF6EE',
      card: '#FFFFFF',
      obi: '#F5EFE4',
      accent: '#A15407',
      border: '#E6DDD0',
    },
  },
  {
    id: 'cobalt',
    nameKey: 'appearance.presets.items.cobalt.name',
    descKey: 'appearance.presets.items.cobalt.desc',
    dark: {
      bg: '#0B0F17',
      rail: '#101622',
      card: '#131926',
      obi: '#1B2334',
      accent: '#60A5FA',
      border: '#243047',
    },
    light: {
      bg: '#F8FAFC',
      rail: '#F1F5F9',
      card: '#FFFFFF',
      obi: '#EEF2F6',
      accent: '#1D4ED8',
      border: '#DCE3ED',
    },
  },
  {
    id: 'emerald',
    nameKey: 'appearance.presets.items.emerald.name',
    descKey: 'appearance.presets.items.emerald.desc',
    dark: {
      bg: '#090E0C',
      rail: '#0F1613',
      card: '#121A17',
      obi: '#1A2420',
      accent: '#34D399',
      border: '#23322C',
    },
    light: {
      bg: '#F8FCFA',
      rail: '#F0F7F4',
      card: '#FFFFFF',
      obi: '#EAF3EE',
      accent: '#047857',
      border: '#D5E5DD',
    },
  },
  {
    id: 'violet',
    nameKey: 'appearance.presets.items.violet.name',
    descKey: 'appearance.presets.items.violet.desc',
    dark: {
      bg: '#0D0B14',
      rail: '#13101D',
      card: '#161221',
      obi: '#1F1A2E',
      accent: '#A78BFA',
      border: '#2B2440',
    },
    light: {
      bg: '#FAF9FF',
      rail: '#F3F1FB',
      card: '#FFFFFF',
      obi: '#EDE9FA',
      accent: '#6D28D9',
      border: '#DDD6F3',
    },
  },
  {
    id: 'crimson',
    nameKey: 'appearance.presets.items.crimson.name',
    descKey: 'appearance.presets.items.crimson.desc',
    dark: {
      bg: '#0E0A0B',
      rail: '#161012',
      card: '#181113',
      obi: '#23191C',
      accent: '#F87171',
      border: '#322226',
    },
    light: {
      bg: '#FFFAFA',
      rail: '#FAF2F2',
      card: '#FFFFFF',
      obi: '#F6EAEA',
      accent: '#C81E1E',
      border: '#E9D6D6',
    },
  },
  {
    id: 'oled',
    nameKey: 'appearance.presets.items.oled.name',
    descKey: 'appearance.presets.items.oled.desc',
    dark: {
      bg: '#000000',
      rail: '#08090C',
      card: '#0C0D10',
      obi: '#14161B',
      accent: '#38BDF8',
      border: '#20232B',
    },
    light: {
      bg: '#F8FAFC',
      rail: '#EEF2F6',
      card: '#FFFFFF',
      obi: '#E8EEF4',
      accent: '#0369A1',
      border: '#D6E0EA',
    },
  },
];

export const CORNER_RADII: CornerRadiusDefinition[] = [
  {
    id: 'sharp',
    px: '2px',
    cssValue: '0.125rem',
    labelKey: 'appearance.radius.items.sharp.label',
    valueKey: 'appearance.radius.items.sharp.value',
  },
  {
    id: 'compact',
    px: '4px',
    cssValue: '0.25rem',
    labelKey: 'appearance.radius.items.compact.label',
    valueKey: 'appearance.radius.items.compact.value',
  },
  {
    id: 'standard',
    px: '6px',
    cssValue: '0.375rem',
    labelKey: 'appearance.radius.items.standard.label',
    valueKey: 'appearance.radius.items.standard.value',
  },
  {
    id: 'rounded',
    px: '8px',
    cssValue: '0.5rem',
    labelKey: 'appearance.radius.items.rounded.label',
    valueKey: 'appearance.radius.items.rounded.value',
  },
];

const LEGACY_PRESET_MAP: Record<string, ThemePresetId> = {
  ink: 'neutral',
  indigo: 'crimson',
  gallery: 'crimson',
  brass: 'amber',
  teal: 'emerald',
};

const LEGACY_RADIUS_MAP: Record<string, CornerRadius> = {
  subtle: 'standard',
  soft: 'rounded',
};

export function isThemePresetId(value: unknown): value is ThemePresetId {
  return (
    value === 'neutral' ||
    value === 'amber' ||
    value === 'cobalt' ||
    value === 'emerald' ||
    value === 'violet' ||
    value === 'crimson' ||
    value === 'oled'
  );
}

export function isColorMode(value: unknown): value is ColorMode {
  return value === 'dark' || value === 'light' || value === 'system';
}

export function isCornerRadius(value: unknown): value is CornerRadius {
  return value === 'sharp' || value === 'compact' || value === 'standard' || value === 'rounded';
}

export function resolveColorMode(colorMode: ColorMode, systemPrefersDark?: boolean): ResolvedColorMode {
  if (colorMode === 'dark' || colorMode === 'light') {
    return colorMode;
  }
  if (typeof systemPrefersDark === 'boolean') {
    return systemPrefersDark ? 'dark' : 'light';
  }
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  }
  return 'dark';
}

export function normalizeAppearance(raw: unknown): AppearancePreferences {
  if (!raw || typeof raw !== 'object') {
    return { ...DEFAULT_APPEARANCE };
  }
  const obj = raw as Record<string, unknown>;
  const rawPreset = typeof obj.preset === 'string' ? obj.preset : '';
  const preset = isThemePresetId(rawPreset)
    ? rawPreset
    : Object.hasOwn(LEGACY_PRESET_MAP, rawPreset)
      ? LEGACY_PRESET_MAP[rawPreset]
      : DEFAULT_APPEARANCE.preset;

  const rawRadius = typeof obj.radius === 'string' ? obj.radius : '';
  const radius = isCornerRadius(rawRadius)
    ? rawRadius
    : Object.hasOwn(LEGACY_RADIUS_MAP, rawRadius)
      ? LEGACY_RADIUS_MAP[rawRadius]
      : DEFAULT_APPEARANCE.radius;

  return {
    preset,
    colorMode: isColorMode(obj.colorMode) ? obj.colorMode : DEFAULT_APPEARANCE.colorMode,
    radius,
    locale:
      typeof obj.locale === 'string' && obj.locale.trim().length > 0
        ? obj.locale.trim()
        : DEFAULT_APPEARANCE.locale,
  };
}

export function loadSavedAppearance(): AppearancePreferences {
  if (typeof window === 'undefined') {
    return { ...DEFAULT_APPEARANCE };
  }
  try {
    const raw = window.localStorage.getItem(APPEARANCE_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_APPEARANCE };
    return normalizeAppearance(JSON.parse(raw));
  } catch {
    return { ...DEFAULT_APPEARANCE };
  }
}

export function saveAppearanceToStorage(prefs: AppearancePreferences): void {
  if (typeof window === 'undefined') return;
  try {
    const plain: AppearancePreferences = {
      preset: prefs.preset,
      colorMode: prefs.colorMode,
      radius: prefs.radius,
      locale: prefs.locale,
    };
    window.localStorage.setItem(APPEARANCE_STORAGE_KEY, JSON.stringify(plain));
  } catch {
    // Ignore storage quota errors
  }
}

export function applyAppearanceToDom(
  prefs: Pick<AppearancePreferences, 'preset' | 'colorMode' | 'radius'>,
  systemPrefersDark?: boolean,
): ResolvedColorMode {
  const resolved = resolveColorMode(prefs.colorMode, systemPrefersDark);
  if (typeof document !== 'undefined') {
    const root = document.documentElement;
    root.setAttribute('data-preset', prefs.preset);
    root.setAttribute('data-mode', resolved);
    root.setAttribute('data-radius', prefs.radius);
    root.classList.toggle('dark', resolved === 'dark');
    root.style.colorScheme = resolved;

    const presetDef = THEME_PRESETS.find((p) => p.id === prefs.preset);
    const metaTheme = document.querySelector('meta[name="theme-color"]');
    if (metaTheme && presetDef) {
      metaTheme.setAttribute('content', resolved === 'dark' ? presetDef.dark.bg : presetDef.light.bg);
    }
  }
  return resolved;
}

export function initAppearance(): { prefs: AppearancePreferences; resolvedMode: ResolvedColorMode } {
  const prefs = loadSavedAppearance();
  const resolvedMode = applyAppearanceToDom(prefs);
  return { prefs, resolvedMode };
}

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import {
  APPEARANCE_STORAGE_KEY,
  applyAppearanceToDom,
  DEFAULT_APPEARANCE,
  loadSavedAppearance,
  THEME_PRESETS,
  type ThemePresetId,
} from '@/lib/themes';
import { useAppearanceStore } from '@/stores/appearance';

function hexToRgb(hex: string): [number, number, number] {
  const clean = hex.replace('#', '');
  return [
    parseInt(clean.slice(0, 2), 16) / 255,
    parseInt(clean.slice(2, 4), 16) / 255,
    parseInt(clean.slice(4, 6), 16) / 255,
  ];
}

function relativeLuminance(rgb: [number, number, number]): number {
  const [r, g, b] = rgb.map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrastRatio(c1: [number, number, number], c2: [number, number, number]): number {
  const l1 = relativeLuminance(c1);
  const l2 = relativeLuminance(c2);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

function blendRgba(rgba: string, bgHex: string): [number, number, number] {
  const m = rgba.match(/rgba\(\s*(\d+),\s*(\d+),\s*(\d+),\s*([\d.]+)\s*\)/);
  if (!m) throw new Error(`Invalid rgba token: ${rgba}`);
  const a = Number(m[4]);
  const fg: [number, number, number] = [Number(m[1]) / 255, Number(m[2]) / 255, Number(m[3]) / 255];
  const bg = hexToRgb(bgHex);
  return [
    fg[0] * a + bg[0] * (1 - a),
    fg[1] * a + bg[1] * (1 - a),
    fg[2] * a + bg[2] * (1 - a),
  ];
}

describe('Modernist Obi Theme Engine', () => {
  beforeEach(() => {
    window.localStorage.clear();
    document.documentElement.removeAttribute('data-preset');
    document.documentElement.removeAttribute('data-mode');
    document.documentElement.removeAttribute('data-radius');
    setActivePinia(createPinia());
  });

  afterEach(() => {
    window.localStorage.clear();
  });

  it('defaults to neutral dark compact and applies DOM attributes', () => {
    const store = useAppearanceStore();
    expect(store.preset).toBe('neutral');
    expect(store.colorMode).toBe('dark');
    expect(store.resolvedMode).toBe('dark');
    expect(store.radius).toBe('compact');

    expect(document.documentElement.getAttribute('data-preset')).toBe('neutral');
    expect(document.documentElement.getAttribute('data-mode')).toBe('dark');
    expect(document.documentElement.getAttribute('data-radius')).toBe('compact');
  });

  it('applies all 7 presets in both dark and light modes', async () => {
    const store = useAppearanceStore();
    const ids: ThemePresetId[] = ['neutral', 'amber', 'cobalt', 'emerald', 'violet', 'crimson', 'oled'];
    expect(THEME_PRESETS.map((p) => p.id)).toEqual(ids);

    for (const id of ids) {
      await store.setPreset(id, false);
      await store.setColorMode('dark', false);
      expect(document.documentElement.getAttribute('data-preset')).toBe(id);
      expect(document.documentElement.getAttribute('data-mode')).toBe('dark');
      expect(document.documentElement.style.colorScheme).toBe('dark');

      await store.setColorMode('light', false);
      expect(document.documentElement.getAttribute('data-preset')).toBe(id);
      expect(document.documentElement.getAttribute('data-mode')).toBe('light');
      expect(document.documentElement.style.colorScheme).toBe('light');
    }
  });

  it('resolves system color mode from OS preference', () => {
    expect(applyAppearanceToDom({ preset: 'cobalt', colorMode: 'system', radius: 'standard' }, true)).toBe('dark');
    expect(document.documentElement.getAttribute('data-mode')).toBe('dark');

    expect(applyAppearanceToDom({ preset: 'cobalt', colorMode: 'system', radius: 'standard' }, false)).toBe('light');
    expect(document.documentElement.getAttribute('data-mode')).toBe('light');
  });

  it('persists radius and preset preferences to localStorage and resets cleanly', async () => {
    const store = useAppearanceStore();
    await store.setPreset('amber', false);
    await store.setColorMode('light', false);
    await store.setRadius('rounded', false);

    expect(document.documentElement.getAttribute('data-radius')).toBe('rounded');
    const saved = loadSavedAppearance();
    expect(saved.preset).toBe('amber');
    expect(saved.colorMode).toBe('light');
    expect(saved.radius).toBe('rounded');

    await store.resetDefaults(false);
    expect(store.preset).toBe(DEFAULT_APPEARANCE.preset);
    expect(store.colorMode).toBe(DEFAULT_APPEARANCE.colorMode);
    expect(store.radius).toBe(DEFAULT_APPEARANCE.radius);
    expect(JSON.parse(window.localStorage.getItem(APPEARANCE_STORAGE_KEY) || '{}').preset).toBe('neutral');
  });

  it('meets WCAG AA (4.5:1) contrast across all 14 theme palettes and matches swatch metadata', () => {
    const css = readFileSync(resolve(__dirname, '../styles/main.css'), 'utf8');
    const blockRe = /:root\[data-preset="(\w+)"\]\[data-mode="(\w+)"\]\s*\{([^}]+)\}/g;
    const seen = new Set<string>();
    const failures: string[] = [];

    for (const match of css.matchAll(blockRe)) {
      const [, preset, mode, body] = match;
      seen.add(`${preset}:${mode}`);
      const tokens = Object.fromEntries(
        Array.from(body.matchAll(/--([\w-]+):\s*([^;]+);/g), (m) => [m[1], m[2].trim()]),
      );

      const surfaces = ['bg', 'card', 'obi'] as const;
      for (const fg of ['fg', 'muted', 'subtle', 'accent', 'ok', 'warn', 'err', 'info'] as const) {
        for (const bg of surfaces) {
          const ratio = contrastRatio(hexToRgb(tokens[fg]), hexToRgb(tokens[bg]));
          if (ratio < 4.5) {
            failures.push(`${preset}/${mode}: --${fg} on --${bg} = ${ratio.toFixed(2)}:1`);
          }
        }
      }

      for (const chipFg of ['fg', 'muted', 'ok', 'warn', 'err', 'info'] as const) {
        const ratio = contrastRatio(hexToRgb(tokens[chipFg]), hexToRgb(tokens.chip));
        if (ratio < 4.5) {
          failures.push(`${preset}/${mode}: --${chipFg} on --chip = ${ratio.toFixed(2)}:1`);
        }
      }

      const btnRatio = contrastRatio(hexToRgb(tokens['accent-fg']), hexToRgb(tokens.accent));
      if (btnRatio < 4.5) {
        failures.push(`${preset}/${mode}: --accent-fg on --accent = ${btnRatio.toFixed(2)}:1`);
      }

      for (const railFg of ['rail-fg', 'rail-muted'] as const) {
        const ratio = contrastRatio(hexToRgb(tokens[railFg]), hexToRgb(tokens.rail));
        if (ratio < 4.5) {
          failures.push(`${preset}/${mode}: --${railFg} on --rail = ${ratio.toFixed(2)}:1`);
        }
      }

      for (const semantic of ['accent', 'ok', 'warn', 'err', 'info'] as const) {
        const softBg = blendRgba(tokens[`${semantic}-soft`], tokens.card);
        const ratio = contrastRatio(hexToRgb(tokens[semantic]), softBg);
        if (ratio < 4.5) {
          failures.push(`${preset}/${mode}: --${semantic} on --${semantic}-soft/card = ${ratio.toFixed(2)}:1`);
        }
      }

      const presetDef = THEME_PRESETS.find((p) => p.id === preset);
      expect(presetDef).toBeDefined();
      const swatch = mode === 'dark' ? presetDef!.dark : presetDef!.light;
      expect(swatch.accent.toUpperCase()).toBe(tokens.accent.toUpperCase());
    }

    expect(seen.size).toBe(14);
    expect(failures).toEqual([]);
  });
});

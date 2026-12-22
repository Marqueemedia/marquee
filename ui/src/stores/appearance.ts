/**
 * Pinia store for visual theme, color mode, corner radius, and locale preferences.
 *
 * Applies appearance tokens synchronously to the DOM and `localStorage` on every change,
 * and syncs the `appearance` section to `usePreferencesStore` when authenticated.
 */
import { computed, ref, watch } from 'vue';
import { usePreferredDark } from '@vueuse/core';
import { defineStore } from 'pinia';
import { usePreferencesStore } from './preferences';
import { applyLocale, resolveEffectiveLocale } from '@/i18n';
import {
  type AppearancePreferences,
  type ColorMode,
  type CornerRadius,
  DEFAULT_APPEARANCE,
  type ResolvedColorMode,
  type ThemePresetId,
  applyAppearanceToDom,
  loadSavedAppearance,
  normalizeAppearance,
  resolveColorMode,
  saveAppearanceToStorage,
} from '@/lib/themes';

export const useAppearanceStore = defineStore('appearance', () => {
  const initial = loadSavedAppearance();
  const prefersDark = usePreferredDark();

  const preset = ref<ThemePresetId>(initial.preset);
  const colorMode = ref<ColorMode>(initial.colorMode);
  const radius = ref<CornerRadius>(initial.radius);
  const locale = ref<string>(initial.locale);
  const saving = ref(false);
  const lastSyncState = ref<'local' | 'synced'>('local');

  const resolvedMode = computed<ResolvedColorMode>(() =>
    resolveColorMode(colorMode.value, prefersDark.value),
  );

  const activeLocale = computed(() => resolveEffectiveLocale(locale.value));

  function snapshot(): AppearancePreferences {
    return {
      preset: preset.value,
      colorMode: colorMode.value,
      radius: radius.value,
      locale: locale.value,
    };
  }

  function applyNow(): void {
    const snap = snapshot();
    applyAppearanceToDom(snap, prefersDark.value);
    saveAppearanceToStorage(snap);
    applyLocale(snap.locale);
  }

  watch(
    [preset, colorMode, radius, locale, prefersDark],
    () => {
      applyNow();
    },
    { immediate: true, flush: 'sync' },
  );

  async function persistToServer(canPersist: boolean): Promise<void> {
    if (!canPersist) {
      lastSyncState.value = 'local';
      return;
    }
    saving.value = true;
    try {
      const ok = await usePreferencesStore().setSection('appearance', snapshot(), true);
      lastSyncState.value = ok ? 'synced' : 'local';
    } finally {
      saving.value = false;
    }
  }

  async function setPreset(next: ThemePresetId, persist = true): Promise<void> {
    preset.value = next;
    await persistToServer(persist);
  }

  async function setColorMode(next: ColorMode, persist = true): Promise<void> {
    colorMode.value = next;
    await persistToServer(persist);
  }

  async function toggleColorMode(persist = true): Promise<void> {
    const next: ColorMode = resolvedMode.value === 'dark' ? 'light' : 'dark';
    await setColorMode(next, persist);
  }

  async function setRadius(next: CornerRadius, persist = true): Promise<void> {
    radius.value = next;
    await persistToServer(persist);
  }

  async function setLocale(next: string, persist = true): Promise<void> {
    locale.value = next;
    await persistToServer(persist);
  }

  async function resetDefaults(persist = true): Promise<void> {
    preset.value = DEFAULT_APPEARANCE.preset;
    colorMode.value = DEFAULT_APPEARANCE.colorMode;
    radius.value = DEFAULT_APPEARANCE.radius;
    locale.value = DEFAULT_APPEARANCE.locale;
    await persistToServer(persist);
  }

  function hydrateFromServer(raw: unknown): void {
    if (!raw || typeof raw !== 'object') return;
    const candidate = (raw as Record<string, unknown>).appearance ?? raw;
    const normalized = normalizeAppearance(candidate);
    preset.value = normalized.preset;
    colorMode.value = normalized.colorMode;
    radius.value = normalized.radius;
    locale.value = normalized.locale;
    lastSyncState.value = 'synced';
  }

  return {
    preset,
    colorMode,
    resolvedMode,
    radius,
    locale,
    activeLocale,
    saving,
    lastSyncState,
    setPreset,
    setColorMode,
    toggleColorMode,
    setRadius,
    setLocale,
    resetDefaults,
    hydrateFromServer,
  };
});

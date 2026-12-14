import { createI18n } from 'vue-i18n';
import { enMessages } from './messages';

export interface SupportedLocale {
  code: string;
  label: string;
}

export const SUPPORTED_LOCALES: SupportedLocale[] = [
  { code: 'en', label: 'English' },
];

export const DEFAULT_LOCALE = 'en';

export function resolveAutoLocale(): string {
  if (typeof navigator === 'undefined') return DEFAULT_LOCALE;
  const candidates = navigator.languages?.length ? navigator.languages : [navigator.language];
  for (const raw of candidates) {
    if (!raw) continue;
    const base = raw.toLowerCase().split('-')[0];
    if (SUPPORTED_LOCALES.some((loc) => loc.code === base)) {
      return base;
    }
  }
  return DEFAULT_LOCALE;
}

export function resolveEffectiveLocale(preference: string | null | undefined): string {
  if (!preference || preference === 'auto') {
    return resolveAutoLocale();
  }
  return SUPPORTED_LOCALES.some((loc) => loc.code === preference)
    ? preference
    : DEFAULT_LOCALE;
}

export const i18n = createI18n({
  legacy: false,
  locale: DEFAULT_LOCALE,
  fallbackLocale: DEFAULT_LOCALE,
  messages: {
    en: enMessages as Record<string, string>,
  },
});

export function applyLocale(preference: string | null | undefined): string {
  const effective = resolveEffectiveLocale(preference);
  i18n.global.locale.value = effective as 'en';
  if (typeof document !== 'undefined') {
    document.documentElement.setAttribute('lang', effective);
  }
  return effective;
}

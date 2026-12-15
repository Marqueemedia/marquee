import core from './locales/en.json';

/**
 * English messages are split into a core file (`locales/en.json`) plus one
 * namespace file per feature area (`locales/en/<namespace>.json`). Each
 * namespace file's top-level keys are merged into the root message tree, so a
 * file containing `{ "library": { ... } }` is addressed as `library.<key>`.
 */
const modules = import.meta.glob<{ default: Record<string, unknown> }>('./locales/en/*.json', {
  eager: true,
});

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

export function deepMerge(
  target: Record<string, unknown>,
  source: Record<string, unknown>,
): Record<string, unknown> {
  for (const [key, value] of Object.entries(source)) {
    const existing = target[key];
    if (isPlainObject(existing) && isPlainObject(value)) {
      deepMerge(existing, value);
    } else {
      target[key] = value;
    }
  }
  return target;
}

function buildEnglish(): Record<string, unknown> {
  const merged = deepMerge({}, JSON.parse(JSON.stringify(core)) as Record<string, unknown>);
  for (const path of Object.keys(modules).sort()) {
    const mod = modules[path];
    if (mod?.default) deepMerge(merged, mod.default);
  }
  return merged;
}

export const enMessages = buildEnglish();

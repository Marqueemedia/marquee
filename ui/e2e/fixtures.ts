/**
 * Shared Playwright E2E fixtures, runtime guards, and seeded-state loader for Marquee v2.
 *
 * Automatically asserts on every test:
 * - Zero uncaught `pageerror` exceptions
 * - Zero `console.error` messages or `[Vue warn]` runtime warnings
 * - Zero HTTP 5xx responses from `/api/v1/*` (and collects unexpected 4xx responses)
 *
 * Also provides reusable helpers for horizontal-overflow and raw i18n key checks.
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test as base, type Page } from '@playwright/test';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
export const STATE_DIR = path.resolve(__dirname, '.state');
export const STORAGE_STATE_PATH = path.join(STATE_DIR, 'admin-storage.json');
export const SEED_STATE_PATH = path.join(STATE_DIR, 'seed-state.json');
export const RUNTIME_PATHS_FILE = path.join(STATE_DIR, 'runtime-paths.json');

export interface RuntimePaths {
  configDir: string;
  dbPath: string;
  mediaRoot: string;
  apiUrl: string;
}

export interface SeedState {
  adminUsername: string;
  users: {
    viewer: { id: string; username: string; password: string; roleId: string; roleName: string };
    requester: { id: string; username: string; password: string; roleId: string; roleName: string };
  };
  libraries: {
    movies: { id: string; name: string; rootFolderId: string; rootPath: string };
    series: { id: string; name: string; rootFolderId: string; rootPath: string };
    anime: { id: string; name: string; rootFolderId: string; rootPath: string };
  };
  virtualLibraries: {
    allMedia: { id: string; name: string };
  };
  media: {
    movie1: { mediaItemId: string; targetId: string; title: string };
    movie2: { mediaItemId: string; targetId: string; title: string };
    series1: { mediaItemId: string; targetId: string; title: string };
    series2: { mediaItemId: string; targetId: string; title: string };
    anime1: { mediaItemId: string; targetId: string; title: string };
    anime2: { mediaItemId: string; targetId: string; title: string };
  };
  profiles: {
    movieId: string | null;
    seriesId: string | null;
    animeId: string | null;
  };
  tags: Array<{ id: string; name: string }>;
}

export function loadRuntimePaths(): RuntimePaths {
  return JSON.parse(fs.readFileSync(RUNTIME_PATHS_FILE, 'utf8')) as RuntimePaths;
}

export function loadSeedState(): SeedState {
  return JSON.parse(fs.readFileSync(SEED_STATE_PATH, 'utf8')) as SeedState;
}

export interface RuntimeAuditLog {
  pageErrors: string[];
  consoleErrors: string[];
  vueWarnings: string[];
  apiServerErrors: string[];
  apiClientErrors: string[];
}

export interface MarqueeFixtures {
  seed: SeedState;
  runtimeLog: RuntimeAuditLog;
  /** Allow specific expected 4xx URLs during negative tests. */
  allowClientErrorPatterns: RegExp[];
}

const RAW_I18N_KEY_RE =
  /\b(?:common|nav|auth|setup|dashboard|library|media|quality|retention|settings|activity|calendar|discover|requests|account|search|collections|people|unmatched|wanted|queue|analytics|errors)\.[a-z][a-zA-Z0-9_]+(?:\.[a-z][a-zA-Z0-9_]+)*\b/g;

// RBAC permission slugs intentionally rendered in API key & role editors.
const RBAC_PERMISSION_SLUGS = new Set([
  'calendar.view',
  'library.view',
  'library.manage',
  'library.delete',
  'queue.view',
  'queue.manage',
  'requests.create',
  'requests.manage',
  'requests.auto_approve',
  'requests.unlimited',
  'system.settings',
  'system.users',
  'system.audit',
  'users.invite',
]);

export async function waitForAppSettled(page: Page): Promise<void> {
  await page.waitForLoadState('domcontentloaded');
  // Let initial reactive API calls settle without hanging on long-lived SSE streams.
  await page.waitForTimeout(450);
  // Wait for obvious loading spinners or "Loading…" states if they clear quickly.
  const loadingText = page.getByText(/^Loading\b/i).first();
  if (await loadingText.isVisible().catch(() => false)) {
    await loadingText.waitFor({ state: 'hidden', timeout: 8_000 }).catch(() => {});
  }
}

export async function checkNoHorizontalOverflow(
  page: Page,
  label: string,
): Promise<{ ok: boolean; scrollWidth: number; innerWidth: number; offenders: string[] }> {
  const result = await page.evaluate(() => {
    const innerWidth = window.innerWidth;
    const scrollWidth = document.documentElement.scrollWidth;
    const offenders: string[] = [];
    if (scrollWidth > innerWidth + 1) {
      for (const el of Array.from(document.querySelectorAll<HTMLElement>('*'))) {
        const rect = el.getBoundingClientRect();
        if (rect.width === 0 || rect.height === 0) continue;
        if (rect.right > innerWidth + 2) {
          const style = window.getComputedStyle(el);
          if (style.visibility === 'hidden' || style.display === 'none') continue;
          const tag = el.tagName.toLowerCase();
          const cls = typeof el.className === 'string' ? el.className.split(/\s+/).slice(0, 3).join('.') : '';
          offenders.push(
            `${tag}${cls ? '.' + cls : ''} (right=${Math.round(rect.right)}px > ${innerWidth}px, text="${(el.innerText || '').trim().slice(0, 40)}")`,
          );
          if (offenders.length >= 8) break;
        }
      }
    }
    return { ok: scrollWidth <= innerWidth + 1, scrollWidth, innerWidth, offenders };
  });
  if (!result.ok) {
    console.warn(`[overflow] ${label}: scrollWidth=${result.scrollWidth} > innerWidth=${result.innerWidth}`, result.offenders);
  }
  return result;
}

export async function findRawI18nKeys(page: Page): Promise<string[]> {
  const text = await page.evaluate(() => document.body.innerText || '');
  const matches = (text.match(RAW_I18N_KEY_RE) || []).filter((k) => !RBAC_PERMISSION_SLUGS.has(k));
  return Array.from(new Set(matches));
}

export const test = base.extend<MarqueeFixtures>({
  seed: async ({}, use) => {
    await use(loadSeedState());
  },

  allowClientErrorPatterns: async ({}, use) => {
    const patterns: RegExp[] = [];
    await use(patterns);
  },

  runtimeLog: [
    async ({ page, allowClientErrorPatterns }, use) => {
      const log: RuntimeAuditLog = {
        pageErrors: [],
        consoleErrors: [],
        vueWarnings: [],
        apiServerErrors: [],
        apiClientErrors: [],
      };

      page.on('pageerror', (err) => {
        log.pageErrors.push(`${err.name}: ${err.message}`);
      });

      page.on('console', (msg) => {
        const type = msg.type();
        const text = msg.text();
        if (type === 'error') {
          // Ignore benign SSE abort noise during rapid navigation.
          if (/EventSource|net::ERR_ABORTED/i.test(text)) return;
          log.consoleErrors.push(text);
        } else if (type === 'warning' && text.includes('[Vue warn]')) {
          log.vueWarnings.push(text);
        }
      });

      page.on('response', (res) => {
        const url = res.url();
        if (!url.includes('/api/v1/')) return;
        const status = res.status();
        const req = res.request();
        const entry = `${req.method()} ${new URL(url).pathname} -> ${status}`;
        if (status >= 500) {
          log.apiServerErrors.push(entry);
        } else if (status >= 400) {
          const allowed = allowClientErrorPatterns.some((re) => re.test(url));
          if (!allowed) {
            log.apiClientErrors.push(entry);
          }
        }
      });

      await use(log);

      expect(log.pageErrors, `Uncaught pageerror(s):\n${log.pageErrors.join('\n')}`).toEqual([]);
      expect(
        log.consoleErrors,
        `Console error(s):\n${log.consoleErrors.join('\n')}\nAPI 4xx:\n${log.apiClientErrors.join('\n')}`,
      ).toEqual([]);
      expect(log.vueWarnings, `Vue warning(s):\n${log.vueWarnings.join('\n')}`).toEqual([]);
      expect(log.apiServerErrors, `5xx API error(s):\n${log.apiServerErrors.join('\n')}`).toEqual([]);
    },
    { auto: true },
  ],
});

export { expect };

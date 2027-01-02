/**
 * Automated WCAG 2.1 AA accessibility & Light/Dark theme audit powered by `@axe-core/playwright`.
 *
 * Sweeps representative application views and open modals in both Dark and Light color modes,
 * persists a structured JSON report under `ui/e2e/.state/a11y-report.json`, and fails on any
 * `critical` or `serious` violations.
 */
import fs from 'node:fs';
import path from 'node:path';
import AxeBuilder from '@axe-core/playwright';
import type { Page } from '@playwright/test';
import { expect, STATE_DIR, test, waitForAppSettled } from './fixtures';

interface A11yFinding {
  mode: 'dark' | 'light';
  context: string;
  id: string;
  impact: string;
  help: string;
  nodeCount: number;
  samples: Array<{ target: string; html: string; failureSummary: string }>;
}

async function ensureColorMode(page: Page, desired: 'dark' | 'light'): Promise<void> {
  const current = await page.evaluate(
    () => document.documentElement.getAttribute('data-mode') || 'dark',
  );
  if (current !== desired) {
    await page.getByRole('button', { name: 'Toggle Dark / Light mode' }).click();
    await page.waitForFunction(
      (mode) => document.documentElement.getAttribute('data-mode') === mode,
      desired,
      { timeout: 5_000 },
    );
    await page.waitForTimeout(150);
  }
}

async function navigateSpa(page: Page, targetPath: string): Promise<void> {
  if (page.url() === 'about:blank') {
    await page.goto(targetPath);
  } else {
    await page.evaluate((nextPath) => {
      window.history.pushState(window.history.state, '', nextPath);
      window.dispatchEvent(new PopStateEvent('popstate', { state: window.history.state }));
    }, targetPath);
  }
  await waitForAppSettled(page);
}

async function waitForModalSettled(page: Page): Promise<void> {
  await expect(page.getByRole('dialog')).toBeVisible();
  await page.waitForFunction(
    () => {
      const panel = document.querySelector<HTMLElement>('[data-modal-panel]');
      if (!panel) return false;
      const dialog = panel.closest<HTMLElement>('[role="dialog"]');
      const panelOpacity = Number(window.getComputedStyle(panel).opacity);
      const dialogOpacity = dialog ? Number(window.getComputedStyle(dialog).opacity) : 1;
      return panelOpacity >= 0.99 && dialogOpacity >= 0.99;
    },
    null,
    { timeout: 3_000 },
  );
  await page.waitForTimeout(80);
}

async function scanA11y(
  page: Page,
  mode: 'dark' | 'light',
  context: string,
  findings: A11yFinding[],
): Promise<void> {
  const results = await new AxeBuilder({ page })
    .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa'])
    .analyze();

  for (const v of results.violations) {
    findings.push({
      mode,
      context,
      id: v.id,
      impact: v.impact ?? 'unknown',
      help: v.help,
      nodeCount: v.nodes.length,
      samples: v.nodes.slice(0, 3).map((n) => ({
        target: n.target.join(' '),
        html: n.html.slice(0, 160),
        failureSummary: (n.failureSummary ?? '').replace(/\s+/g, ' ').slice(0, 220),
      })),
    });
  }
}

test.describe('Accessibility (WCAG 2.1 AA) and Light/Dark theme audit', () => {
  test('core routes and modals have zero critical or serious axe violations in Dark and Light modes', async ({
    page,
    seed,
  }) => {
    test.setTimeout(180_000);
    const findings: A11yFinding[] = [];

    const routes: Array<{ label: string; path: string }> = [
      { label: 'Dashboard', path: '/' },
      { label: 'Movies Library', path: `/library/${seed.libraries.movies.id}` },
      { label: 'Movie Detail', path: `/media/${seed.media.movie1.mediaItemId}` },
      { label: 'TV Series Detail', path: `/media/${seed.media.series1.mediaItemId}` },
      { label: 'Queue', path: '/queue' },
      { label: 'Streaming Activity', path: '/streaming' },
      { label: 'Wanted', path: '/wanted' },
      { label: 'Requests', path: '/requests' },
      { label: 'Calendar', path: '/calendar' },
      { label: 'Discover', path: '/discover' },
      { label: 'Movie Night Matchmaker', path: '/discover/matchmaker' },
      { label: 'Account Profile', path: '/account/profile' },
      { label: 'Account Rewind', path: '/account/rewind' },
      { label: 'Account Appearance', path: '/account/appearance' },
      { label: 'Settings: Libraries', path: '/settings/libraries' },
      { label: 'Settings: Versions & Routing', path: '/settings/versions' },
      { label: 'Settings: Retention', path: '/settings/retention' },
      { label: 'Settings: Subtitles', path: '/settings/subtitles' },
      { label: 'Settings: Quality', path: '/settings/quality' },
      { label: 'Settings: Import Lists', path: '/settings/import-lists' },
      { label: 'Settings: Activity Monitors', path: '/settings/activity-monitors' },
      { label: 'Settings: Users', path: '/settings/users' },
      { label: 'Settings: System', path: '/settings/system' },
    ];

    await page.goto('/');
    await waitForAppSettled(page);

    for (const mode of ['dark', 'light'] as const) {
      await ensureColorMode(page, mode);

      for (const r of routes) {
        await navigateSpa(page, r.path);
        await scanA11y(page, mode, r.label, findings);
      }

      // Open key modals and scan them in both modes
      await navigateSpa(page, '/settings/libraries');
      await page.getByRole('button', { name: /Add Library/i }).click();
      await waitForModalSettled(page);
      await scanA11y(page, mode, 'Modal: LibraryFormModal', findings);
      await page.getByRole('dialog').getByRole('button', { name: /Cancel|Close/i }).first().click();

      await navigateSpa(page, '/settings/retention');
      await page.locator('[data-new-rule]').click();
      await waitForModalSettled(page);
      await scanA11y(page, mode, 'Modal: RetentionRuleEditorModal', findings);
      await page.getByRole('dialog').getByRole('button', { name: /Cancel|Close/i }).first().click();

      await navigateSpa(page, `/library/${seed.libraries.movies.id}`);
      await page.getByRole('button', { name: /^Select$/i }).first().click();
      await page.locator('[data-select-mode-bar]').getByRole('button', { name: /^Select Loaded/i }).click();
      await page.locator('[data-select-mode-bar]').getByRole('button', { name: /^Mass Edit$/i }).click();
      await waitForModalSettled(page);
      await scanA11y(page, mode, 'Modal: MassEditModal', findings);
      await page.getByRole('dialog').getByRole('button', { name: /Cancel|Close/i }).first().click();
    }

    // Restore dark mode for subsequent tests
    await ensureColorMode(page, 'dark');

    const reportPath = path.join(STATE_DIR, 'a11y-report.json');
    fs.writeFileSync(reportPath, JSON.stringify(findings, null, 2));

    const severe = findings.filter((f) => f.impact === 'critical' || f.impact === 'serious');
    if (findings.length > 0) {
      const grouped = new Map<string, { impact: string; help: string; contexts: Set<string>; nodes: number }>();
      for (const f of findings) {
        const key = `${f.impact}:${f.id}`;
        const cur = grouped.get(key) ?? { impact: f.impact, help: f.help, contexts: new Set(), nodes: 0 };
        cur.contexts.add(`${f.mode}/${f.context}`);
        cur.nodes += f.nodeCount;
        grouped.set(key, cur);
      }
      console.log('\n[a11y-summary]');
      for (const [key, g] of grouped) {
        console.log(`  ${key} (${g.nodes} nodes across ${g.contexts.size} views): ${g.help}`);
      }
    }

    expect(
      severe,
      `Found ${severe.length} critical/serious WCAG 2.1 AA violation(s). Full report: ${reportPath}\n` +
        severe
          .slice(0, 12)
          .map(
            (s) =>
              `- [${s.impact}] ${s.id} (${s.mode} / ${s.context}): ${s.help} -> ${s.samples[0]?.target ?? ''} (${s.samples[0]?.failureSummary ?? ''})`,
          )
          .join('\n'),
    ).toEqual([]);
  });
});

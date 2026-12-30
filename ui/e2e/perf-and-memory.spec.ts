/**
 * Navigation memory-leak detection and route performance / CLS audit powered by Chromium CDP.
 *
 * Measures:
 * 1. Heap, DOM node, and JS event-listener retention across 50 SPA route navigations + 12 modal open/close cycles
 *    (with explicit V8 GC via `HeapProfiler.collectGarbage` before baseline and final snapshots).
 * 2. Route settle duration, Cumulative Layout Shift (CLS), and long-task duration across flagship views.
 *
 * Persists detailed JSON telemetry to `ui/e2e/.state/perf-memory-report.json`.
 */
import fs from 'node:fs';
import path from 'node:path';
import type { CDPSession, Page } from '@playwright/test';
import { expect, STATE_DIR, test, waitForAppSettled } from './fixtures';

interface CdpMetricsSnapshot {
  jsHeapUsedBytes: number;
  jsHeapUsedMb: number;
  nodes: number;
  jsEventListeners: number;
  documents: number;
}

interface RoutePerfRecord {
  label: string;
  path: string;
  settleMs: number;
  cls: number;
  maxLongTaskMs: number;
  longTaskCount: number;
}

async function navigateSpa(page: Page, targetPath: string): Promise<void> {
  await page.evaluate((nextPath) => {
    window.history.pushState(window.history.state, '', nextPath);
    window.dispatchEvent(new PopStateEvent('popstate', { state: window.history.state }));
  }, targetPath);
  await waitForAppSettled(page);
}

async function collectCdpMetrics(cdp: CDPSession): Promise<CdpMetricsSnapshot> {
  await cdp.send('HeapProfiler.collectGarbage');
  await new Promise((r) => setTimeout(r, 150));
  await cdp.send('HeapProfiler.collectGarbage');

  const { metrics } = await cdp.send('Performance.getMetrics');
  const map = new Map(metrics.map((m) => [m.name, m.value]));
  const jsHeapUsedBytes = map.get('JSHeapUsedSize') ?? 0;
  return {
    jsHeapUsedBytes,
    jsHeapUsedMb: Number((jsHeapUsedBytes / (1024 * 1024)).toFixed(2)),
    nodes: Math.round(map.get('Nodes') ?? 0),
    jsEventListeners: Math.round(map.get('JSEventListeners') ?? 0),
    documents: Math.round(map.get('Documents') ?? 0),
  };
}

test.describe('Memory-leak and performance telemetry', () => {
  test('repeated SPA navigation and modal churn retain bounded heap, DOM nodes, and event listeners', async ({
    page,
    context,
    seed,
  }) => {
    test.setTimeout(180_000);

    const cdp = await context.newCDPSession(page);
    await cdp.send('Performance.enable');
    await cdp.send('HeapProfiler.enable');

    const cycleRoutes = [
      '/',
      `/library/${seed.libraries.movies.id}`,
      `/media/${seed.media.movie1.mediaItemId}`,
      `/media/${seed.media.series1.mediaItemId}`,
      '/queue',
      '/calendar',
      '/discover',
      '/settings/libraries',
      '/settings/quality',
      '/settings/system',
    ];

    const runOneCycle = async () => {
      for (const route of cycleRoutes) {
        await navigateSpa(page, route);
      }

      // Churn 3 heavy modals (open + close) to catch leaked window/document listeners or detached Teleport trees
      await navigateSpa(page, '/settings/libraries');
      await page.getByRole('button', { name: /Add Library/i }).click();
      await expect(page.getByRole('dialog')).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(page.getByRole('dialog')).toBeHidden();

      await navigateSpa(page, '/settings/retention');
      await page.locator('[data-new-rule]').click();
      await expect(page.getByRole('dialog')).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(page.getByRole('dialog')).toBeHidden();

      await navigateSpa(page, `/library/${seed.libraries.movies.id}`);
      await page.getByRole('button', { name: /^Select$/i }).first().click();
      await page.locator('[data-select-mode-bar]').getByRole('button', { name: /^Select Loaded/i }).click();
      await page.locator('[data-select-mode-bar]').getByRole('button', { name: /^Mass Edit$/i }).click();
      await expect(page.getByRole('dialog')).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(page.getByRole('dialog')).toBeHidden();
      // Exit select mode cleanly
      await page.locator('[data-select-mode-bar]').getByRole('button', { name: /Cancel|Done/i }).first().click();

      // Always finish cycle on Dashboard so baseline & final DOM are directly comparable
      await navigateSpa(page, '/');
    };

    await page.goto('/');
    await waitForAppSettled(page);

    // Warmup cycle loads lazy route chunks and initializes stores/caches
    await runOneCycle();
    const baseline = await collectCdpMetrics(cdp);

    // Run 4 measured churn cycles (40+ route navigations + 12 modal cycles)
    const snapshots: CdpMetricsSnapshot[] = [baseline];
    for (let i = 0; i < 4; i++) {
      await runOneCycle();
      snapshots.push(await collectCdpMetrics(cdp));
    }

    const finalSnap = snapshots[snapshots.length - 1]!;
    const heapDeltaMb = Number((finalSnap.jsHeapUsedMb - baseline.jsHeapUsedMb).toFixed(2));
    const nodesDelta = finalSnap.nodes - baseline.nodes;
    const listenersDelta = finalSnap.jsEventListeners - baseline.jsEventListeners;

    const reportPath = path.join(STATE_DIR, 'perf-memory-report.json');
    const existing = fs.existsSync(reportPath)
      ? (JSON.parse(fs.readFileSync(reportPath, 'utf8')) as Record<string, unknown>)
      : {};
    fs.writeFileSync(
      reportPath,
      JSON.stringify(
        {
          ...existing,
          memoryChurn: {
            cycles: 4,
            baseline,
            final: finalSnap,
            deltas: { heapDeltaMb, nodesDelta, listenersDelta },
            snapshots,
          },
        },
        null,
        2,
      ),
    );

    console.log(
      `[memory-audit] baseline=${baseline.jsHeapUsedMb}MB (${baseline.nodes} nodes, ${baseline.jsEventListeners} listeners) -> ` +
        `final=${finalSnap.jsHeapUsedMb}MB (${finalSnap.nodes} nodes, ${finalSnap.jsEventListeners} listeners) | ` +
        `delta: heap=${heapDeltaMb}MB, nodes=${nodesDelta}, listeners=${listenersDelta}`,
    );

    await cdp.detach();

    // Generous regression guardrails that catch real leaks without flaking on V8 GC variance
    expect(
      heapDeltaMb,
      `Suspected JS heap leak after 4 full route/modal cycles: +${heapDeltaMb} MB`,
    ).toBeLessThanOrEqual(25);
    expect(
      nodesDelta,
      `Suspected detached DOM node leak after 4 cycles: +${nodesDelta} nodes`,
    ).toBeLessThanOrEqual(1500);
    expect(
      listenersDelta,
      `Suspected JS event listener leak after 4 cycles: +${listenersDelta} listeners`,
    ).toBeLessThanOrEqual(500);
  });

  test('flagship routes meet CLS (<= 0.1) and render settle performance budgets', async ({ page, seed }) => {
    test.setTimeout(120_000);

    await page.addInitScript(() => {
      const w = window as unknown as {
        __marqueePerf: { cls: number; longTasks: number[] };
      };
      w.__marqueePerf = { cls: 0, longTasks: [] };

      try {
        new PerformanceObserver((list) => {
          for (const entry of list.getEntries() as Array<PerformanceEntry & { hadRecentInput?: boolean; value?: number }>) {
            if (!entry.hadRecentInput && typeof entry.value === 'number') {
              w.__marqueePerf.cls += entry.value;
            }
          }
        }).observe({ type: 'layout-shift', buffered: true });
      } catch {
        // Unsupported in older engines
      }

      try {
        new PerformanceObserver((list) => {
          for (const entry of list.getEntries()) {
            w.__marqueePerf.longTasks.push(entry.duration);
          }
        }).observe({ type: 'longtask', buffered: true });
      } catch {
        // Unsupported
      }
    });

    const flagshipRoutes: Array<{ label: string; path: string }> = [
      { label: 'Dashboard', path: '/' },
      { label: 'Movies Library', path: `/library/${seed.libraries.movies.id}` },
      { label: 'Movie Detail', path: `/media/${seed.media.movie1.mediaItemId}` },
      { label: 'TV Series Detail', path: `/media/${seed.media.series1.mediaItemId}` },
      { label: 'Calendar', path: '/calendar' },
      { label: 'Discover', path: '/discover' },
      { label: 'Settings: Quality', path: '/settings/quality' },
      { label: 'Settings: System', path: '/settings/system' },
    ];

    const records: RoutePerfRecord[] = [];

    for (const r of flagshipRoutes) {
      const started = Date.now();
      await page.goto(r.path);
      await waitForAppSettled(page);
      const settleMs = Date.now() - started;

      const perf = await page.evaluate(() => {
        const w = window as unknown as {
          __marqueePerf?: { cls: number; longTasks: number[] };
        };
        const p = w.__marqueePerf ?? { cls: 0, longTasks: [] };
        return {
          cls: Number(p.cls.toFixed(4)),
          maxLongTaskMs: p.longTasks.length ? Math.round(Math.max(...p.longTasks)) : 0,
          longTaskCount: p.longTasks.length,
        };
      });

      records.push({
        label: r.label,
        path: r.path,
        settleMs,
        cls: perf.cls,
        maxLongTaskMs: perf.maxLongTaskMs,
        longTaskCount: perf.longTaskCount,
      });
    }

    const reportPath = path.join(STATE_DIR, 'perf-memory-report.json');
    const existing = fs.existsSync(reportPath)
      ? (JSON.parse(fs.readFileSync(reportPath, 'utf8')) as Record<string, unknown>)
      : {};
    fs.writeFileSync(reportPath, JSON.stringify({ ...existing, routePerformance: records }, null, 2));

    console.log('\n[perf-summary]');
    for (const rec of records) {
      console.log(
        `  ${rec.label.padEnd(20)} settle=${String(rec.settleMs).padStart(4)}ms  CLS=${rec.cls.toFixed(4)}  maxLongTask=${rec.maxLongTaskMs}ms (${rec.longTaskCount})`,
      );
    }

    const clsViolations = records.filter((r) => r.cls > 0.1);
    const slowRoutes = records.filter((r) => r.settleMs > 5_000);

    expect(
      clsViolations,
      `Routes exceeding CLS 0.1 budget:\n${clsViolations.map((v) => `${v.label}: CLS=${v.cls}`).join('\n')}`,
    ).toEqual([]);
    expect(
      slowRoutes,
      `Routes exceeding 5s settle budget:\n${slowRoutes.map((v) => `${v.label}: ${v.settleMs}ms`).join('\n')}`,
    ).toEqual([]);
  });
});

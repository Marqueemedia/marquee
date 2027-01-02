/**
 * End-to-end Playwright verification for the 4-step Sonarr/Radarr live migration wizard
 * under `/settings/system?tab=migrate` using an in-process mock Radarr v5 HTTP server.
 */
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { checkNoHorizontalOverflow, expect, test, waitForAppSettled } from './fixtures';

async function startMockRadarrServer(): Promise<{ url: string; close: () => Promise<void> }> {
  const server = http.createServer((req, res) => {
    const reqUrl = new URL(req.url ?? '/', 'http://127.0.0.1');
    res.setHeader('Content-Type', 'application/json');
    const json = (body: unknown) => {
      res.writeHead(200);
      res.end(JSON.stringify(body));
    };

    switch (reqUrl.pathname) {
      case '/api/v3/system/status':
        return json({ appName: 'Radarr', instanceName: 'Radarr-E2E', version: '5.16.0.9500' });
      case '/api/v3/rootfolder':
        return json([{ id: 1, path: '/movies', freeSpace: 10_000_000_000 }]);
      case '/api/v3/tag':
        return json([{ id: 1, label: 'e2e-migrated' }]);
      case '/api/v3/qualityprofile':
        return json([
          {
            id: 1,
            name: 'E2E HD Profile',
            upgradeAllowed: true,
            cutoff: 7,
            items: [{ quality: { id: 7, name: 'Bluray-1080p' }, allowed: true }],
            minFormatScore: 0,
            cutoffFormatScore: 1000,
            minUpgradeFormatScore: 1,
            formatItems: [],
          },
        ]);
      case '/api/v3/movie':
        return json([
          {
            id: 1,
            title: 'Blade Runner 2049',
            year: 2017,
            tmdbId: 335984,
            monitored: true,
            minimumAvailability: 'released',
            qualityProfileId: 1,
            path: '/movies/Blade Runner 2049 (2017)',
            rootFolderPath: '/movies',
            tags: [1],
            hasFile: false,
          },
        ]);
      case '/api/v3/indexer':
        return json([
          {
            id: 1,
            name: 'Geek',
            implementation: 'Newznab',
            fields: [{ name: 'baseUrl', value: 'http://prowlarr:9696/1/api' }],
          },
        ]);
      case '/api/v3/blocklist':
        return json({ page: 1, pageSize: 250, totalRecords: 0, records: [] });
      case '/api/v3/config/naming':
      case '/api/v3/config/mediamanagement':
        return json({});
      default:
        return json([]);
    }
  });

  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const addr = server.address() as AddressInfo;
  return {
    url: `http://127.0.0.1:${addr.port}`,
    close: () => new Promise<void>((resolve, reject) => server.close((e) => (e ? reject(e) : resolve()))),
  };
}

test('completes 4-step Radarr v5 live migration wizard end-to-end with zero overflow', async ({
  page,
}) => {
  const mockRadarr = await startMockRadarrServer();
  const consoleErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });

  try {
    await page.goto('/settings/system?tab=migrate');
    await waitForAppSettled(page);
    await expect(page.getByText('STEP 1 — CONNECT TO SONARR OR RADARR')).toBeVisible();
    await checkNoHorizontalOverflow(page, 'migrate-step1-desktop');

    await page.locator('#arr-mig-url').fill(mockRadarr.url);
    await page.locator('#arr-mig-api-key').fill('e2e-radarr-secret-key');
    await page.getByRole('button', { name: /Connect & Inspect/i }).click();

    await expect(page.getByText('Radarr-E2E')).toBeVisible();
    await expect(page.getByText(/Prowlarr-managed indexer/i)).toBeVisible();

    await page.getByRole('button', { name: /Continue to Mapping/i }).click();
    await expect(page.getByText('STEP 2 — ROOT FOLDER MAPPING')).toBeVisible();

    // Uncheck background metadata refresh so E2E stays 100% offline.
    const refreshCheckbox = page.getByLabel(/Queue background metadata refresh afterward/i);
    if (await refreshCheckbox.isChecked()) {
      await refreshCheckbox.uncheck();
    }

    await page.getByRole('button', { name: /Run Dry-Run Preview/i }).click();
    await expect(page.getByText('STEP 3 — DRY-RUN COMPATIBILITY REPORT')).toBeVisible();
    await expect(page.getByText('No changes written yet')).toBeVisible();
    await checkNoHorizontalOverflow(page, 'migrate-step3-desktop');

    await page.getByRole('button', { name: /Start Migration/i }).click();
    await expect(page.getByText('STEP 4 — MIGRATION PROGRESS')).toBeVisible();
    await expect(page.getByText(/Migration completed from radarr/i)).toBeVisible({ timeout: 20_000 });
    expect(consoleErrors).toEqual([]);
  } finally {
    await mockRadarr.close();
  }
});

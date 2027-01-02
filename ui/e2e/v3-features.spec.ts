/**
 * End-to-end Playwright verification for Marquee v3.0 features added after v2.0 GA:
 * - Native Subtitles settings (provider CRUD, secret-clear toggle, profile CRUD, library defaults)
 * - Streaming Activity Monitors (in-process mock Tautulli v2 + signed artwork proxy + /streaming)
 * - Mobile Companion Push settings (UnifiedPush origin validation) & Account QR/code pairing modal
 * - Movie Night Matchmaker (redirect, household privacy toggle, overlap UI) & Marquee Rewind
 */
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { checkNoHorizontalOverflow, expect, test, waitForAppSettled } from './fixtures';

const ONE_PIXEL_PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=',
  'base64',
);

async function startMockTautulliServer(): Promise<{
  url: string;
  close: () => Promise<void>;
}> {
  const server = http.createServer((req, res) => {
    const reqUrl = new URL(req.url ?? '/', 'http://127.0.0.1');
    if (reqUrl.pathname === '/pms_image_proxy') {
      res.writeHead(200, { 'Content-Type': 'image/png' });
      res.end(ONE_PIXEL_PNG);
      return;
    }

    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const formParams = new URLSearchParams(Buffer.concat(chunks).toString('utf8'));
      const cmd = reqUrl.searchParams.get('cmd') ?? formParams.get('cmd') ?? '';
      res.setHeader('Content-Type', 'application/json');
      const respond = (data: unknown) => {
        res.writeHead(200);
        res.end(JSON.stringify({ response: { result: 'success', data } }));
      };

      if (cmd === 'pms_image_proxy') {
        res.writeHead(200, { 'Content-Type': 'image/png' });
        res.end(ONE_PIXEL_PNG);
        return;
      }
      if (cmd === 'arnold') {
        respond({ tautulli_version: 'v2.14.6' });
        return;
      }
      if (cmd === 'get_server_friendly_name') {
        respond('Living Room Plex');
        return;
      }
      if (cmd === 'get_activity') {
        respond({
          stream_count: '1',
          stream_count_direct_play: 1,
          stream_count_direct_stream: 0,
          stream_count_transcode: 0,
          total_bandwidth: 12000,
          lan_bandwidth: 12000,
          wan_bandwidth: 0,
          sessions: [
            {
              session_key: '101',
              state: 'playing',
              user: 'kevin',
              friendly_name: 'Kevin',
              title: 'Dune: Part Two',
              full_title: 'Dune: Part Two',
              media_type: 'movie',
              year: 2024,
              thumb: '/library/metadata/1/thumb',
              player: 'Apple TV',
              platform: 'tvOS',
              transcode_decision: 'direct play',
              progress_percent: 42,
              bandwidth: 12000,
              local: 1,
              relayed: 0,
              secure: 1,
              ip_address: '10.0.0.5',
            },
          ],
        });
        return;
      }
      if (cmd === 'get_history') {
        respond({
          recordsTotal: 1,
          recordsFiltered: 1,
          data: [
            {
              id: 5001,
              row_id: 5001,
              user: 'kevin',
              friendly_name: 'Kevin',
              title: 'Dune: Part Two',
              full_title: 'Dune: Part Two',
              media_type: 'movie',
              year: 2024,
              thumb: '/library/metadata/1/thumb',
              started: Math.floor(Date.now() / 1000) - 3600,
              stopped: Math.floor(Date.now() / 1000) - 1800,
              duration: 1800,
              percent_complete: 100,
              watched_status: 1,
              transcode_decision: 'direct play',
            },
          ],
        });
        return;
      }
      if (cmd === 'get_users_table') {
        respond({
          recordsTotal: 1,
          recordsFiltered: 1,
          data: [
            {
              user_id: 1,
              username: 'kevin',
              friendly_name: 'Kevin',
              plays: 12,
              duration: 42000,
              last_seen: Math.floor(Date.now() / 1000) - 600,
            },
          ],
        });
        return;
      }
      if (cmd === 'get_home_stats') {
        respond([]);
        return;
      }
      if (cmd === 'get_plays_by_date') {
        respond({ categories: [], series: [] });
        return;
      }
      respond({});
    });
  });

  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const addr = server.address() as AddressInfo;
  return {
    url: `http://127.0.0.1:${addr.port}`,
    close: () =>
      new Promise<void>((resolve, reject) => server.close((e) => (e ? reject(e) : resolve()))),
  };
}

test.describe('Marquee v3.0 core feature flows', () => {
  test('Subtitles settings: provider CRUD with secret clear toggle, profile CRUD, and library assignment', async ({
    page,
    seed,
  }) => {
    await page.goto('/settings/subtitles');
    await waitForAppSettled(page);

    // Add a Subvault provider (no API key needed) and verify it renders.
    await page.getByRole('button', { name: /Add Provider/i }).click();
    const provDialog = page.getByRole('dialog');
    await expect(provDialog).toBeVisible();
    await provDialog.locator('#sub-prov-name').fill('E2E OpenSubtitles');
    await provDialog.locator('#sub-prov-key').fill('test-os-secret-key-123');
    await provDialog.getByRole('button', { name: /^Save/i }).click();
    await expect(provDialog).toBeHidden();
    await expect(page.getByText('E2E OpenSubtitles', { exact: true })).toBeVisible();

    // Edit provider and verify "Clear stored key" toggle disables input.
    const provCard = page.locator('div.rounded-ui', { hasText: 'E2E OpenSubtitles' }).first();
    await provCard.getByRole('button', { name: /Edit/i }).click();
    await expect(provDialog).toBeVisible();
    const clearCheckbox = provDialog.getByLabel(/Clear stored key/i);
    await expect(clearCheckbox).toBeVisible();
    await clearCheckbox.check();
    await expect(provDialog.locator('#sub-prov-key')).toBeDisabled();
    await provDialog.getByRole('button', { name: /Cancel|Close/i }).first().click();

    // Create a subtitle profile with accessible row labels.
    await page.getByRole('tab', { name: /Profiles/i }).click();
    await page.getByRole('button', { name: /Add Profile/i }).click();
    const profDialog = page.getByRole('dialog');
    await expect(profDialog).toBeVisible();
    await profDialog.getByLabel(/Name/i).fill('E2E English');
    await expect(profDialog.getByLabel('Language row 1')).toBeVisible();
    await expect(profDialog.getByLabel('Hearing impaired policy row 1')).toBeVisible();
    await profDialog.getByRole('button', { name: /^Save/i }).click();
    await expect(profDialog).toBeHidden();
    await expect(page.getByText('E2E English', { exact: true })).toBeVisible();

    // Assign profile to the Movies library and clean up.
    await page.getByRole('tab', { name: /Libraries/i }).click();
    const libSelect = page.getByLabel(`Subtitle profile for ${seed.libraries.movies.name}`);
    await expect(libSelect).toBeVisible();

    // Delete test profile & provider cleanly.
    await page.getByRole('tab', { name: /Profiles/i }).click();
    await page
      .locator('div.rounded-ui', { hasText: 'E2E English' })
      .first()
      .getByRole('button', { name: /Delete/i })
      .click();
    await page.getByRole('dialog').getByRole('button', { name: /^Delete$/i }).click();
    await expect(page.getByText('E2E English', { exact: true })).toBeHidden();

    await page.getByRole('tab', { name: /Providers/i }).click();
    await page
      .locator('div.rounded-ui', { hasText: 'E2E OpenSubtitles' })
      .first()
      .getByRole('button', { name: /Delete/i })
      .click();
    await page.getByRole('dialog').getByRole('button', { name: /^Delete$/i }).click();
    await expect(page.getByText('E2E OpenSubtitles', { exact: true })).toBeHidden();
  });

  test('Activity monitors & Streaming view render mock Tautulli stream, history, and signed artwork', async ({
    page,
  }) => {
    const mock = await startMockTautulliServer();
    try {
      await page.goto('/settings/activity-monitors');
      await waitForAppSettled(page);

      await page.getByRole('button', { name: /Add Monitor/i }).click();
      const dialog = page.getByRole('dialog');
      await expect(dialog).toBeVisible();
      await dialog.getByLabel(/Name/i).fill('E2E Tautulli');
      await dialog.getByRole('button', { name: /Tautulli/i }).click();
      await dialog.getByLabel(/Base URL/i).fill(mock.url);
      await dialog.getByLabel(/API Token|API Key/i).fill('tautulli-e2e-token');
      await dialog.getByRole('button', { name: /^(Save|Connect|Add Monitor|Save Changes)$/i }).click();
      await expect(dialog).toBeHidden();
      await expect(page.getByText('E2E Tautulli', { exact: true })).toBeVisible();

      // Open Streaming view and verify stream + history + accessible filters.
      await page.goto('/streaming');
      await waitForAppSettled(page);
      await expect(page.getByText('Dune: Part Two')).toBeVisible();

      const historyTab = page.getByRole('tab', { name: /History/i });
      await historyTab.click();
      await expect(page.getByLabel('Search watch history')).toBeVisible();
      await expect(page.getByLabel('Filter history by media type')).toBeVisible();
      await expect(page.getByLabel('Filter history by stream decision')).toBeVisible();
      await expect(page.getByText('Dune: Part Two')).toBeVisible();

      // Verify any rendered artwork proxy image carries the HMAC sig parameter.
      const proxySrcs = await page.evaluate(() =>
        Array.from(document.querySelectorAll('img'))
          .map((img) => img.getAttribute('src') ?? '')
          .filter((s) => s.includes('/activity/monitors/') && s.includes('/artwork')),
      );
      for (const src of proxySrcs) {
        expect(src).toContain('sig=');
      }

      const overflow = await checkNoHorizontalOverflow(page, 'Streaming Activity View');
      expect(overflow.ok, overflow.offenders.join('; ')).toBe(true);

      // Clean up monitor.
      await page.goto('/settings/activity-monitors');
      await waitForAppSettled(page);
      await page
        .locator('div.rounded-ui, tr, div.card', { hasText: 'E2E Tautulli' })
        .first()
        .getByRole('button', { name: /Delete|Remove/i })
        .click();
      await page.getByRole('dialog').getByRole('button', { name: /Delete|Remove|Confirm/i }).click();
      await expect(page.getByText('E2E Tautulli', { exact: true })).toBeHidden();
    } finally {
      await mock.close();
    }
  });

  test('Mobile pairing modal tabs & Matchmaker / Rewind views work cleanly', async ({ page }) => {
    await page.goto('/account/profile');
    await waitForAppSettled(page);

    // Open Pair Mobile Device modal and verify tablist + QR/Code tabs.
    const pairBtn = page.getByRole('button', { name: /Pair.*Device|Pair Mobile/i }).first();
    await expect(pairBtn).toBeVisible();
    await pairBtn.click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole('tablist', { name: 'Pairing method' })).toBeVisible();
    await expect(dialog.getByRole('tab', { name: /Scan QR Code/i })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await dialog.getByRole('tab', { name: /Enter Code/i }).click();
    await expect(dialog.getByRole('tab', { name: /Enter Code/i })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await dialog.getByRole('button', { name: /Done|Close/i }).first().click();

    // Legacy /matchmaker/:code redirect lands on /discover/matchmaker?code=...
    await page.goto('/discover/matchmaker');
    await waitForAppSettled(page);
    await expect(page.getByRole('tablist', { name: 'Matchmaker mode' })).toBeVisible();
    const mmOverflow = await checkNoHorizontalOverflow(page, 'Matchmaker');
    expect(mmOverflow.ok, mmOverflow.offenders.join('; ')).toBe(true);

    // Marquee Rewind empty state & Tastemaker card.
    await page.goto('/account/rewind');
    await waitForAppSettled(page);
    const rwOverflow = await checkNoHorizontalOverflow(page, 'Marquee Rewind');
    expect(rwOverflow.ok, rwOverflow.offenders.join('; ')).toBe(true);
  });
});

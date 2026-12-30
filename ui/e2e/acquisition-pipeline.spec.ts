/**
 * Full-stack Acquisition Pipeline E2E test:
 * Mock Torznab Indexer + Mock qBittorrent Client + HMAC-signed Webhook Notification Receiver
 * + Interactive Release Picker -> Grab -> Live /queue -> Real Disk Manual Import -> Available Media + Outbox Webhooks.
 */
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { expect, test, waitForAppSettled } from './fixtures';
import {
  startMockQbitServer,
  startMockTorznabIndexer,
  startMockWebhookReceiver,
} from './mock-pipeline-servers';

test.describe('Full acquisition pipeline (Indexer -> Grab -> Queue -> Import -> Webhook)', () => {
  test('searches mock Torznab, grabs to mock qBittorrent, verifies live queue, fires HMAC webhooks, and imports file to Available', async ({
    page,
    baseURL,
    seed,
  }) => {
    test.setTimeout(90_000);
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: baseURL! };

    const downloadDir = fs.mkdtempSync(path.join(os.tmpdir(), 'marquee-e2e-dl-'));
    const releaseTitle = 'Blade.Runner.2049.2017.1080p.BluRay.x264-E2EGRP';
    const releaseFileName = `${releaseTitle}.mkv`;
    const downloadFilePath = path.join(downloadDir, releaseFileName);
    // Generate a real playable 1-second H.264 Matroska clip so Marquee's real ffprobe gate passes!
    execFileSync(
      'ffmpeg',
      [
        '-y',
        '-f',
        'lavfi',
        '-i',
        'color=c=black:s=320x240:d=1',
        '-c:v',
        'libx264',
        '-pix_fmt',
        'yuv420p',
        '-t',
        '1',
        downloadFilePath,
      ],
      { stdio: 'ignore' },
    );
    const fileSize = fs.statSync(downloadFilePath).size;

    const infoHash = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';

    const torznab = await startMockTorznabIndexer([
      {
        title: releaseTitle,
        infoHash,
        sizeBytes: 10 * 1024 * 1024 * 1024, // 10 GB realistic movie size for quality scorer
        seeders: 42,
        peers: 55,
      },
    ]);
    const qbit = await startMockQbitServer({
      username: 'qbitadmin',
      password: 'QbitPassword!2026',
      savePath: downloadDir,
      defaultFileName: releaseFileName,
      defaultFileSize: fileSize,
    });
    const webhook = await startMockWebhookReceiver('e2e-hmac-secret-2026');

    let clientId: string | null = null;
    let indexerId: string | null = null;
    let channelId: string | null = null;

    try {
      // 1. Register and test mock qBittorrent download client
      const clientRes = await page.request.post(`${baseURL}/api/v1/downloads/clients`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Mock qBittorrent',
          client_type: 'qbittorrent',
          base_url: qbit.baseUrl,
          username: 'qbitadmin',
          secret: 'QbitPassword!2026',
          category_movies: 'movies',
          enabled: true,
          priority: 1,
        },
      });
      expect(clientRes.ok(), `create qbit failed: ${await clientRes.text()}`).toBeTruthy();
      clientId = ((await clientRes.json()) as { id: string }).id;

      const testClientRes = await page.request.post(
        `${baseURL}/api/v1/downloads/clients/${clientId}/test`,
        { headers: csrfHeaders },
      );
      expect(testClientRes.ok(), `test qbit failed: ${await testClientRes.text()}`).toBeTruthy();

      // 2. Register and test mock Torznab indexer
      const idxRes = await page.request.post(`${baseURL}/api/v1/indexers`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Mock Torznab',
          protocol: 'torznab',
          base_url: torznab.baseUrl,
          api_path: '/api',
          api_key: torznab.apiKey,
          categories: [2000, 2040],
          enabled: true,
          enable_rss: false,
          enable_automatic_search: true,
          enable_interactive_search: true,
          priority: 1,
        },
      });
      expect(idxRes.ok(), `create indexer failed: ${await idxRes.text()}`).toBeTruthy();
      indexerId = ((await idxRes.json()) as { id: string }).id;

      const testIdxRes = await page.request.post(
        `${baseURL}/api/v1/indexers/${indexerId}/test`,
        { headers: csrfHeaders },
      );
      expect(testIdxRes.ok(), `test indexer failed: ${await testIdxRes.text()}`).toBeTruthy();

      // 3. Register and test HMAC-signed Webhook notification channel
      const chRes = await page.request.post(`${baseURL}/api/v1/notifications`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E HMAC Webhook',
          channel_type: 'webhook',
          enabled: true,
          config: { url: webhook.url },
          secrets: { signing_secret: webhook.signingSecret },
          on_grab: true,
          on_import: true,
        },
      });
      expect(chRes.ok(), `create webhook channel failed: ${await chRes.text()}`).toBeTruthy();
      channelId = ((await chRes.json()) as { id: string }).id;

      const testChRes = await page.request.post(
        `${baseURL}/api/v1/notifications/${channelId}/test`,
        { headers: csrfHeaders },
      );
      expect(testChRes.ok(), `test webhook failed: ${await testChRes.text()}`).toBeTruthy();
      await expect
        .poll(() => webhook.received.some((w) => w.signatureValid), { timeout: 5_000 })
        .toBe(true);

      // 4. Open Blade Runner 2049 detail page -> Interactive Search -> Grab release from mock Torznab!
      await page.goto(`/media/${seed.media.movie1.mediaItemId}`);
      await waitForAppSettled(page);

      await page.getByRole('button', { name: /^Interactive$/i }).first().click();
      const pickerDialog = page.getByRole('dialog');
      await expect(pickerDialog).toBeVisible();
      await expect(pickerDialog.getByText(releaseTitle).first()).toBeVisible({ timeout: 15_000 });

      const grabPromise = page.waitForResponse(
        (res) => res.url().includes('/api/v1/downloads/grab') && res.request().method() === 'POST',
      );
      await pickerDialog.getByRole('button', { name: /^Grab$/i }).first().click();
      const grabRes = await grabPromise;
      expect(grabRes.ok(), `grab failed (${grabRes.status()}): ${await grabRes.text()}`).toBeTruthy();
      expect(qbit.stats.addCalls).toBe(1);

      // Close modal if still visible
      if (await pickerDialog.isVisible().catch(() => false)) {
        await page.keyboard.press('Escape');
      }

      // 5. Verify live download appears on /queue from mock qBittorrent
      await page.goto('/queue');
      await waitForAppSettled(page);
      await expect(page.getByText(releaseTitle).first()).toBeVisible({ timeout: 10_000 });

      // 6. Verify transactional outbox fired HMAC-signed `grab` webhook!
      await expect
        .poll(
          () =>
            webhook.received.some(
              (w) => /grab/i.test(w.event) && w.signatureValid,
            ),
          { timeout: 15_000, intervals: [300, 500, 1000] },
        )
        .toBe(true);

      // 7. Flip torrent to completed in mock qBit and execute real Manual Import from /downloads into Movies library
      qbit.setTorrentState(infoHash, { state: 'uploading', progress: 1.0 });

      const importRes = await page.request.post(`${baseURL}/api/v1/media-management/import`, {
        headers: csrfHeaders,
        data: {
          source_path: downloadFilePath,
          version_target_id: seed.media.movie1.targetId,
          mode: 'copy',
          source_title: releaseTitle,
          download_client_name: 'E2E Mock qBittorrent',
          indexer_name: 'E2E Mock Torznab',
          protocol: 'torrent',
        },
      });
      expect(importRes.ok(), `manual import failed (${importRes.status()}): ${await importRes.text()}`).toBeTruthy();

      // Verify Blade Runner 2049 now shows 1 file (Available or Upgrade Wanted) in the UI!
      await page.goto(`/media/${seed.media.movie1.mediaItemId}`);
      await waitForAppSettled(page);
      await expect(page.getByText('1 file', { exact: false }).first()).toBeVisible({ timeout: 10_000 });
      await expect(page.getByText(/OWNED FILES/i).first()).toBeVisible();
    } finally {
      // Remove the tracked queue item first so download client deletion succeeds cleanly
      if (clientId) {
        await page.request.delete(
          `${baseURL}/api/v1/downloads/queue/${encodeURIComponent(clientId)}/${encodeURIComponent(infoHash)}`,
          { headers: csrfHeaders },
        );
      }
      // Clean up imported movie file and rescan library back to clean seeded state
      const movieDir = path.join(seed.libraries.movies.rootPath, 'Blade Runner 2049 (2017)');
      if (fs.existsSync(movieDir)) {
        for (const f of fs.readdirSync(movieDir)) {
          fs.rmSync(path.join(movieDir, f), { recursive: true, force: true });
        }
      }
      const rescan = await page.request.post(
        `${baseURL}/api/v1/libraries/${seed.libraries.movies.id}/scan`,
        { headers: csrfHeaders },
      );
      if (rescan.ok()) {
        const { job_id: cleanupJob } = (await rescan.json()) as { job_id: string };
        await expect
          .poll(
            async () => {
              const r = await page.request.get(`${baseURL}/api/v1/jobs/${cleanupJob}`);
              if (!r.ok()) return 'unknown';
              return ((await r.json()) as { state: string }).state;
            },
            { timeout: 15_000, intervals: [300, 500] },
          )
          .toBe('succeeded');
      }

      if (channelId) {
        await page.request.delete(`${baseURL}/api/v1/notifications/${channelId}`, { headers: csrfHeaders });
      }
      if (indexerId) {
        await page.request.delete(`${baseURL}/api/v1/indexers/${indexerId}`, { headers: csrfHeaders });
      }
      if (clientId) {
        await page.request.delete(`${baseURL}/api/v1/downloads/clients/${clientId}`, { headers: csrfHeaders });
      }
      fs.rmSync(downloadDir, { recursive: true, force: true });
      await webhook.close();
      await qbit.close();
      await torznab.close();
    }
  });
});

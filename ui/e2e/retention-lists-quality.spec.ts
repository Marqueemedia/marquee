/**
 * Full-stack Playwright E2E coverage for core automation engines (#6, #7, #8):
 * - #6: Retention Lifecycle (rule creation, dry-run Preview + watchlist safety gate,
 *       evaluation into Leaving Soon grace window, Dashboard Leaving Soon shelf & Keep auto-rescue)
 * - #7: Import Lists (local Custom JSON + Custom RSS servers, test/create/sync jobs,
 *       multi-user shared list visibility + personal user lists)
 * - #8: Quality Profiles (Simple profile -> Clone to Advanced -> Live Release Simulator scoring),
 *       Delay Profiles & Multi-Library Routing Rules + Routing Simulator
 */
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import type { APIRequestContext, Page } from '@playwright/test';
import { expect, test, waitForAppSettled } from './fixtures';

async function waitForJobSucceeded(
  request: APIRequestContext,
  baseURL: string,
  jobId: string,
): Promise<void> {
  await expect
    .poll(
      async () => {
        const res = await request.get(`${baseURL}/api/v1/jobs/${jobId}`);
        if (!res.ok()) return 'unknown';
        const data = (await res.json()) as { state: string; last_error?: string | null };
        if (data.state === 'failed') {
          throw new Error(`Job ${jobId} failed: ${data.last_error ?? 'unknown error'}`);
        }
        return data.state;
      },
      { timeout: 25_000, intervals: [250, 500, 1_000] },
    )
    .toBe('succeeded');
}

async function dismissWhatsNew(page: Page): Promise<void> {
  const dlg = page.getByRole('dialog', { name: /What's New/i });
  if (await dlg.isVisible({ timeout: 2_000 }).catch(() => false)) {
    await dlg.getByRole('button', { name: /Close|Got it|Dismiss/i }).first().click();
    await expect(dlg).toBeHidden();
  }
}

function generateSampleMkv(outPath: string, width = 1280, height = 720): void {
  fs.mkdirSync(path.dirname(outPath), { recursive: true });
  execFileSync(
    'ffmpeg',
    [
      '-y',
      '-f',
      'lavfi',
      '-i',
      `testsrc=duration=1:size=${width}x${height}:rate=24`,
      '-f',
      'lavfi',
      '-i',
      'sine=frequency=440:duration=1',
      '-c:v',
      'libx264',
      '-pix_fmt',
      'yuv420p',
      '-c:a',
      'aac',
      '-shortest',
      outPath,
    ],
    { stdio: 'ignore' },
  );
}

async function startMockListFeedsServer(): Promise<{
  baseUrl: string;
  close: () => Promise<void>;
}> {
  const server = http.createServer((req, res) => {
    const url = req.url ?? '/';
    if (url.startsWith('/custom.json')) {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify([
          { title: 'The Matrix', year: 1999, tmdb_id: 603, imdb_id: 'tt0133093' },
          { title: 'Interstellar', year: 2014, tmdb_id: 157336, imdb_id: 'tt0816692' },
        ]),
      );
      return;
    }
    if (url.startsWith('/custom.rss')) {
      res.writeHead(200, { 'Content-Type': 'application/rss+xml; charset=utf-8' });
      res.end(`<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>Marquee E2E RSS List</title>
    <link>http://127.0.0.1/custom.rss</link>
    <description>Synthetic RSS import list for E2E</description>
    <item>
      <title>Inception (2010)</title>
      <link>https://www.imdb.com/title/tt1375666/</link>
      <guid>tt1375666</guid>
      <description>IMDb tt1375666</description>
    </item>
    <item>
      <title>Blade Runner 2049 (2017)</title>
      <link>https://www.imdb.com/title/tt1856101/</link>
      <guid>tt1856101</guid>
      <description>IMDb tt1856101</description>
    </item>
  </channel>
</rss>`);
      return;
    }
    res.writeHead(404);
    res.end('Not Found');
  });

  const port = await new Promise<number>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      if (!addr || typeof addr === 'string') {
        reject(new Error('Failed to bind mock list server'));
        return;
      }
      resolve(addr.port);
    });
  });

  return {
    baseUrl: `http://127.0.0.1:${port}`,
    close: () => new Promise<void>((resolve) => server.close(() => resolve())),
  };
}

test.describe.serial('Retention Lifecycle, Import Lists & Quality/Routing/Delay E2E (#6, #7, #8)', () => {
  test('#6 Retention Lifecycle: rule creation, watchlist safety gate, Leaving Soon shelf & Keep rescue', async ({
    page,
    request,
    baseURL,
    seed,
  }) => {
    const origin = baseURL!;
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: origin };
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'marquee-retention-e2e-'));
    const libRoot = path.join(tmpDir, 'movies');
    const importSrc = path.join(tmpDir, 'staging', 'Retention.Target.2020.1080p.WEB-DL.mkv');

    let libraryId: string | null = null;
    let ruleId: number | null = null;
    let mediaItemId: string | null = null;

    try {
      fs.mkdirSync(libRoot, { recursive: true });
      generateSampleMkv(importSrc, 1280, 720);

      // 1. Create an isolated Movie library + root folder so retention only touches our test movie
      const createLib = await request.post(`${origin}/api/v1/libraries`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Retention Sandbox',
          media_type: 'movie',
          default_quality_profile_id: seed.profiles.movieId,
          root_folders: [libRoot],
        },
      });
      expect(createLib.ok(), `create library failed: ${await createLib.text()}`).toBeTruthy();
      const lib = (await createLib.json()) as {
        id: string;
        root_folders: Array<{ id: string; path: string }>;
      };
      libraryId = lib.id;
      const rootFolderId = lib.root_folders[0].id;

      // 2. Add a movie to the catalog, attach a target in our sandbox library, and import the real `.mkv`
      const addMedia = await request.post(`${origin}/api/v1/media/movies`, {
        headers: csrfHeaders,
        data: {
          title: 'Retention Sandbox Film',
          year: 2020,
          external_ids: [{ provider: 'tmdb_movie', external_id: '9912020' }],
        },
      });
      expect(addMedia.ok(), `add movie failed: ${await addMedia.text()}`).toBeTruthy();
      const created = (await addMedia.json()) as { id: string };
      mediaItemId = created.id;

      const targetFolder = path.join(libRoot, 'Retention Sandbox Film (2020)');
      fs.mkdirSync(targetFolder, { recursive: true });
      const addTarget = await request.post(`${origin}/api/v1/media/${mediaItemId}/targets`, {
        headers: csrfHeaders,
        data: {
          library_id: libraryId,
          root_folder_id: rootFolderId,
          folder_path: targetFolder,
          quality_profile_id: seed.profiles.movieId,
          monitored: true,
        },
      });
      expect(addTarget.ok(), `add target failed: ${await addTarget.text()}`).toBeTruthy();
      const targetId = ((await addTarget.json()) as { summary: { id: string } }).summary.id;

      const importRes = await request.post(`${origin}/api/v1/media-management/import`, {
        headers: csrfHeaders,
        data: {
          source_path: importSrc,
          version_target_id: targetId,
          mode: 'copy',
        },
      });
      expect(importRes.ok(), `import failed: ${await importRes.text()}`).toBeTruthy();

      // 3. Create a live `prune_target` Retention Rule scoped strictly to our sandbox library
      const createRule = await request.post(`${origin}/api/v1/retention/rules`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Sandbox Prune Rule',
          enabled: true,
          dry_run: false,
          priority: 10,
          rule: {
            trigger_mode: 'scheduled',
            action_kind: 'prune_target',
            action_config: {},
            grace_days: 7,
            add_import_exclusion: false,
            keep_unmonitored_target: true,
            respect_active_seeding: false,
            scope: {
              library_ids: [libraryId],
              media_types: ['movie'],
            },
            conditions: {
              min_imported_days: 0,
              exclude_on_watchlist: true,
              unwatched_only: false,
            },
          },
        },
      });
      expect(createRule.ok(), `create retention rule failed: ${await createRule.text()}`).toBeTruthy();
      const rule = (await createRule.json()) as { id: number; name: string };
      ruleId = rule.id;

      // 4. Open Settings -> Retention UI and verify our rule + presets render cleanly
      await page.goto('/settings/retention');
      await waitForAppSettled(page);
      await dismissWhatsNew(page);
      await expect(page.getByText('E2E Sandbox Prune Rule')).toBeVisible();

      // 5. Dry-run preview BEFORE watchlisting -> our movie is eligible
      const previewBefore = await request.get(`${origin}/api/v1/retention/rules/${ruleId}/preview`);
      expect(previewBefore.ok(), `preview failed: ${await previewBefore.text()}`).toBeTruthy();
      const previewData = (await previewBefore.json()) as {
        candidates: Array<{ media_item_id: string; version_target_id: string }>;
      };
      expect(
        previewData.candidates.some((c) => c.version_target_id === targetId),
        `Expected target ${targetId} in retention preview: ${JSON.stringify(previewData)}`,
      ).toBe(true);

      // 6. Add the movie to the admin's Watchlist -> verify `exclude_on_watchlist` safety gate protects it!
      const addWl = await request.post(`${origin}/api/v1/watchlist`, {
        headers: csrfHeaders,
        data: {
          media_type: 'movie',
          tmdb_id: 9912020,
          title: 'Retention Sandbox Film',
          year: 2020,
        },
      });
      expect(addWl.ok(), `add watchlist failed: ${await addWl.text()}`).toBeTruthy();

      const previewProtected = await request.get(`${origin}/api/v1/retention/rules/${ruleId}/preview`);
      expect(previewProtected.ok()).toBeTruthy();
      const protectedData = (await previewProtected.json()) as {
        candidates: Array<{ version_target_id: string }>;
      };
      expect(
        protectedData.candidates.some((c) => c.version_target_id === targetId),
        `Watchlisted movie should be protected from retention preview`,
      ).toBe(false);

      // 7. Remove from Watchlist -> trigger real `retention_evaluate` job -> item enters Leaving Soon
      const delWl = await request.delete(`${origin}/api/v1/watchlist/movie/9912020`, {
        headers: csrfHeaders,
      });
      expect(delWl.ok(), `remove watchlist failed: ${await delWl.text()}`).toBeTruthy();

      const evalRes = await request.post(`${origin}/api/v1/retention/evaluate`, {
        headers: csrfHeaders,
      });
      expect(evalRes.ok(), `evaluate failed: ${await evalRes.text()}`).toBeTruthy();
      const { job_id: evalJobId } = (await evalRes.json()) as { job_id: string };
      await waitForJobSucceeded(request, origin, evalJobId);

      const leavingRes = await request.get(`${origin}/api/v1/retention/leaving-soon`);
      expect(leavingRes.ok()).toBeTruthy();
      const leavingItems = (await leavingRes.json()) as Array<{
        id: number;
        title: string;
        version_target_id: string;
      }>;
      const entry = leavingItems.find((item) => item.version_target_id === targetId);
      expect(entry, `Expected target ${targetId} in Leaving Soon: ${JSON.stringify(leavingItems)}`).toBeTruthy();

      // 8. Visit Dashboard -> verify Leaving Soon shelf shows the item, then rescue it with Keep!
      await page.goto('/');
      await waitForAppSettled(page);
      await dismissWhatsNew(page);
      await expect(page.getByText('Retention Sandbox Film').first()).toBeVisible({ timeout: 10_000 });

      const keepRes = await request.post(`${origin}/api/v1/retention/leaving-soon/${entry!.id}/keep`, {
        headers: csrfHeaders,
      });
      expect(keepRes.ok(), `keep rescue failed: ${await keepRes.text()}`).toBeTruthy();

      const leavingAfter = (await (await request.get(`${origin}/api/v1/retention/leaving-soon`)).json()) as Array<{
        id: number;
        version_target_id: string;
      }>;
      expect(leavingAfter.some((i) => i.version_target_id === targetId)).toBe(false);
    } finally {
      if (ruleId != null) {
        await request.delete(`${origin}/api/v1/retention/rules/${ruleId}`, { headers: csrfHeaders }).catch(() => {});
      }
      if (mediaItemId) {
        await request
          .delete(`${origin}/api/v1/media/${mediaItemId}?delete_files=true`, { headers: csrfHeaders })
          .catch(() => {});
      }
      if (libraryId) {
        await request.delete(`${origin}/api/v1/libraries/${libraryId}`, { headers: csrfHeaders }).catch(() => {});
      }
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  test('#7 Import Lists: Custom JSON + Custom RSS test/create/sync, personal-list SSRF guard & shared visibility', async ({
    page,
    request,
    baseURL,
    allowClientErrorPatterns,
  }) => {
    allowClientErrorPatterns.push(/\/api\/v1\/account\/lists$/);
    const origin = baseURL!;
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: origin };
    const feedSrv = await startMockListFeedsServer();

    let serverJsonListId: string | null = null;
    let serverRssListId: string | null = null;

    try {
      // 1. Test Custom JSON & Custom RSS feeds via /api/v1/import-lists/test
      const testJson = await request.post(`${origin}/api/v1/import-lists/test`, {
        headers: csrfHeaders,
        data: {
          provider: 'custom_json',
          config: { url: `${feedSrv.baseUrl}/custom.json`, default_media_type: 'movie', limit: 50 },
        },
      });
      expect(testJson.ok(), `Custom JSON test failed: ${await testJson.text()}`).toBeTruthy();
      expect(((await testJson.json()) as { ok: boolean }).ok).toBe(true);

      const testRss = await request.post(`${origin}/api/v1/import-lists/test`, {
        headers: csrfHeaders,
        data: {
          provider: 'custom_rss',
          config: { url: `${feedSrv.baseUrl}/custom.rss`, default_media_type: 'movie', limit: 50 },
        },
      });
      expect(testRss.ok(), `Custom RSS test failed: ${await testRss.text()}`).toBeTruthy();
      expect(((await testRss.json()) as { ok: boolean }).ok).toBe(true);

      // 2. Create & sync shared server Custom JSON and Custom RSS Import Lists (`browse_only`)
      const createServerJson = await request.post(`${origin}/api/v1/import-lists`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Custom JSON Picks',
          provider: 'custom_json',
          action: 'browse_only',
          media_filter: 'movie',
          enabled: true,
          shared_with_users: true,
          show_on_discover: true,
          config: { url: `${feedSrv.baseUrl}/custom.json`, default_media_type: 'movie', limit: 50 },
        },
      });
      expect(createServerJson.ok(), `create JSON list failed: ${await createServerJson.text()}`).toBeTruthy();
      serverJsonListId = ((await createServerJson.json()) as { id: string }).id;

      const createServerRss = await request.post(`${origin}/api/v1/import-lists`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Custom RSS Feed',
          provider: 'custom_rss',
          action: 'browse_only',
          media_filter: 'movie',
          enabled: true,
          shared_with_users: true,
          show_on_discover: true,
          config: { url: `${feedSrv.baseUrl}/custom.rss`, default_media_type: 'movie', limit: 50 },
        },
      });
      expect(createServerRss.ok(), `create RSS list failed: ${await createServerRss.text()}`).toBeTruthy();
      serverRssListId = ((await createServerRss.json()) as { id: string }).id;

      for (const id of [serverJsonListId, serverRssListId]) {
        const syncRes = await request.post(`${origin}/api/v1/import-lists/${id}/sync`, {
          headers: csrfHeaders,
        });
        expect(syncRes.ok(), `sync list ${id} failed: ${await syncRes.text()}`).toBeTruthy();
        await waitForJobSucceeded(request, origin, ((await syncRes.json()) as { job_id: string }).job_id);
      }

      // Verify Settings -> Import Lists UI shows both synced lists cleanly
      await page.goto('/settings/import-lists');
      await waitForAppSettled(page);
      await dismissWhatsNew(page);
      await expect(page.getByText('E2E Custom JSON Picks')).toBeVisible();
      await expect(page.getByText('E2E Custom RSS Feed')).toBeVisible();

      // 3. Verify security policy: personal user account lists reject arbitrary custom_rss/custom_json URLs (400)
      const blockedPersonal = await request.post(`${origin}/api/v1/account/lists`, {
        headers: csrfHeaders,
        data: {
          name: 'Blocked Personal RSS',
          provider: 'custom_rss',
          action: 'browse_only',
          media_filter: 'movie',
          enabled: true,
          config: { url: `${feedSrv.baseUrl}/custom.rss`, default_media_type: 'movie', limit: 50 },
        },
      });
      expect(blockedPersonal.status()).toBe(400);

      // 4. Toggle shared server list visibility under `/api/v1/account/lists/shared/{id}/visibility` & verify `/account/profile`
      const hideShared = await request.put(`${origin}/api/v1/account/lists/shared/${serverJsonListId}/visibility`, {
        headers: csrfHeaders,
        data: { hidden: true },
      });
      expect(hideShared.ok(), `toggle shared visibility failed: ${await hideShared.text()}`).toBeTruthy();

      await page.goto('/account/profile');
      await waitForAppSettled(page);
      await dismissWhatsNew(page);
      await expect(page.getByText('E2E Custom JSON Picks')).toBeVisible();
    } finally {
      if (serverRssListId) {
        await request.delete(`${origin}/api/v1/import-lists/${serverRssListId}`, { headers: csrfHeaders }).catch(() => {});
      }
      if (serverJsonListId) {
        await request.delete(`${origin}/api/v1/import-lists/${serverJsonListId}`, { headers: csrfHeaders }).catch(() => {});
      }
      await feedSrv.close();
    }
  });

  test('#8 Quality Profiles (Simple -> Clone to Advanced -> Live Simulator), Delay Profiles & Routing Simulator', async ({
    page,
    request,
    baseURL,
    seed,
  }) => {
    const origin = baseURL!;
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: origin };

    let simpleProfileId: string | null = null;
    let advancedProfileId: string | null = null;
    let delayProfileId: string | null = null;
    let routingRuleId: string | null = null;

    try {
      // 1. Fetch simple catalog and create a Simple Quality Profile
      const catalogRes = await request.get(`${origin}/api/v1/quality/simple-catalog`);
      expect(catalogRes.ok()).toBeTruthy();
      const catalog = (await catalogRes.json()) as {
        movie_presets: Array<{ id: string; start_stage: string; target_stage: string }>;
      };
      const movieStarter = catalog.movie_presets[0];
      expect(movieStarter, 'Expected at least one simple movie preset').toBeTruthy();

      const createSimple = await request.post(`${origin}/api/v1/quality/profiles`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Simple Movie Profile',
          media_type: 'movie',
          mode: 'simple',
          cutoff_quality: 'Bluray-1080p',
          upgrade_allowed: true,
          qualities: [
            { name: 'Bluray-1080p', allowed: true },
            { name: 'WEBDL-1080p', allowed: true },
          ],
          simple_config: {
            archetype: 'movie',
            start_stage: movieStarter.start_stage,
            target_stage: movieStarter.target_stage,
          },
        },
      });
      expect(createSimple.ok(), `create simple profile failed: ${await createSimple.text()}`).toBeTruthy();
      const simpleProfile = (await createSimple.json()) as {
        id: string;
        name: string;
        mode: string;
        qualities: unknown[];
      };
      simpleProfileId = simpleProfile.id;
      expect(simpleProfile.mode).toBe('simple');

      // 2. Clone Simple -> Advanced via `/clone-advanced` and verify preserved structure
      const cloneRes = await request.post(
        `${origin}/api/v1/quality/profiles/${simpleProfileId}/clone-advanced`,
        {
          headers: csrfHeaders,
          data: { name: 'E2E Cloned Advanced Profile' },
        },
      );
      expect(cloneRes.ok(), `clone-advanced failed: ${await cloneRes.text()}`).toBeTruthy();
      const advancedProfile = (await cloneRes.json()) as {
        id: string;
        name: string;
        mode: string;
        cutoff_quality: string;
        qualities: unknown[];
        format_scores: Record<string, number>;
      };
      advancedProfileId = advancedProfile.id;
      expect(advancedProfile.mode).toBe('advanced');
      expect(advancedProfile.qualities.length).toBeGreaterThan(0);

      // 3. Run Live Release Simulator comparing a high-quality 1080p Bluray against a CAM release
      const simRes = await request.post(`${origin}/api/v1/quality/simulate`, {
        headers: csrfHeaders,
        data: {
          draft_profile: {
            name: advancedProfile.name,
            media_type: 'movie',
            mode: 'advanced',
            cutoff_quality: advancedProfile.cutoff_quality,
            upgrade_allowed: true,
            qualities: advancedProfile.qualities,
            format_scores: advancedProfile.format_scores,
          },
          custom_release_title: 'The.Matrix.1999.1080p.BluRay.x264-E2EGRP',
          custom_size_gb: 11.5,
          runtime_mins: 136,
        },
      });
      expect(simRes.ok(), `quality simulate failed: ${await simRes.text()}`).toBeTruthy();
      const simData = (await simRes.json()) as {
        best_pick?: { accepted: boolean; raw_title: string } | null;
        releases: Array<{ accepted: boolean; is_best_pick: boolean; raw_title: string }>;
      };
      expect(simData.releases.length).toBeGreaterThan(0);
      const customRel = simData.releases.find((r) =>
        r.raw_title.includes('The.Matrix.1999.1080p.BluRay.x264-E2EGRP'),
      );
      expect(customRel?.accepted, `Expected custom Bluray release accepted: ${JSON.stringify(simData)}`).toBe(true);

      // 4. Create a Movie Delay Profile and verify Settings -> Quality renders profiles + delay tab cleanly
      const createDelay = await request.post(`${origin}/api/v1/quality/delay-profiles`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Movie Delay 60m',
          media_type: 'movie',
          preferred_protocol: 'torrent',
          enable_torrent: true,
          enable_usenet: true,
          torrent_delay_mins: 60,
          usenet_delay_mins: 0,
          bypass_if_highest_quality: true,
          enabled: true,
        },
      });
      expect(createDelay.ok(), `create delay profile failed: ${await createDelay.text()}`).toBeTruthy();
      delayProfileId = ((await createDelay.json()) as { id: string }).id;

      await page.goto('/settings/quality');
      await waitForAppSettled(page);
      await dismissWhatsNew(page);
      await expect(page.getByText('E2E Cloned Advanced Profile')).toBeVisible();

      // 5. Create a Routing Rule and verify Routing Simulator evaluates a match accurately
      const tagId = seed.tags[0]?.id;
      const createRule = await request.post(`${origin}/api/v1/routing/rules`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Tagged Movie Route',
          media_type: 'movie',
          enabled: true,
          target_library_id: seed.libraries.movies.id,
          target_root_folder_id: seed.libraries.movies.rootFolderId,
          conditions: tagId ? { tag_ids: [tagId] } : { file_resolutions: ['2160p'] },
        },
      });
      expect(createRule.ok(), `create routing rule failed: ${await createRule.text()}`).toBeTruthy();
      routingRuleId = ((await createRule.json()) as { id: string }).id;

      const evalRouting = await request.post(`${origin}/api/v1/routing/evaluate`, {
        headers: csrfHeaders,
        data: {
          media_type: 'movie',
          stage: 'import',
          tag_ids: tagId ? [tagId] : [],
          file_resolution: '2160p',
          has_file: true,
        },
      });
      expect(evalRouting.ok(), `routing evaluate failed: ${await evalRouting.text()}`).toBeTruthy();
      const evalData = (await evalRouting.json()) as {
        evaluation: { matched_rule_id?: string | null; target_library_id?: string | null };
      };
      expect(evalData.evaluation.matched_rule_id).toBe(routingRuleId);

      // Visit Settings -> Versions & Routing UI and verify rule + Simulator tab load cleanly
      await page.goto('/settings/versions');
      await waitForAppSettled(page);
      await dismissWhatsNew(page);
      await expect(page.getByText('E2E Tagged Movie Route')).toBeVisible();
    } finally {
      if (routingRuleId) {
        await request.delete(`${origin}/api/v1/routing/rules/${routingRuleId}`, { headers: csrfHeaders }).catch(() => {});
      }
      if (delayProfileId) {
        await request
          .delete(`${origin}/api/v1/quality/delay-profiles/${delayProfileId}`, { headers: csrfHeaders })
          .catch(() => {});
      }
      if (advancedProfileId) {
        await request
          .delete(`${origin}/api/v1/quality/profiles/${advancedProfileId}`, { headers: csrfHeaders })
          .catch(() => {});
      }
      if (simpleProfileId) {
        await request
          .delete(`${origin}/api/v1/quality/profiles/${simpleProfileId}`, { headers: csrfHeaders })
          .catch(() => {});
      }
    }
  });
});

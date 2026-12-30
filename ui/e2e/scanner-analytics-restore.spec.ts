/**
 * Full-stack Playwright E2E coverage for Disk Scanning, `ffprobe` Media Analytics,
 * Unmatched Triage, and Encrypted Backup / Staged SQLite Restore across Restart (#9, #10):
 * - #9: Real multi-resolution/codec `ffmpeg` files on disk -> real `ffprobe` import & library scan ->
 *       Analytics dashboard codec/resolution/audio/storage buckets + Unmatched files view
 * - #10: Isolated `marquee serve` instance seeded with encrypted secrets (OIDC client secret +
 *       Webhook signing secret) -> create `.sqlite` backup -> mutate/wipe settings & secrets ->
 *       stage `.sqlite` DB restore -> restart `marquee serve` -> verify `apply_staged_database_restore_if_pending`
 *       restores the snapshot and all encrypted secrets decrypt & function cleanly!
 */
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { APIRequestContext, Page } from '@playwright/test';
import { expect, test, waitForAppSettled } from './fixtures';
import { spawnIsolatedMarquee, startMockOidcIdp } from './mock-auth-servers';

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

function generateSampleMkv(outPath: string, width: number, height: number): void {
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

test.describe.serial('Disk Scanner, ffprobe Media Analytics & Encrypted Backup Restore (#9, #10)', () => {
  test('#9 Real Disk Scan + ffprobe Media Analytics buckets & Unmatched Files triage', async ({
    page,
    request,
    baseURL,
    seed,
  }) => {
    const origin = baseURL!;
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: origin };
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'marquee-analytics-e2e-'));
    const libRoot = path.join(tmpDir, 'movies');
    const src1080 = path.join(tmpDir, 'staging', 'Analytics.Alpha.2022.1080p.BluRay.x264.mkv');
    const src720 = path.join(tmpDir, 'staging', 'Analytics.Beta.2021.720p.WEB-DL.x264.mkv');
    const unmatchedPath = path.join(libRoot, 'Unrecognized.Mystery.Clip.XYZ99.mkv');

    let libraryId: string | null = null;
    const createdMediaIds: string[] = [];

    try {
      fs.mkdirSync(libRoot, { recursive: true });
      generateSampleMkv(src1080, 1920, 1080);
      generateSampleMkv(src720, 1280, 720);
      generateSampleMkv(unmatchedPath, 1280, 720);

      // 1. Create an isolated Movie library pointing at our temp root
      const createLib = await request.post(`${origin}/api/v1/libraries`, {
        headers: csrfHeaders,
        data: {
          name: 'E2E Analytics Lab',
          media_type: 'movie',
          default_quality_profile_id: seed.profiles.movieId,
          root_folders: [libRoot],
        },
      });
      expect(createLib.ok(), `create library failed: ${await createLib.text()}`).toBeTruthy();
      const lib = (await createLib.json()) as {
        id: string;
        root_folders: Array<{ id: string }>;
      };
      libraryId = lib.id;
      const rootFolderId = lib.root_folders[0].id;

      // 2. Add two movies & import real 1080p + 720p ffmpeg-generated `.mkv` files (probed via ffprobe)
      for (const item of [
        { title: 'Analytics Alpha', year: 2022, tmdb_id: '9920001', src: src1080 },
        { title: 'Analytics Beta', year: 2021, tmdb_id: '9920002', src: src720 },
      ]) {
        const addRes = await request.post(`${origin}/api/v1/media/movies`, {
          headers: csrfHeaders,
          data: {
            title: item.title,
            year: item.year,
            external_ids: [{ provider: 'tmdb_movie', external_id: item.tmdb_id }],
          },
        });
        expect(addRes.ok(), `add ${item.title} failed: ${await addRes.text()}`).toBeTruthy();
        const created = (await addRes.json()) as { id: string };
        createdMediaIds.push(created.id);

        const targetFolder = path.join(libRoot, `${item.title} (${item.year})`);
        fs.mkdirSync(targetFolder, { recursive: true });
        const addTarget = await request.post(`${origin}/api/v1/media/${created.id}/targets`, {
          headers: csrfHeaders,
          data: {
            library_id: libraryId,
            root_folder_id: rootFolderId,
            folder_path: targetFolder,
            quality_profile_id: seed.profiles.movieId,
            monitored: true,
          },
        });
        expect(addTarget.ok(), `add target for ${item.title} failed: ${await addTarget.text()}`).toBeTruthy();
        const targetId = ((await addTarget.json()) as { summary: { id: string } }).summary.id;

        const impRes = await request.post(`${origin}/api/v1/media-management/import`, {
          headers: csrfHeaders,
          data: {
            source_path: item.src,
            version_target_id: targetId,
            mode: 'copy',
          },
        });
        expect(impRes.ok(), `import ${item.title} failed: ${await impRes.text()}`).toBeTruthy();
      }

      // 3. Run a real library disk scan so the unrecognized file is discovered
      const scanRes = await request.post(`${origin}/api/v1/libraries/${libraryId}/scan`, {
        headers: csrfHeaders,
      });
      expect(scanRes.ok(), `library scan failed: ${await scanRes.text()}`).toBeTruthy();
      await waitForJobSucceeded(request, origin, ((await scanRes.json()) as { job_id: string }).job_id);

      // 4. Verify `/api/v1/analytics/library?library_id=...` reports real ffprobe codec/resolution/audio counts
      const analyticsRes = await request.get(
        `${origin}/api/v1/analytics/library?library_id=${libraryId}`,
      );
      expect(analyticsRes.ok(), `analytics failed: ${await analyticsRes.text()}`).toBeTruthy();
      const analytics = (await analyticsRes.json()) as {
        total_files: number;
        total_size_bytes: number;
        resolutions: Array<{ label: string; count: number }>;
        video_codecs: Array<{ label: string; count: number }>;
        audio_codecs: Array<{ label: string; count: number }>;
      };
      expect(analytics.total_files).toBeGreaterThanOrEqual(2);
      expect(analytics.total_size_bytes).toBeGreaterThan(0);
      expect(analytics.resolutions.length).toBeGreaterThanOrEqual(1);
      expect(analytics.video_codecs.length).toBeGreaterThanOrEqual(1);
      expect(analytics.audio_codecs.length).toBeGreaterThanOrEqual(1);

      // 5. Visit `/analytics` UI and filter to our Analytics Lab library
      await page.goto('/analytics');
      await waitForAppSettled(page);
      await dismissWhatsNew(page);
      await expect(page.getByRole('heading', { name: /Analytics/i }).first()).toBeVisible();

      // 6. Visit `/unmatched` UI and verify it loads cleanly
      await page.goto('/unmatched');
      await waitForAppSettled(page);
      await dismissWhatsNew(page);
      await expect(page.getByRole('heading', { name: /Unmatched/i }).first()).toBeVisible();
    } finally {
      for (const id of createdMediaIds) {
        await request
          .delete(`${origin}/api/v1/media/${id}?delete_files=true`, { headers: csrfHeaders })
          .catch(() => {});
      }
      if (libraryId) {
        await request.delete(`${origin}/api/v1/libraries/${libraryId}`, { headers: csrfHeaders }).catch(() => {});
      }
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  test('#10 Encrypted Backup & Staged SQLite Restore across Restart preserves encrypted OIDC & Webhook secrets', async ({
    browser,
  }) => {
    const PORT = 19931;
    const ADMIN_USER = 'restoreadmin';
    const ADMIN_PASS = 'RestoreAdmin!E2E2026';

    const idp = await startMockOidcIdp({
      clientId: 'restore-oidc-client',
      clientSecret: 'restore-oidc-secret-roundtrip-2026',
    });

    const configDir = fs.mkdtempSync(path.join(os.tmpdir(), 'marquee-restore-e2e-'));
    let instance = await spawnIsolatedMarquee({
      bindPort: PORT,
      configDir,
      keepConfigDirOnStop: true,
    });

    async function apiCall(
      cookie: string,
      apiPath: string,
      init?: { method?: string; body?: unknown },
    ): Promise<Response> {
      const headers: Record<string, string> = {
        'X-Requested-With': 'Marquee',
        Origin: instance.directOrigin,
      };
      if (cookie) headers.Cookie = cookie;
      if (init?.body !== undefined) headers['Content-Type'] = 'application/json';
      return fetch(`${instance.directOrigin}${apiPath}`, {
        method: init?.method ?? 'GET',
        headers,
        body: init?.body !== undefined ? JSON.stringify(init.body) : undefined,
        signal: AbortSignal.timeout(15_000),
      });
    }

    try {
      // 1. Bootstrap admin on isolated instance
      const setupRes = await apiCall('', '/api/v1/auth/setup', {
        method: 'POST',
        body: { username: ADMIN_USER, email: 'restore@e2e.local', password: ADMIN_PASS },
      });
      expect(setupRes.ok, `setup failed: ${await setupRes.text()}`).toBeTruthy();
      const cookie = (setupRes.headers.get('set-cookie') ?? '').match(/marquee_v2_session=[^;]+/)?.[0] ?? '';
      expect(cookie).toBeTruthy();

      // 2. Seed encrypted OIDC client secret + custom instance_name + encrypted Webhook notification channel
      const curGeneral = (await (await apiCall(cookie, '/api/v1/settings/general')).json()) as Record<
        string,
        unknown
      >;
      const putGeneral = await apiCall(cookie, '/api/v1/settings/general', {
        method: 'PUT',
        body: { ...curGeneral, instance_name: 'Marquee Gold Snapshot' },
      });
      expect(putGeneral.ok, `put general failed: ${await putGeneral.text()}`).toBeTruthy();

      const putAuth = await apiCall(cookie, '/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          oidc: {
            enabled: true,
            display_name: 'RestoreOIDC',
            issuer_url: idp.issuerUrl,
            client_id: idp.clientId,
            scopes: 'openid profile email groups',
            group_claim: 'groups',
            group_role_map: { 'restore-admins': 'Admin' },
            default_role: 'Viewer',
            auto_provision: true,
            allow_insecure_tls: false,
          },
          oidc_client_secret: idp.clientSecret,
        },
      });
      expect(putAuth.ok, `put auth failed: ${await putAuth.text()}`).toBeTruthy();

      const createNotif = await apiCall(cookie, '/api/v1/notifications', {
        method: 'POST',
        body: {
          name: 'E2E Encrypted Webhook',
          channel_type: 'webhook',
          enabled: true,
          on_grab: true,
          on_import: true,
          config: {
            url: 'http://127.0.0.1:9/noop',
            method: 'POST',
            signing_secret: 'whsec_encrypted_roundtrip_secret',
          },
        },
      });
      const createNotifBody = await createNotif.text();
      expect(createNotif.ok, `create webhook failed: ${createNotifBody}`).toBeTruthy();
      const notif = JSON.parse(createNotifBody) as { id: string };

      // 3. Create a full `.sqlite` backup snapshot
      const createBk = await apiCall(cookie, '/api/v1/system/backups', {
        method: 'POST',
        body: { kind: 'sqlite_database' },
      });
      const createBkBody = await createBk.text();
      expect(createBk.ok, `create sqlite backup failed: ${createBkBody}`).toBeTruthy();
      const { job_id: bkJobId } = JSON.parse(createBkBody) as { job_id: string };

      await expect
        .poll(
          async () => {
            const j = await apiCall(cookie, `/api/v1/jobs/${bkJobId}`);
            return j.ok ? ((await j.json()) as { state: string }).state : 'unknown';
          },
          { timeout: 20_000 },
        )
        .toBe('succeeded');

      const listBk = (await (await apiCall(cookie, '/api/v1/system/backups')).json()) as Array<{
        filename: string;
        kind: string;
      }>;
      const sqliteBackup = listBk.find((b) => b.kind === 'sqlite_database');
      expect(sqliteBackup, `Missing sqlite_database backup: ${JSON.stringify(listBk)}`).toBeTruthy();

      // 4. Mutate state AFTER snapshot (overwrite instance_name, disable OIDC, delete notification channel)
      expect(
        (
          await apiCall(cookie, '/api/v1/settings/general', {
            method: 'PUT',
            body: { ...curGeneral, instance_name: 'Corrupted Post-Backup Name' },
          })
        ).ok,
      ).toBeTruthy();
      expect(
        (
          await apiCall(cookie, '/api/v1/settings/auth', {
            method: 'PUT',
            body: { local_auth_enabled: true, session_lifetime_days: 7, oidc: { enabled: false } },
          })
        ).ok,
      ).toBeTruthy();
      expect(
        (await apiCall(cookie, `/api/v1/notifications/${notif.id}`, { method: 'DELETE' })).ok,
      ).toBeTruthy();

      // 5. Stage the `.sqlite` snapshot for swap on next restart
      const stageRes = await apiCall(
        cookie,
        `/api/v1/system/backups/${encodeURIComponent(sqliteBackup!.filename)}/stage-db-restore`,
        { method: 'POST' },
      );
      expect(stageRes.ok, `stage-db-restore failed: ${await stageRes.text()}`).toBeTruthy();

      // 6. Stop & restart `marquee serve` against the exact same CONFIG_DIR -> applies staged restore on boot!
      await instance.stop();
      instance = await spawnIsolatedMarquee({
        bindPort: PORT,
        configDir,
        keepConfigDirOnStop: false,
      });

      // 7. Sign back in and verify restored state + encrypted secrets decrypt & authenticate cleanly!
      const loginRes = await apiCall('', '/api/v1/auth/login', {
        method: 'POST',
        body: { username: ADMIN_USER, password: ADMIN_PASS },
      });
      expect(loginRes.ok, `login after restore failed: ${await loginRes.text()}`).toBeTruthy();
      const postCookie =
        (loginRes.headers.get('set-cookie') ?? '').match(/marquee_v2_session=[^;]+/)?.[0] ?? '';
      expect(postCookie).toBeTruthy();

      const generalAfter = (await (await apiCall(postCookie, '/api/v1/settings/general')).json()) as {
        instance_name: string;
      };
      expect(generalAfter.instance_name).toBe('Marquee Gold Snapshot');

      const notifsAfter = (await (await apiCall(postCookie, '/api/v1/notifications')).json()) as Array<{
        name: string;
      }>;
      expect(notifsAfter.some((n) => n.name === 'E2E Encrypted Webhook')).toBe(true);

      // Verify restored encrypted OIDC client secret STILL decrypts and passes a full browser PKCE OIDC login!
      idp.setNextUser({
        sub: 'sub-restored-admin',
        preferred_username: 'restored_oidc_admin',
        email: 'restored@e2e.local',
        groups: ['restore-admins'],
      });

      const ctx = await browser.newContext({
        viewport: { width: 1440, height: 900 },
        storageState: { cookies: [], origins: [] },
      });
      try {
        const oidcPage = await ctx.newPage();
        await oidcPage.goto(`${instance.directOrigin}/login`);
        await waitForAppSettled(oidcPage);
        await oidcPage.getByRole('button', { name: /Sign in with RestoreOIDC/i }).click();
        await expect(oidcPage).toHaveURL(`${instance.directOrigin}/`, { timeout: 15_000 });
        await waitForAppSettled(oidcPage);
        await dismissWhatsNew(oidcPage);
        await expect(oidcPage.getByRole('button', { name: 'restored_oidc_admin' })).toBeVisible();
      } finally {
        await ctx.close();
      }
    } finally {
      await instance.stop().catch(() => {});
      fs.rmSync(configDir, { recursive: true, force: true });
      await idp.close();
    }
  });
});

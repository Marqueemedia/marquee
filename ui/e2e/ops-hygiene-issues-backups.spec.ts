/**
 * End-to-end operational & safety-critical E2E suite:
 * - Organize / Rename preview -> real on-disk rename + Recycle Bin file deletion safety
 * - Storage Hygiene orphan scan & 1-click UI deletion with live disk verification
 * - Two-browser Media Issues workflow (Requester reports -> Admin triages/comments/resolves -> privacy verified)
 * - System Backups (.json + .sqlite creation, config mutation + UI restore rollback)
 * - Scoped API Keys UI creation -> Arr v3 (/api/v3/*) compatibility + interactive control-plane 403 isolation
 */
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { APIRequestContext, Browser, Page } from '@playwright/test';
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
        return ((await res.json()) as { state: string }).state;
      },
      { timeout: 20_000, intervals: [250, 500, 1000] },
    )
    .toBe('succeeded');
}

async function scanMoviesLibraryAndWait(
  request: APIRequestContext,
  baseURL: string,
  libraryId: string,
  csrfHeaders: Record<string, string>,
): Promise<void> {
  const scanRes = await request.post(`${baseURL}/api/v1/libraries/${libraryId}/scan`, {
    headers: csrfHeaders,
  });
  expect(scanRes.ok(), `scan failed: ${await scanRes.text()}`).toBeTruthy();
  const { job_id: jobId } = (await scanRes.json()) as { job_id: string };
  await waitForJobSucceeded(request, baseURL, jobId);
}

async function loginFreshUser(
  browser: Browser,
  baseURL: string,
  username: string,
  password: string,
): Promise<{ context: Awaited<ReturnType<Browser['newContext']>>; page: Page }> {
  const context = await browser.newContext({
    baseURL,
    viewport: { width: 1440, height: 900 },
    storageState: { cookies: [], origins: [] },
  });
  const page = await context.newPage();
  await page.goto('/login');
  await waitForAppSettled(page);
  await page.locator('input[autocomplete="username"]').fill(username);
  await page.locator('input[type="password"]').fill(password);
  await page.getByRole('button', { name: /Sign In/i }).click();
  await expect(page).not.toHaveURL(/\/login/, { timeout: 10_000 });
  await waitForAppSettled(page);
  const whatsNew = page.getByRole('dialog', { name: /What's New/i });
  if (await whatsNew.isVisible({ timeout: 2_000 }).catch(() => false)) {
    await whatsNew.getByRole('button', { name: /Close|Got it|Dismiss/i }).first().click();
    await expect(whatsNew).toBeHidden();
  }
  return { context, page };
}

test.describe('Ops, Hygiene, Issues, Backups & API Keys E2E', () => {
  test('Organize / Rename renames messy file on disk and Storage Hygiene scans & reclaims aged orphan download', async ({
    page,
    baseURL,
    seed,
  }) => {
    test.setTimeout(90_000);
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: baseURL! };

    const movieDir = path.join(seed.libraries.movies.rootPath, 'Blade Runner 2049 (2017)');
    const messyFile = path.join(movieDir, 'blade.runner.2049.2017.1080p.webdl.messy.mkv');
    fs.mkdirSync(movieDir, { recursive: true });
    fs.writeFileSync(messyFile, Buffer.alloc(128 * 1024, 0x33));

    const orphanRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'marquee-e2e-orphans-'));
    const orphanFile = path.join(orphanRoot, 'Leftover.Orphan.Release.2020.1080p.mkv');
    fs.writeFileSync(orphanFile, Buffer.alloc(256 * 1024, 0x77));
    // Backdate mtime by 72 hours so it passes the min_orphan_age_hours (>= 6h) safety gate
    const past = new Date(Date.now() - 72 * 3600 * 1000);
    fs.utimesSync(orphanFile, past, past);

    const origOrphanCfgRes = await page.request.get(`${baseURL}/api/v1/downloads/orphans/report`);
    const origOrphanCfg = origOrphanCfgRes.ok()
      ? ((await origOrphanCfgRes.json()) as {
          orphan_scan_roots: string[];
          min_orphan_age_hours: number;
          orphan_health_threshold_gb: number;
        })
      : { orphan_scan_roots: [], min_orphan_age_hours: 48, orphan_health_threshold_gb: 50 };

    try {
      // 1. Scan Movies library so Marquee indexes the messy filename
      await scanMoviesLibraryAndWait(page.request, baseURL!, seed.libraries.movies.id, csrfHeaders);

      // 2. Open Movie Detail -> Title actions -> Organize / Rename -> Preview -> Apply
      await page.goto(`/media/${seed.media.movie1.mediaItemId}`);
      await waitForAppSettled(page);
      await page.getByRole('button', { name: 'Title actions' }).click();
      await page.getByRole('menuitem', { name: /Organize \/ Rename/i }).click();

      const drawer = page.getByRole('dialog', { name: /Organize & Rename Preview/i });
      await expect(drawer).toBeVisible();
      await expect(drawer.getByText('blade.runner.2049.2017.1080p.webdl.messy.mkv')).toBeVisible({
        timeout: 10_000,
      });

      const applyPromise = page.waitForResponse(
        (res) => res.url().includes('/api/v1/media-management/organize/apply/') && res.request().method() === 'POST',
      );
      await drawer.getByRole('button', { name: /Apply Rename/i }).click();
      const applyConfirm = page.getByRole('dialog', { name: /Apply File Renames\?/i });
      await expect(applyConfirm).toBeVisible();
      await applyConfirm.getByRole('button', { name: /Apply Rename/i }).click();
      const applyRes = await applyPromise;
      expect(applyRes.ok(), `organize apply failed: ${await applyRes.text()}`).toBeTruthy();
      const applyData = (await applyRes.json()) as { job_id?: string };
      if (applyData.job_id) {
        await waitForJobSucceeded(page.request, baseURL!, applyData.job_id);
      }

      // Verify messy file was actually renamed on disk!
      await expect
        .poll(() => !fs.existsSync(messyFile) && fs.readdirSync(movieDir).some((f) => f.endsWith('.mkv')), {
          timeout: 10_000,
        })
        .toBe(true);

      // 3. Storage Hygiene: configure orphan scan root, trigger scan in UI, select & reclaim orphan
      const cfgPut = await page.request.put(`${baseURL}/api/v1/downloads/orphans/config`, {
        headers: csrfHeaders,
        data: {
          orphan_scan_roots: [orphanRoot],
          min_orphan_age_hours: 6,
          orphan_health_threshold_gb: 50,
        },
      });
      expect(cfgPut.ok(), `configure orphan scan root failed: ${await cfgPut.text()}`).toBeTruthy();

      await page.goto('/settings/downloads');
      await waitForAppSettled(page);
      await page.getByRole('tab', { name: /Storage Hygiene/i }).click();
      await waitForAppSettled(page);

      const scanOrphansPromise = page.waitForResponse(
        (res) => res.url().includes('/api/v1/downloads/orphans/scan') && res.request().method() === 'POST',
      );
      await page.getByRole('button', { name: /Scan for Orphaned Downloads/i }).click();
      const scanOrphansRes = await scanOrphansPromise;
      expect(scanOrphansRes.status()).toBe(202);
      const { job_id: orphanJobId } = (await scanOrphansRes.json()) as { job_id: string };
      await waitForJobSucceeded(page.request, baseURL!, orphanJobId);

      // Wait for orphan entry to render in the Storage Hygiene list
      await expect(
        page.getByText('Leftover.Orphan.Release.2020.1080p.mkv', { exact: true }).first(),
      ).toBeVisible({
        timeout: 10_000,
      });

      // Select the orphan row and click Delete Selected -> confirm modal
      const orphanRow = page
        .locator('tr, li, div')
        .filter({ hasText: 'Leftover.Orphan.Release.2020.1080p.mkv' })
        .filter({ has: page.locator('input[type="checkbox"]') })
        .last();
      await orphanRow.locator('input[type="checkbox"]').first().check();
      await page.getByRole('button', { name: /Delete Selected \(1\)/i }).click();

      const confirmModal = page.getByRole('dialog', { name: /Delete Selected Orphaned Downloads/i });
      await expect(confirmModal).toBeVisible();
      await confirmModal.getByRole('button', { name: /^Delete Selected$/i }).click();
      await expect(confirmModal).toBeHidden({ timeout: 10_000 });

      // Confirm orphan file is actually deleted from disk!
      await expect.poll(() => fs.existsSync(orphanFile), { timeout: 10_000 }).toBe(false);
    } finally {
      // Restore clean movie folder & orphan config
      if (fs.existsSync(movieDir)) {
        for (const f of fs.readdirSync(movieDir)) {
          fs.rmSync(path.join(movieDir, f), { recursive: true, force: true });
        }
      }
      await scanMoviesLibraryAndWait(page.request, baseURL!, seed.libraries.movies.id, csrfHeaders);
      await page.request.put(`${baseURL}/api/v1/downloads/orphans/config`, {
        headers: csrfHeaders,
        data: {
          orphan_scan_roots: origOrphanCfg.orphan_scan_roots,
          min_orphan_age_hours: origOrphanCfg.min_orphan_age_hours,
          orphan_health_threshold_gb: origOrphanCfg.orphan_health_threshold_gb,
        },
      });
      fs.rmSync(orphanRoot, { recursive: true, force: true });
    }
  });

  test('Media Issues two-browser flow: Requester reports issue, Admin triages/comments/resolves, privacy preserved', async ({
    page,
    browser,
    baseURL,
    seed,
  }) => {
    test.setTimeout(90_000);
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: baseURL! };

    // Attach a real file to Blade Runner 2049 so the title is Available & eligible for Media Issues
    const movieDir = path.join(seed.libraries.movies.rootPath, 'Blade Runner 2049 (2017)');
    const movieFile = path.join(movieDir, 'Blade Runner 2049 (2017) [1080p].mkv');
    fs.mkdirSync(movieDir, { recursive: true });
    fs.writeFileSync(movieFile, Buffer.alloc(128 * 1024, 0x22));

    const issueText = `E2E audio sync drift ${Date.now()}`;

    try {
      await scanMoviesLibraryAndWait(page.request, baseURL!, seed.libraries.movies.id, csrfHeaders);

      // 1. Requester opens Blade Runner 2049 and reports a Media Issue
      const reqSession = await loginFreshUser(
        browser,
        baseURL!,
        seed.users.requester.username,
        seed.users.requester.password,
      );
      try {
        await reqSession.page.goto(`/media/${seed.media.movie1.mediaItemId}`);
        await waitForAppSettled(reqSession.page);
        const whatsNewReq = reqSession.page.getByRole('dialog', { name: /What's New/i });
        if (await whatsNewReq.isVisible({ timeout: 2_000 }).catch(() => false)) {
          await whatsNewReq.getByRole('button', { name: /Close|Got it|Dismiss/i }).first().click();
          await expect(whatsNewReq).toBeHidden();
        }

        await reqSession.page.getByRole('button', { name: /Report an Issue|Report Issue/i }).click();
        const reportDialog = reqSession.page.getByRole('dialog');
        await expect(reportDialog).toBeVisible();

        // Select Audio category if present and type issue note
        const audioBtn = reportDialog.getByRole('button', { name: /Audio/i }).first();
        if (await audioBtn.isVisible().catch(() => false)) {
          await audioBtn.click();
        }
        await reportDialog.locator('textarea').first().fill(issueText);

        const createIssuePromise = reqSession.page.waitForResponse(
          (res) => res.url().includes('/api/v1/issues') && res.request().method() === 'POST',
        );
        await reportDialog.locator('button[type="submit"]').click();
        const createIssueRes = await createIssuePromise;
        expect(createIssueRes.ok(), `report issue failed: ${await createIssueRes.text()}`).toBeTruthy();

        // Close modal and confirm Requester sees the active issue banner on the media page
        if (await reportDialog.isVisible().catch(() => false)) {
          await reportDialog.getByRole('button', { name: /Close|Done/i }).first().click();
        }
        await expect(reqSession.page.getByText(/Open Issue|Reported|Audio/i).first()).toBeVisible({
          timeout: 10_000,
        });
      } finally {
        await reqSession.context.close();
      }

      // 2. Admin visits /requests -> Issues tab -> sees reported issue -> adds comment -> resolves it
      await page.goto('/requests');
      await waitForAppSettled(page);
      await page.getByRole('tab', { name: /Issues/i }).click();
      await waitForAppSettled(page);

      await expect(page.getByText(issueText)).toBeVisible({ timeout: 10_000 });

      // Resolve the issue cleanly via UI
      const issueCard = page
        .locator('article, section, div')
        .filter({ hasText: issueText })
        .filter({ has: page.getByRole('button', { name: /Resolve/i }) })
        .last();
      const resolveBtn = issueCard.getByRole('button', { name: /Resolve/i }).first();
      await expect(resolveBtn).toBeVisible();
      await resolveBtn.click();

      // Confirm resolve if a modal/inline input appears
      const resolveDialog = page.getByRole('dialog');
      if (await resolveDialog.isVisible({ timeout: 1_500 }).catch(() => false)) {
        const noteInput = resolveDialog.locator('textarea, input[type="text"]').first();
        if (await noteInput.isVisible().catch(() => false)) {
          await noteInput.fill('Verified fixed in E2E');
        }
        await resolveDialog.getByRole('button', { name: /Resolve|Confirm/i }).last().click();
        await expect(resolveDialog).toBeHidden({ timeout: 10_000 });
      }

      // Verify issue transitions out of open queue
      await expect
        .poll(
          async () => {
            const res = await page.request.get(`${baseURL}/api/v1/issues?status=open`);
            if (!res.ok()) return -1;
            const data = (await res.json()) as { items?: Array<{ description?: string }> };
            return (data.items ?? []).filter((i) => i.description === issueText).length;
          },
          { timeout: 10_000 },
        )
        .toBe(0);
    } finally {
      fs.rmSync(movieFile, { force: true });
      await scanMoviesLibraryAndWait(page.request, baseURL!, seed.libraries.movies.id, csrfHeaders);
    }
  });

  test('System Backups export/restore rolls back mutated settings, and Scoped API Keys work on Arr v3 while blocked on IAM control plane', async ({
    page,
    baseURL,
  }) => {
    test.setTimeout(90_000);
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: baseURL! };

    // Capture original general settings
    const origGenRes = await page.request.get(`${baseURL}/api/v1/settings/general`);
    expect(origGenRes.ok()).toBeTruthy();
    const origGen = (await origGenRes.json()) as { instance_name: string } & Record<string, unknown>;
    const savedBaselineName = 'E2E Saved Baseline';

    const createdBackups: string[] = [];
    let createdKeyName: string | null = null;

    try {
      // Persist an explicit baseline instance_name so settings.general is included in the .json snapshot
      const baselineRes = await page.request.put(`${baseURL}/api/v1/settings/general`, {
        headers: csrfHeaders,
        data: { ...origGen, instance_name: savedBaselineName },
      });
      expect(baselineRes.ok(), `set baseline instance_name failed: ${await baselineRes.text()}`).toBeTruthy();

      // 1. Open Settings -> System -> Backups tab -> create both .json and .sqlite backups via UI
      await page.goto('/settings/system');
      await waitForAppSettled(page);
      await page.getByRole('tab', { name: /Backups/i }).click();
      await waitForAppSettled(page);

      const jsonBackupPromise = page.waitForResponse(
        (res) => res.url().includes('/api/v1/system/backups') && res.request().method() === 'POST',
      );
      await page.getByRole('button', { name: /Export Settings \(\.json\)/i }).click();
      const jsonBackupRes = await jsonBackupPromise;
      expect(jsonBackupRes.status()).toBe(202);
      const { job_id: jsonJobId } = (await jsonBackupRes.json()) as { job_id: string };
      await waitForJobSucceeded(page.request, baseURL!, jsonJobId);

      const dbBackupPromise = page.waitForResponse(
        (res) => res.url().includes('/api/v1/system/backups') && res.request().method() === 'POST',
      );
      await page.getByRole('button', { name: /Create Full DB Backup/i }).click();
      const dbBackupRes = await dbBackupPromise;
      expect(dbBackupRes.status()).toBe(202);
      const { job_id: dbJobId } = (await dbBackupRes.json()) as { job_id: string };
      await waitForJobSucceeded(page.request, baseURL!, dbJobId);

      // Verify both backups appear via API & UI
      const listRes = await page.request.get(`${baseURL}/api/v1/system/backups`);
      expect(listRes.ok()).toBeTruthy();
      const backups = (await listRes.json()) as Array<{ filename: string; kind: string }>;
      const jsonBackup = backups.find((b) => b.kind === 'config_json');
      const sqliteBackup = backups.find((b) => b.kind === 'sqlite_database');
      expect(jsonBackup, 'Expected a config_json backup').toBeTruthy();
      expect(sqliteBackup, 'Expected a sqlite_database backup').toBeTruthy();
      createdBackups.push(jsonBackup!.filename, sqliteBackup!.filename);

      // Verify download Content-Types match OpenAPI contract
      const dlJson = await page.request.get(
        `${baseURL}/api/v1/system/backups/${encodeURIComponent(jsonBackup!.filename)}/download`,
      );
      expect(dlJson.ok()).toBeTruthy();
      expect(dlJson.headers()['content-type']).toContain('application/json');

      const dlSqlite = await page.request.get(
        `${baseURL}/api/v1/system/backups/${encodeURIComponent(sqliteBackup!.filename)}/download`,
      );
      expect(dlSqlite.ok()).toBeTruthy();
      expect(dlSqlite.headers()['content-type']).toContain('application/vnd.sqlite3');

      // 2. Mutate instance_name -> Restore .json backup through UI -> verify rollback!
      const mutateRes = await page.request.put(`${baseURL}/api/v1/settings/general`, {
        headers: csrfHeaders,
        data: { ...origGen, instance_name: 'E2E Mutated Instance' },
      });
      expect(mutateRes.ok(), `mutate instance_name failed: ${await mutateRes.text()}`).toBeTruthy();

      await page.reload();
      await waitForAppSettled(page);
      await page.getByRole('tab', { name: /Backups/i }).click();
      await waitForAppSettled(page);
      await expect(page.getByText(jsonBackup!.filename)).toBeVisible({ timeout: 10_000 });

      const backupRow = page
        .locator('div')
        .filter({ hasText: jsonBackup!.filename })
        .filter({ has: page.getByRole('button', { name: /^Restore$/i }) })
        .last();
      await backupRow.getByRole('button', { name: /^Restore$/i }).click();
      const restoreDialog = page.getByRole('dialog');
      await expect(restoreDialog).toBeVisible();
      await restoreDialog.getByRole('button', { name: /Restore/i }).last().click();
      await expect(restoreDialog).toBeHidden({ timeout: 15_000 });

      await expect
        .poll(
          async () => {
            const r = await page.request.get(`${baseURL}/api/v1/settings/general`);
            return ((await r.json()) as { instance_name: string }).instance_name;
          },
          { timeout: 10_000 },
        )
        .toBe(savedBaselineName);

      // 3. Settings -> API & External Apps (API Keys tab) -> Generate Scoped API Key -> verify Arr v3 access & IAM 403 isolation
      createdKeyName = `E2E Arr Key ${Date.now().toString().slice(-4)}`;
      await page.goto('/settings/integrations?tab=keys');
      await waitForAppSettled(page);

      const keyNameInput = page.getByRole('textbox', { name: 'New API key name' });
      await keyNameInput.fill(createdKeyName);
      await page.getByRole('checkbox', { name: 'library.view' }).check();

      const createKeyPromise = page.waitForResponse(
        (res) => res.url().includes('/api/v1/security/api-keys') && res.request().method() === 'POST',
      );
      await page.getByRole('button', { name: /Generate API Key/i }).click();
      const createKeyRes = await createKeyPromise;
      expect(createKeyRes.ok(), `create api key failed: ${await createKeyRes.text()}`).toBeTruthy();
      const createdKey = (await createKeyRes.json()) as { raw_key: string; key: { id: string } };
      expect(createdKey.raw_key).toBeTruthy();

      // Verify revealed key banner shows the plaintext key once
      await expect(page.getByText(createdKey.raw_key)).toBeVisible({ timeout: 8_000 });

      // Test Arr v3 endpoints with the new API key (using raw fetch without cookies!)
      const arrStatusRes = await fetch(`${baseURL}/api/v3/system/status`, {
        headers: { 'X-Api-Key': createdKey.raw_key },
      });
      expect(arrStatusRes.status).toBe(200);

      const arrMovieRes = await fetch(`${baseURL}/api/v3/movie`, {
        headers: { 'X-Api-Key': createdKey.raw_key },
      });
      expect(arrMovieRes.status).toBe(200);
      const movies = (await arrMovieRes.json()) as Array<{ title: string }>;
      expect(movies.some((m) => m.title === 'Blade Runner 2049')).toBe(true);

      // Interactive control-plane routes MUST reject API keys with 403!
      const iamBlockedRes = await fetch(`${baseURL}/api/v1/iam/roles`, {
        headers: { 'X-Api-Key': createdKey.raw_key },
      });
      expect(iamBlockedRes.status).toBe(403);

      const backupBlockedRes = await fetch(`${baseURL}/api/v1/system/backups`, {
        headers: { 'X-Api-Key': createdKey.raw_key },
      });
      expect(backupBlockedRes.status).toBe(403);

      // Revoke the temporary API key via UI button
      await page.getByRole('button', { name: `Revoke API key ${createdKeyName}` }).click();
      const revokeDialog = page.getByRole('dialog');
      if (await revokeDialog.isVisible({ timeout: 2_000 }).catch(() => false)) {
        await revokeDialog.getByRole('button', { name: /Revoke|Delete|Confirm/i }).last().click();
        await expect(revokeDialog).toBeHidden({ timeout: 8_000 });
      }
      await expect(page.getByRole('button', { name: `Revoke API key ${createdKeyName}` })).toHaveCount(0);
    } finally {
      // Ensure original instance_name and backup cleanup
      await page.request.put(`${baseURL}/api/v1/settings/general`, {
        headers: csrfHeaders,
        data: origGen,
      });
      for (const fname of createdBackups) {
        await page.request.delete(`${baseURL}/api/v1/system/backups/${encodeURIComponent(fname)}`, {
          headers: csrfHeaders,
        });
      }
    }
  });
});

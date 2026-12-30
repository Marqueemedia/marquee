/**
 * Real-flow full-stack Playwright E2E journeys for Marquee v2.
 *
 * Exercises live backend + SQLite + filesystem + SSE workflows end-to-end:
 * 1. Setup Wizard re-entry (`/setup?wizard=1`): stepper navigation, Back/Continue, completion to `/`
 * 2. Quality Profile Live Release Simulator: scenario pills + real custom release scoring (accept & reject)
 * 3. Live Routing Simulator: context-aware media-type scoping + live rule match & trace evaluation
 * 4. Real Disk Library Scan + Live SSE Job Progress + File Detection on Media Detail
 * 5. Media Detail Interactive Workflow: Watchlist persistence across reload + secondary version target add/delete
 */
import fs from 'node:fs';
import path from 'node:path';
import { expect, test, waitForAppSettled } from './fixtures';

test.describe('Real-flow end-to-end journeys', () => {
  test('Setup Wizard re-entry walks through all steps and finishes back to Dashboard', async ({ page }) => {
    await page.goto('/setup?wizard=1');
    await waitForAppSettled(page);

    const stepNav = page.getByRole('navigation', { name: 'Setup steps' });
    await expect(stepNav).toBeVisible();
    for (const label of ['Metadata', 'Libraries', 'Download Clients', 'Indexers', 'Media Servers', 'Finish']) {
      await expect(stepNav.getByRole('button', { name: new RegExp(label) })).toBeVisible();
    }

    // Step 1 -> Step 2 (Metadata -> Libraries) via Skip
    await page.getByRole('button', { name: /^Skip$/i }).click();
    await expect(page.getByText('Movies').first()).toBeVisible();

    // Test Back -> Skip cycle
    await page.getByRole('button', { name: /^Back$/i }).click();
    await expect(page.getByRole('button', { name: /Save & Continue/i })).toBeVisible();
    await page.getByRole('button', { name: /^Skip$/i }).click();

    // Step 2 -> 3 -> 4 -> 5 -> 6 (Finish)
    for (let i = 0; i < 4; i++) {
      await page.getByRole('button', { name: /^Continue$/i }).click();
    }

    await expect(page.getByRole('button', { name: /^Open Dashboard$/i })).toBeVisible();
    await page.getByRole('button', { name: /^Open Dashboard$/i }).click();
    await expect(page).toHaveURL(/\/$/);
    await waitForAppSettled(page);
  });

  test('Quality Profile Live Release Simulator evaluates accepted and rejected releases via live API', async ({
    page,
  }) => {
    await page.goto('/settings/quality');
    await waitForAppSettled(page);

    // Open the first profile in QualityProfileEditor
    await page.getByRole('button', { name: /^Edit$/i }).first().click();
    await waitForAppSettled(page);

    await expect(page.getByText('LIVE RELEASE SIMULATOR')).toBeVisible();

    // Wait for initial live simulation output
    await expect(
      page.getByText(/Would grab first:|No sample releases would be grabbed/i).first(),
    ).toBeVisible({ timeout: 10_000 });

    // Switch scenario pill to Daily Show and back to Standard
    const scenarioGroup = page.getByRole('group', { name: 'Simulation scenario' });
    await scenarioGroup.getByRole('button', { name: 'Daily Show' }).click();
    await page.waitForTimeout(300);
    await scenarioGroup.getByRole('button', { name: 'Standard' }).click();
    await page.waitForTimeout(300);

    // Test a clean 1080p BluRay release filename
    const titleInput = page.getByRole('textbox', { name: 'Release title to test' });
    const sizeInput = page.getByRole('spinbutton', { name: 'Size in GB' });
    await titleInput.fill('Blade.Runner.2049.2017.1080p.BluRay.x264-SPARKS.mkv');
    await sizeInput.fill('10');
    await page.getByRole('button', { name: /^Test$/i }).click();

    await expect(
      page.getByText('Blade.Runner.2049.2017.1080p.BluRay.x264-SPARKS.mkv').first(),
    ).toBeVisible({ timeout: 10_000 });

    // Test a clearly rejected low-quality CAM release
    await titleInput.fill('Blade.Runner.2049.2017.CAM.XviD-BADGRP.avi');
    await sizeInput.fill('1.2');
    await page.getByRole('button', { name: /^Test$/i }).click();

    await expect(
      page.getByText('Blade.Runner.2049.2017.CAM.XviD-BADGRP.avi').first(),
    ).toBeVisible({ timeout: 10_000 });
    await expect(page.getByText('NO', { exact: true }).first()).toBeVisible();
  });

  test('Live Routing Simulator scopes fields by media type and evaluates a live routing rule', async ({
    page,
    baseURL,
    seed,
  }) => {
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: baseURL! };

    // Create a deterministic temporary routing rule for 2160p movies
    const createRes = await page.request.post(`${baseURL}/api/v1/routing/rules`, {
      headers: csrfHeaders,
      data: {
        name: 'E2E 4K Movie Route',
        enabled: true,
        priority: 1,
        media_type: 'movie',
        default_label: '4K E2E',
        target_library_id: seed.libraries.movies.id,
        target_root_folder_id: seed.libraries.movies.rootFolderId,
        relocate_on_import: true,
        auto_move_on_retag: true,
        conditions: {
          resolutions: ['2160p'],
        },
      },
    });
    expect(createRes.ok(), `create routing rule failed: ${await createRes.text()}`).toBeTruthy();
    const createdRule = (await createRes.json()) as { id: string };

    try {
      await page.goto('/settings/versions');
      await waitForAppSettled(page);

      await page.getByRole('tab', { name: /Live Simulator/i }).click();
      await expect(page.getByText('SIMULATION INPUTS')).toBeVisible();

      // Context-awareness: switching to TV Series hides movie-only Edition field & updates Content Rating placeholder
      const mediaTypeSelect = page.locator('label:has-text("Media Type") select');
      const ratingInput = page.getByRole('textbox', { name: 'Content Rating' });
      const editionInput = page.getByRole('textbox', { name: 'Edition' });

      await expect(editionInput).toBeVisible();
      await expect(ratingInput).toHaveAttribute('placeholder', /PG-13/);

      await mediaTypeSelect.selectOption('series');
      await expect(editionInput).toHaveCount(0);
      await expect(ratingInput).toHaveAttribute('placeholder', /TV-14/);

      // Switch back to Movie, select 2160p resolution, and run live rule evaluation
      await mediaTypeSelect.selectOption('movie');
      await page.locator('label:has-text("File Resolution") select').selectOption('2160p');
      await page.getByRole('button', { name: /Evaluate Rules/i }).click();

      await expect(page.getByText(/Matched: E2E 4K Movie Route/i)).toBeVisible({ timeout: 10_000 });
      await expect(page.getByText('4K E2E')).toBeVisible();
    } finally {
      await page.request.delete(`${baseURL}/api/v1/routing/rules/${createdRule.id}`, {
        headers: csrfHeaders,
      });
    }
  });

  test('Real Disk Library Scan updates live SSE Topbar Jobs and attaches file to Media Detail', async ({
    page,
    baseURL,
    seed,
  }) => {
    const movieDir = path.join(seed.libraries.movies.rootPath, 'Blade Runner 2049 (2017)');
    const dummyFile = path.join(movieDir, 'Blade.Runner.2049.2017.1080p.WEB-DL.H264.mkv');
    fs.mkdirSync(movieDir, { recursive: true });
    fs.writeFileSync(dummyFile, Buffer.alloc(128 * 1024, 0x42));

    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: baseURL! };

    try {
      await page.goto(`/library/${seed.libraries.movies.id}`);
      await waitForAppSettled(page);

      // Trigger real disk scan from Library UI
      const scanResponsePromise = page.waitForResponse(
        (res) =>
          res.url().includes(`/api/v1/libraries/${seed.libraries.movies.id}/scan`) &&
          res.request().method() === 'POST',
      );
      await page.getByRole('button', { name: /^Scan$/i }).first().click();
      const scanRes = await scanResponsePromise;
      expect(scanRes.status()).toBe(202);
      const { job_id: jobId } = (await scanRes.json()) as { job_id: string };
      expect(jobId).toBeTruthy();

      // Open Topbar Jobs popover and verify SSE telemetry received the scan job
      const jobsTrigger = page.locator('[data-topbar-jobs-trigger]');
      await jobsTrigger.click();
      const jobsPopover = page.locator('[data-topbar-jobs-popover]');
      await expect(jobsPopover).toBeVisible();
      await expect(jobsPopover.getByText(/Library Scan|Scan/i).first()).toBeVisible({ timeout: 10_000 });
      // Close popover
      await page.keyboard.press('Escape');

      // Wait for background scan job to complete in the backend
      await expect
        .poll(
          async () => {
            const res = await page.request.get(`${baseURL}/api/v1/jobs/${jobId}`);
            if (!res.ok()) return 'unknown';
            const job = (await res.json()) as { state: string };
            return job.state;
          },
          { timeout: 20_000, intervals: [300, 500, 1000] },
        )
        .toBe('succeeded');

      // Open Blade Runner 2049 detail page and verify the scanned file is attached!
      await page.goto(`/media/${seed.media.movie1.mediaItemId}`);
      await waitForAppSettled(page);
      await expect(page.getByText('1 file', { exact: false }).first()).toBeVisible({ timeout: 10_000 });
      await expect(
        page.getByText('Blade.Runner.2049.2017.1080p.WEB-DL.H264.mkv').first(),
      ).toBeVisible();
    } finally {
      // Remove dummy file and re-scan so seeded state remains clean for any subsequent tests
      fs.rmSync(dummyFile, { force: true });
      const rescan = await page.request.post(
        `${baseURL}/api/v1/libraries/${seed.libraries.movies.id}/scan`,
        { headers: csrfHeaders },
      );
      if (rescan.ok()) {
        const { job_id: cleanupJobId } = (await rescan.json()) as { job_id: string };
        await expect
          .poll(
            async () => {
              const r = await page.request.get(`${baseURL}/api/v1/jobs/${cleanupJobId}`);
              if (!r.ok()) return 'unknown';
              return ((await r.json()) as { state: string }).state;
            },
            { timeout: 15_000, intervals: [300, 500] },
          )
          .toBe('succeeded');
      }
    }
  });

  test('Media Detail Watchlist persistence and secondary Version Target create/delete lifecycle', async ({
    page,
    seed,
  }) => {
    await page.goto(`/media/${seed.media.movie1.mediaItemId}`);
    await waitForAppSettled(page);

    // 1. Add to Watchlist -> wait for API persistence -> reload -> verify persisted -> remove from Watchlist
    const addWlBtn = page.getByRole('button', { name: /Add to watchlist/i });
    await expect(addWlBtn).toBeVisible();
    const addWlResPromise = page.waitForResponse(
      (res) => res.url().includes('/api/v1/watchlist') && res.request().method() === 'POST',
    );
    await addWlBtn.click();
    const addWlRes = await addWlResPromise;
    expect(addWlRes.ok()).toBeTruthy();
    await expect(page.getByRole('button', { name: /Remove from watchlist|In Watchlist/i })).toBeVisible({
      timeout: 8_000,
    });

    await page.reload();
    await waitForAppSettled(page);
    const removeWlBtn = page.getByRole('button', { name: /Remove from watchlist|In Watchlist/i });
    await expect(removeWlBtn).toBeVisible();
    const removeWlResPromise = page.waitForResponse(
      (res) => res.url().includes('/api/v1/watchlist/') && res.request().method() === 'DELETE',
    );
    await removeWlBtn.click();
    const removeWlRes = await removeWlResPromise;
    expect(removeWlRes.ok()).toBeTruthy();
    await expect(page.getByRole('button', { name: /Add to watchlist/i })).toBeVisible({ timeout: 8_000 });

    // 2. Add a secondary version target ("4K Test") via VersionTargetFormModal
    await page.getByRole('button', { name: /Add Version/i }).click();
    const addDialog = page.getByRole('dialog');
    await expect(addDialog).toBeVisible();
    await addDialog.locator('input[type="text"]').first().fill('4K Test');
    await addDialog.getByRole('button', { name: /Add Version|Save|Create/i }).last().click();
    await expect(addDialog).toBeHidden({ timeout: 10_000 });

    // Verify new tab appears and select it
    const newVersionTab = page.getByRole('tab', { name: /4K Test/i });
    await expect(newVersionTab).toBeVisible({ timeout: 10_000 });
    await newVersionTab.click();
    await page.waitForTimeout(250);

    // 3. Delete the temporary secondary version cleanly
    await page.getByRole('button', { name: 'More version actions' }).click();
    await page.getByRole('menuitem', { name: /Delete version/i }).click();
    const confirmDialog = page.getByRole('dialog');
    await expect(confirmDialog).toBeVisible();
    await confirmDialog.getByRole('button', { name: /Delete Version/i }).click();
    await expect(confirmDialog).toBeHidden({ timeout: 10_000 });
    await expect(page.getByRole('tab', { name: /4K Test/i })).toHaveCount(0);
  });
});

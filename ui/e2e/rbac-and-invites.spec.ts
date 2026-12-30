/**
 * Multi-role RBAC UI matrix, Invite Link redemption, and Read-Only Safe Mode E2E suite.
 *
 * Verifies real end-to-end browser behavior across:
 * - Viewer role (library.view only): write/admin controls hidden, forbidden routes redirect cleanly
 * - Requester role: Requests/Discover accessible, admin settings gated
 * - Full Invite Link onboarding: Admin creates invite -> incognito browser redeems `/invite/:code` -> scoped session verified
 * - Read-Only Safe Mode: destructive disk actions disabled across DeleteMediaModal & MassEditModal
 */
import type { Browser, Page } from '@playwright/test';
import { expect, test, waitForAppSettled } from './fixtures';

async function createCleanContextAndPage(browser: Browser, baseURL: string) {
  const context = await browser.newContext({
    baseURL,
    viewport: { width: 1440, height: 900 },
    storageState: { cookies: [], origins: [] },
  });
  const page = await context.newPage();
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const api5xx: string[] = [];

  page.on('pageerror', (err) => pageErrors.push(`${err.name}: ${err.message}`));
  page.on('console', (msg) => {
    if (msg.type() === 'error') {
      const text = msg.text();
      if (/EventSource|net::ERR_ABORTED/i.test(text)) return;
      consoleErrors.push(text);
    }
  });
  page.on('response', (res) => {
    if (res.url().includes('/api/v1/') && res.status() >= 500) {
      api5xx.push(`${res.request().method()} ${new URL(res.url()).pathname} -> ${res.status()}`);
    }
  });

  const resetConsoleErrors = () => {
    consoleErrors.length = 0;
  };

  const assertClean = () => {
    expect(pageErrors, `Uncaught pageerror(s):\n${pageErrors.join('\n')}`).toEqual([]);
    expect(consoleErrors, `Console error(s):\n${consoleErrors.join('\n')}`).toEqual([]);
    expect(api5xx, `5xx API error(s):\n${api5xx.join('\n')}`).toEqual([]);
  };

  return { context, page, resetConsoleErrors, assertClean };
}

async function loginViaUi(page: Page, username: string, password: string): Promise<void> {
  await page.goto('/login');
  await waitForAppSettled(page);
  await page.locator('input[autocomplete="username"], input[name="username"], input[type="text"]').first().fill(username);
  await page.locator('input[type="password"]').first().fill(password);
  await page.getByRole('button', { name: /Sign In|Log In/i }).click();
  await expect(page).not.toHaveURL(/\/login/, { timeout: 10_000 });
  await waitForAppSettled(page);
}

async function dismissWhatsNewIfVisible(page: Page): Promise<void> {
  const whatsNew = page.getByRole('dialog', { name: /What's New/i });
  if (await whatsNew.isVisible({ timeout: 2_000 }).catch(() => false)) {
    await whatsNew.getByRole('button', { name: /Close|Got it|Dismiss/i }).first().click();
    await expect(whatsNew).toBeHidden();
  }
}

test.describe('Multi-role RBAC, Invites & Read-Only Safe Mode', () => {
  test('Viewer role sees read-only library UI and is cleanly redirected from admin settings', async ({
    browser,
    baseURL,
    seed,
  }) => {
    const { context, page, resetConsoleErrors, assertClean } = await createCleanContextAndPage(browser, baseURL!);
    try {
      await loginViaUi(page, seed.users.viewer.username, seed.users.viewer.password);
      // Clear expected pre-login unauthenticated GET /api/v1/auth/me 401 console noise
      resetConsoleErrors();
      await dismissWhatsNewIfVisible(page);

      // Sidebar should NOT show Settings link for Viewer
      await expect(page.locator('aside').getByRole('button', { name: /^Settings$/i })).toHaveCount(0);

      // Library browse works, but management buttons (Select, Scan, Add Title) are hidden
      await page.goto(`/library/${seed.libraries.movies.id}`);
      await waitForAppSettled(page);
      await expect(page.getByText('Blade Runner 2049').first()).toBeVisible();
      await expect(page.getByRole('button', { name: /^Select$/i })).toHaveCount(0);
      await expect(page.getByRole('button', { name: /^Scan$/i })).toHaveCount(0);
      await expect(page.getByRole('button', { name: /^Add Title$/i })).toHaveCount(0);

      // Movie detail renders without Edit/Delete controls
      await page.goto(`/media/${seed.media.movie1.mediaItemId}`);
      await waitForAppSettled(page);
      await expect(page.getByRole('heading', { name: /Blade Runner 2049/i })).toBeVisible();
      await expect(page.getByRole('button', { name: /Add Version/i })).toHaveCount(0);

      // Direct navigation to forbidden admin settings routes redirects back to /
      for (const forbidden of ['/settings/libraries', '/settings/retention', '/settings/users', '/settings/system']) {
        await page.goto(forbidden);
        await waitForAppSettled(page);
        await expect(page).toHaveURL(/\/$/);
      }

      assertClean();
    } finally {
      await context.close();
    }
  });

  test('Requester role can access Requests & Discover while staying blocked from admin settings', async ({
    browser,
    baseURL,
    seed,
  }) => {
    const { context, page, resetConsoleErrors, assertClean } = await createCleanContextAndPage(browser, baseURL!);
    try {
      await loginViaUi(page, seed.users.requester.username, seed.users.requester.password);
      resetConsoleErrors();
      await dismissWhatsNewIfVisible(page);

      await page.goto('/requests');
      await waitForAppSettled(page);
      await expect(page).toHaveURL(/\/requests/);

      await page.goto('/discover');
      await waitForAppSettled(page);
      await expect(page).toHaveURL(/\/discover/);

      // Blocked from admin routes
      await page.goto('/settings/users');
      await waitForAppSettled(page);
      await expect(page).toHaveURL(/\/$/);

      assertClean();
    } finally {
      await context.close();
    }
  });

  test('Invite Link full flow: Admin creates invite, incognito user redeems it and gets scoped session', async ({
    page,
    browser,
    baseURL,
    seed,
  }) => {
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: baseURL! };

    // 1. Admin creates a single-use local invite for the Requester role
    const inviteRes = await page.request.post(`${baseURL}/api/v1/invites`, {
      headers: csrfHeaders,
      data: {
        label: 'E2E Invite Test',
        role_id: seed.users.requester.roleId,
        allow_local: true,
        allow_plex: false,
        max_uses: 1,
        expires_in_hours: 24,
      },
    });
    expect(inviteRes.ok(), `create invite failed (${inviteRes.status()}): ${await inviteRes.text()}`).toBeTruthy();
    const createdInvite = (await inviteRes.json()) as { id: string; code: string };
    expect(createdInvite.code).toBeTruthy();

    const invitedUsername = `e2e_invited_${Date.now().toString().slice(-5)}`;
    const invitedPassword = 'InvitedUser!E2E2026';

    const { context, page: guestPage, resetConsoleErrors, assertClean } = await createCleanContextAndPage(browser, baseURL!);
    try {
      // 2. Incognito user visits `/invite/:code`
      await guestPage.goto(`/invite/${encodeURIComponent(createdInvite.code)}`);
      await waitForAppSettled(guestPage);
      await expect(guestPage.getByText(/Requester/i).first()).toBeVisible();

      // 3. Complete local account registration
      await guestPage.locator('input[autocomplete="username"], input[placeholder*="username" i]').first().fill(invitedUsername);
      const pwInputs = guestPage.locator('input[type="password"]');
      await pwInputs.nth(0).fill(invitedPassword);
      if ((await pwInputs.count()) > 1) {
        await pwInputs.nth(1).fill(invitedPassword);
      }
      await guestPage.getByRole('button', { name: /Create Account|Accept Invite|Join/i }).click();

      // 4. Lands authenticated on `/` and is blocked from `/settings/system`
      await expect(guestPage).toHaveURL(/\/$/, { timeout: 10_000 });
      await waitForAppSettled(guestPage);
      resetConsoleErrors();
      await dismissWhatsNewIfVisible(guestPage);

      await guestPage.goto('/settings/system');
      await waitForAppSettled(guestPage);
      await expect(guestPage).toHaveURL(/\/$/);

      assertClean();
    } finally {
      await context.close();
      // Clean up test invited user
      const usersRes = await page.request.get(`${baseURL}/api/v1/iam/users`);
      if (usersRes.ok()) {
        const users = (await usersRes.json()) as Array<{ id: string; username: string }>;
        const match = users.find((u) => u.username === invitedUsername);
        if (match) {
          await page.request.delete(`${baseURL}/api/v1/iam/users/${match.id}`, {
            headers: csrfHeaders,
          });
        }
      }
    }
  });

  test('Read-Only Safe Mode disables destructive disk actions in MassEditModal and DeleteMediaModal', async ({
    page,
    baseURL,
    seed,
  }) => {
    const csrfHeaders = { 'X-Requested-With': 'Marquee', Origin: baseURL! };

    // Fetch current Media Management config and enable read_only_mode
    const cfgRes = await page.request.get(`${baseURL}/api/v1/media-management/config`);
    expect(cfgRes.ok()).toBeTruthy();
    const originalCfg = (await cfgRes.json()) as Record<string, unknown>;

    const enableRes = await page.request.put(`${baseURL}/api/v1/media-management/config`, {
      headers: csrfHeaders,
      data: { ...originalCfg, read_only_mode: true },
    });
    expect(enableRes.ok(), `enable read_only_mode failed: ${await enableRes.text()}`).toBeTruthy();

    try {
      // 1. Library Mass Edit: Organize & Rename must be disabled in Read-Only Safe Mode
      await page.goto(`/library/${seed.libraries.movies.id}`);
      await waitForAppSettled(page);
      await page.getByRole('button', { name: /^Select$/i }).first().click();
      const selectBar = page.locator('[data-select-mode-bar]');
      await selectBar.getByRole('button', { name: /^Select Loaded/i }).click();
      await selectBar.getByRole('button', { name: /^Mass Edit$/i }).click();
      const massDialog = page.getByRole('dialog');
      await expect(massDialog).toBeVisible();
      await expect(massDialog.getByRole('button', { name: /Organize & Rename/i })).toBeDisabled();
      await massDialog.getByRole('button', { name: /Cancel|Close/i }).first().click();

      // 2. Movie Detail Delete modal: file deletion checkbox must be disabled with safe mode note
      await page.goto(`/media/${seed.media.movie1.mediaItemId}`);
      await waitForAppSettled(page);
      await page.getByRole('button', { name: 'Title actions' }).click();
      await page.getByRole('menuitem', { name: /Delete Title/i }).click();
      const delDialog = page.getByRole('dialog');
      await expect(delDialog).toBeVisible();
      await expect(delDialog.getByText(/Disabled in Read-Only Safe Mode/i)).toBeVisible();
      await expect(delDialog.locator('input[type="checkbox"]').first()).toBeDisabled();
      await delDialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
    } finally {
      // Always restore original read_only_mode setting
      await page.request.put(`${baseURL}/api/v1/media-management/config`, {
        headers: csrfHeaders,
        data: originalCfg,
      });
    }
  });
});

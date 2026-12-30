/**
 * Real Docker Compose Auth & Reverse-Proxy Lab E2E Suite (Option B).
 *
 * Exercises live containerized stacks in `docker/auth-test/`:
 *   - `proxy`     : Caddy HTTPS subdomain & `/marquee` subpath, Nginx HTTP + SSE,
 *                   simulated Forward-Auth, and pinned-IP `TRUSTED_PROXIES` spoofing block.
 *   - `authelia`  : Real `authelia/authelia:4.39` + Caddy HTTPS for both
 *                   RS256/PKCE OIDC login (`viewer`) and Forward-Auth (`admin`).
 *   - `authentik` : Real Authentik (`postgres` + `server` + `worker`) + Caddy HTTPS for
 *                   OIDC login and Embedded Outpost Forward-Auth (`akadmin`).
 *
 * Select which lab(s) to run with `MARQUEE_DOCKER_LAB=proxy|authelia|authentik|all` (default: `all`).
 */
import type { Browser, Page } from '@playwright/test';
import { expect, test } from '@playwright/test';

const LAB_FILTER = (process.env.MARQUEE_DOCKER_LAB || 'all').toLowerCase();
const shouldRun = (lab: 'proxy' | 'authelia' | 'authentik') =>
  LAB_FILTER === 'all' || LAB_FILTER.split(',').includes(lab);

const LAB_DOMAIN = process.env.LAB_DOMAIN || '127.0.0.1.nip.io';
const AUTHENTIK_TOKEN =
  process.env.AUTHENTIK_BOOTSTRAP_TOKEN || 'marquee-e2e-authentik-bootstrap-token-2026';

async function waitForSettled(page: Page): Promise<void> {
  await page.waitForLoadState('domcontentloaded');
  await page.waitForTimeout(450);
  const loading = page.getByText(/^Loading\b/i).first();
  if (await loading.isVisible().catch(() => false)) {
    await loading.waitFor({ state: 'hidden', timeout: 10_000 }).catch(() => {});
  }
}

async function dismissWhatsNew(page: Page): Promise<void> {
  const dlg = page.getByRole('dialog', { name: /What's New/i });
  if (await dlg.isVisible({ timeout: 2_500 }).catch(() => false)) {
    await dlg.getByRole('button', { name: /Close|Got it|Dismiss/i }).first().click();
    await expect(dlg).toBeHidden();
  }
}

interface BrowserApiResult {
  status: number;
  ok: boolean;
  bodyText: string;
  json: unknown;
}

/**
 * Perform a same-origin API call inside Chromium so `--host-resolver-rules`,
 * `ignoreHTTPSErrors`, `Origin`, and `HttpOnly` session cookies all behave
 * identically to a real browser user.
 */
async function browserApi(
  page: Page,
  path: string,
  init?: { method?: string; body?: unknown; headers?: Record<string, string> },
): Promise<BrowserApiResult> {
  return page.evaluate(
    async ({ reqPath, method, body, extraHeaders }) => {
      const headers: Record<string, string> = {
        'X-Requested-With': 'Marquee',
        ...extraHeaders,
      };
      if (body !== undefined) {
        headers['Content-Type'] = 'application/json';
      }
      const res = await fetch(reqPath, {
        method,
        credentials: 'include',
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
      });
      const bodyText = await res.text();
      let json: unknown = null;
      try {
        json = JSON.parse(bodyText);
      } catch {
        // non-JSON response
      }
      return { status: res.status, ok: res.ok, bodyText, json };
    },
    {
      reqPath: path,
      method: init?.method ?? 'GET',
      body: init?.body,
      extraHeaders: init?.headers ?? {},
    },
  );
}

/**
 * Wait until a Marquee instance behind Caddy/Nginx responds on `/api/v1/health`
 * (or `<prefix>/api/v1/health`) and bootstrap or sign in as the local admin.
 */
async function ensureAdminSignedIn(
  page: Page,
  originBase: string,
  apiPrefix: string,
  username: string,
  password: string,
): Promise<void> {
  await expect
    .poll(
      async () => {
        try {
          await page.goto(`${originBase}${apiPrefix}/login`, {
            waitUntil: 'domcontentloaded',
            timeout: 10_000,
          });
          const health = await browserApi(page, `${apiPrefix}/api/v1/health`);
          return health.status;
        } catch {
          return 0;
        }
      },
      { timeout: 60_000, intervals: [1_000, 2_000] },
    )
    .toBe(200);

  const setup = await browserApi(page, `${apiPrefix}/api/v1/auth/setup`, {
    method: 'POST',
    body: {
      username,
      email: `${username}@marquee.lab`,
      password,
    },
  });
  if (!setup.ok) {
    // Already bootstrapped on a warm volume -> sign in instead
    const login = await browserApi(page, `${apiPrefix}/api/v1/auth/login`, {
      method: 'POST',
      body: { username, password },
    });
    expect(
      login.ok,
      `Admin login failed (${login.status}) after setup (${setup.status}): ${login.bodyText}`,
    ).toBeTruthy();
  }

  const me = await browserApi(page, `${apiPrefix}/api/v1/auth/me`);
  expect(me.ok, `/auth/me failed: ${me.bodyText}`).toBeTruthy();
}

async function openFreshContext(browser: Browser) {
  const context = await browser.newContext({
    ignoreHTTPSErrors: true,
    serviceWorkers: 'block',
    viewport: { width: 1440, height: 900 },
    storageState: { cookies: [], origins: [] },
  });
  const page = await context.newPage();
  const pageErrors: string[] = [];
  const api5xx: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(`${err.name}: ${err.message}`));
  page.on('response', (res) => {
    const u = new URL(res.url());
    if (u.pathname.includes('/api/v1/') && res.status() >= 500) {
      api5xx.push(`${res.request().method()} ${u.pathname} -> ${res.status()}`);
    }
  });
  const assertClean = (allowed5xxPaths: string[] = []) => {
    expect(pageErrors, `Uncaught pageerror(s):\n${pageErrors.join('\n')}`).toEqual([]);
    const unexpected5xx = api5xx.filter(
      (entry) => !allowed5xxPaths.some((allowed) => entry.includes(allowed)),
    );
    expect(unexpected5xx, `5xx API error(s):\n${unexpected5xx.join('\n')}`).toEqual([]);
  };
  return { context, page, assertClean };
}

/**
 * Complete Authentik's multi-step web login flow (two-step identification ->
 * password stage in Authentik 2025/2026).
 */
async function completeAuthentikLogin(page: Page, username: string, password: string): Promise<void> {
  const userInput = page.locator('input[name="uidField"]').first();
  await expect(userInput).toBeVisible({ timeout: 30_000 });
  await userInput.fill(username);

  // Authentik renders a hidden password input on the identification stage for
  // browser autofill; check for a visible password prompt by placeholder/label.
  const passPrompt = page.getByPlaceholder(/enter your password/i).first();
  if (!(await passPrompt.isVisible().catch(() => false))) {
    await page.getByRole('button', { name: /^Continue$|^Log in$/i }).first().click();
    await expect(passPrompt).toBeVisible({ timeout: 15_000 });
  }
  await passPrompt.fill(password);
  await page.getByRole('button', { name: /^Continue$|^Log in$/i }).first().click();

  // If Authentik shows an explicit consent screen ("Continue"), approve it.
  await page.waitForTimeout(500);
  if (page.url().includes('/if/flow/')) {
    const consentBtn = page.getByRole('button', { name: /^Continue$/i }).first();
    if (await consentBtn.isVisible({ timeout: 2_000 }).catch(() => false)) {
      await consentBtn.click();
    }
  }
}

// =============================================================================
// LAB 1: docker/auth-test/proxy (Caddy HTTPS + Nginx HTTP + Subpath + Spoofing)
// =============================================================================
test.describe.serial('Docker Lab 1: Caddy + Nginx Reverse Proxy, Subpath & TRUSTED_PROXIES Spoofing', () => {
  test.skip(!shouldRun('proxy'), 'Skipped via MARQUEE_DOCKER_LAB');

  const CADDY_ROOT = `https://marquee.${LAB_DOMAIN}:8445`;
  const CADDY_SUBPATH_ORIGIN = `https://subpath.${LAB_DOMAIN}:8445`;
  const CADDY_SIM_FA = `https://sim-fa.${LAB_DOMAIN}:8445`;
  const NGINX_ORIGIN = 'http://127.0.0.1:8085';
  const DIRECT_UNTRUSTED = 'http://127.0.0.1:9900';

  const ADMIN_USER = 'labadmin';
  const ADMIN_PASS = 'LabAdmin!Docker2026';

  test('Caddy HTTPS root, pinned-IP TRUSTED_PROXIES 403 spoofing guard, Caddy sim-fa & Nginx HTTP + SSE', async ({
    browser,
  }) => {
    // 1. Bootstrap marquee-root via Caddy HTTPS & verify live SSE
    const adminRun = await openFreshContext(browser);
    try {
      let sawSse = false;
      adminRun.page.on('response', (res) => {
        if (new URL(res.url()).pathname === '/api/v1/events' && res.status() === 200) {
          sawSse = true;
        }
      });

      await ensureAdminSignedIn(adminRun.page, CADDY_ROOT, '', ADMIN_USER, ADMIN_PASS);

      // Enable Forward-Auth (authelia preset) for sim-fa + spoofing test
      const putFa = await browserApi(adminRun.page, '/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          forward_auth: {
            enabled: true,
            preset: 'authelia',
            user_header: 'Remote-User',
            email_header: 'Remote-Email',
            groups_header: 'Remote-Groups',
            group_delimiter: ',',
            group_role_map: {
              'marquee-admins': 'Admin',
              'marquee-users': 'Viewer',
            },
            default_role: 'Viewer',
            auto_provision: true,
          },
        },
      });
      expect(putFa.ok, `Enable Forward-Auth failed: ${putFa.bodyText}`).toBeTruthy();

      // Reload root app and verify live SSE connects over Caddy HTTPS
      await adminRun.page.goto(`${CADDY_ROOT}/`);
      await waitForSettled(adminRun.page);
      await dismissWhatsNew(adminRun.page);
      await expect.poll(() => sawSse, { timeout: 10_000 }).toBe(true);
      adminRun.assertClean();
    } finally {
      await adminRun.context.close();
    }

    // 2. Direct untrusted port (http://127.0.0.1:9900 -> gateway 172.30.0.1) MUST reject forged headers with 403
    const spoofRes = await fetch(`${DIRECT_UNTRUSTED}/api/v1/auth/forward`, {
      method: 'POST',
      headers: {
        'X-Requested-With': 'Marquee',
        'Remote-User': 'spoofed-admin',
        'Remote-Email': 'spoof@evil.invalid',
        'Remote-Groups': 'marquee-admins',
      },
      signal: AbortSignal.timeout(10_000),
    });
    expect(
      spoofRes.status,
      `Expected 403 for forged headers on untrusted direct port 9900, got ${spoofRes.status}: ${await spoofRes.text()}`,
    ).toBe(403);

    // 3. Caddy Simulated Forward-Auth (pinned IP 172.30.0.10 -> trusted) auto-signs in sim-admin as Admin
    const simFaRun = await openFreshContext(browser);
    try {
      await simFaRun.page.goto(`${CADDY_SIM_FA}/login`);
      await expect(simFaRun.page).toHaveURL(new RegExp(`^${CADDY_SIM_FA.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/?$`));
      await waitForSettled(simFaRun.page);
      await dismissWhatsNew(simFaRun.page);

      await expect(simFaRun.page.getByRole('button', { name: 'sim-admin' })).toBeVisible();
      const rolesCheck = await browserApi(simFaRun.page, '/api/v1/iam/roles');
      expect(rolesCheck.status, `sim-admin should have Admin role: ${rolesCheck.bodyText}`).toBe(200);
      simFaRun.assertClean();
    } finally {
      await simFaRun.context.close();
    }

    // 4. Nginx HTTP proxy (pinned IP 172.30.0.11 -> root `/`) serves SPA + SSE cleanly
    const nginxRun = await openFreshContext(browser);
    try {
      let sawNginxSse = false;
      nginxRun.page.on('response', (res) => {
        if (new URL(res.url()).pathname === '/api/v1/events' && res.status() === 200) {
          sawNginxSse = true;
        }
      });

      await nginxRun.page.goto(`${NGINX_ORIGIN}/login`);
      await waitForSettled(nginxRun.page);
      await nginxRun.page.locator('input[autocomplete="username"]').fill(ADMIN_USER);
      await nginxRun.page.locator('input[type="password"]').fill(ADMIN_PASS);
      await nginxRun.page.getByRole('button', { name: 'Sign In', exact: true }).click();

      await expect(nginxRun.page).toHaveURL(`${NGINX_ORIGIN}/`, { timeout: 15_000 });
      await waitForSettled(nginxRun.page);
      await dismissWhatsNew(nginxRun.page);
      await expect.poll(() => sawNginxSse, { timeout: 10_000 }).toBe(true);
      nginxRun.assertClean();
    } finally {
      await nginxRun.context.close();
    }
  });

  test('Caddy HTTPS & Nginx HTTP `/marquee` subpath preserve prefix with zero root API leaks', async ({
    browser,
  }) => {
    const subRun = await openFreshContext(browser);
    try {
      const leakedRootApi: string[] = [];
      let sawSubpathSse = false;
      subRun.page.on('response', (res) => {
        const u = new URL(res.url());
        if (u.pathname.startsWith('/api/v1/')) {
          leakedRootApi.push(`${res.request().method()} ${u.pathname}`);
        }
        if (u.pathname === '/marquee/api/v1/events' && res.status() === 200) {
          sawSubpathSse = true;
        }
      });

      // Verify `/` redirects to `/marquee` on Caddy subpath host
      await subRun.page.goto(`${CADDY_SUBPATH_ORIGIN}/`);
      await expect(subRun.page).toHaveURL(/\/marquee/);

      await ensureAdminSignedIn(subRun.page, CADDY_SUBPATH_ORIGIN, '/marquee', ADMIN_USER, ADMIN_PASS);

      await subRun.page.goto(`${CADDY_SUBPATH_ORIGIN}/marquee/settings/libraries`);
      await waitForSettled(subRun.page);
      await dismissWhatsNew(subRun.page);
      await expect(subRun.page).toHaveURL(`${CADDY_SUBPATH_ORIGIN}/marquee/settings/libraries`);
      await expect(subRun.page.getByRole('button', { name: /Add Library/i })).toBeVisible();
      await expect.poll(() => sawSubpathSse, { timeout: 10_000 }).toBe(true);

      // Hard reload on subpath stays on /marquee/settings/libraries
      await subRun.page.reload();
      await waitForSettled(subRun.page);
      await expect(subRun.page).toHaveURL(`${CADDY_SUBPATH_ORIGIN}/marquee/settings/libraries`);

      expect(leakedRootApi, `Leaked root API calls:\n${leakedRootApi.join('\n')}`).toEqual([]);
      subRun.assertClean();
    } finally {
      await subRun.context.close();
    }

    // Verify Nginx HTTP `/marquee` subpath forwards cleanly without stripping prefix
    const nginxSub = await openFreshContext(browser);
    try {
      await nginxSub.page.goto(`${NGINX_ORIGIN}/marquee/login`);
      await waitForSettled(nginxSub.page);
      const health = await browserApi(nginxSub.page, '/marquee/api/v1/health');
      expect(health.status).toBe(200);
      nginxSub.assertClean();
    } finally {
      await nginxSub.context.close();
    }
  });
});

// =============================================================================
// LAB 2: docker/auth-test/authelia (Real Authelia 4.39 + Caddy HTTPS)
// =============================================================================
test.describe.serial('Docker Lab 2: Real Authelia 4.39 (RS256/PKCE OIDC + Forward-Auth via Caddy)', () => {
  test.skip(!shouldRun('authelia'), 'Skipped via MARQUEE_DOCKER_LAB');

  const AUTHELIA_ISSUER = `https://auth.${LAB_DOMAIN}:8443`;
  const MARQUEE_OIDC = `https://marquee.${LAB_DOMAIN}:8443`;
  const MARQUEE_FA = `https://marquee-fa.${LAB_DOMAIN}:8443`;
  const ADMIN_USER = 'localadmin';
  const ADMIN_PASS = 'LocalAdmin!Authelia2026';

  test('Configure real Authelia OIDC (self-signed TLS fail-closed -> allow_insecure_tls) & Forward-Auth', async ({
    browser,
  }) => {
    const setupRun = await openFreshContext(browser);
    try {
      // Wait for Authelia OIDC discovery endpoint to come up behind Caddy
      await expect
        .poll(
          async () => {
            try {
              await setupRun.page.goto(`${AUTHELIA_ISSUER}/.well-known/openid-configuration`, {
                waitUntil: 'domcontentloaded',
                timeout: 10_000,
              });
              const txt = await setupRun.page.locator('body').innerText();
              return txt.includes('authorization_endpoint');
            } catch {
              return false;
            }
          },
          { timeout: 60_000, intervals: [1_000, 2_000] },
        )
        .toBe(true);

      await ensureAdminSignedIn(setupRun.page, MARQUEE_OIDC, '', ADMIN_USER, ADMIN_PASS);

      // 1. Verify strict TLS rejects Caddy's internal self-signed cert
      const strictTest = await browserApi(setupRun.page, '/api/v1/settings/auth/oidc/test', {
        method: 'POST',
        body: {
          issuer_url: AUTHELIA_ISSUER,
          allow_insecure_tls: false,
        },
      });
      expect(
        strictTest.ok,
        `Expected OIDC test to fail closed with allow_insecure_tls=false, got ${strictTest.status}: ${strictTest.bodyText}`,
      ).toBeFalsy();

      // 2. Verify allow_insecure_tls=true succeeds against real Authelia discovery + JWKS
      const insecureTest = await browserApi(setupRun.page, '/api/v1/settings/auth/oidc/test', {
        method: 'POST',
        body: {
          issuer_url: AUTHELIA_ISSUER,
          allow_insecure_tls: true,
        },
      });
      expect(
        insecureTest.ok,
        `OIDC test failed with allow_insecure_tls=true (${insecureTest.status}): ${insecureTest.bodyText}`,
      ).toBeTruthy();

      // 3. Save both OIDC and Forward-Auth settings
      const saveAuth = await browserApi(setupRun.page, '/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          oidc: {
            enabled: true,
            display_name: 'Authelia',
            issuer_url: AUTHELIA_ISSUER,
            client_id: 'marquee',
            scopes: 'openid profile email groups',
            group_claim: 'groups',
            group_role_map: {
              'marquee-admins': 'Admin',
              'marquee-users': 'Viewer',
            },
            default_role: 'Viewer',
            auto_provision: true,
            allow_insecure_tls: true,
          },
          oidc_client_secret: 'marquee-oidc-secret',
          forward_auth: {
            enabled: true,
            preset: 'authelia',
            user_header: 'Remote-User',
            email_header: 'Remote-Email',
            groups_header: 'Remote-Groups',
            group_delimiter: ',',
            group_role_map: {
              'marquee-admins': 'Admin',
              'marquee-users': 'Viewer',
            },
            default_role: 'Viewer',
            auto_provision: true,
          },
        },
      });
      expect(saveAuth.ok, `Save Authelia auth settings failed: ${saveAuth.bodyText}`).toBeTruthy();
      // The intentional allow_insecure_tls=false negative check returns 503 on /oidc/test.
      setupRun.assertClean(['POST /api/v1/settings/auth/oidc/test -> 503']);
    } finally {
      await setupRun.context.close();
    }
  });

  test('Real Authelia 4.39 OIDC + PKCE login as `viewer` maps `marquee-users` -> Viewer & preserves redirect', async ({
    browser,
  }) => {
    const viewerRun = await openFreshContext(browser);
    try {
      await viewerRun.page.goto(`${MARQUEE_OIDC}/calendar`);
      await waitForSettled(viewerRun.page);
      await expect(viewerRun.page).toHaveURL(/\/login\?redirect=/);

      await viewerRun.page.getByRole('button', { name: /Sign in with Authelia/i }).click();

      // Lands on real Authelia 4.39 portal
      await expect(viewerRun.page).toHaveURL(new RegExp(`^https://auth\\.`));
      await viewerRun.page.locator('#username-textfield').fill('viewer');
      await viewerRun.page.locator('#password-textfield').fill('marquee123');
      await viewerRun.page.locator('#sign-in-button').click();

      // Authelia redirects back to Marquee /auth/oidc/callback -> /calendar
      await expect(viewerRun.page).toHaveURL(`${MARQUEE_OIDC}/calendar`, { timeout: 25_000 });
      await waitForSettled(viewerRun.page);
      await dismissWhatsNew(viewerRun.page);

      await expect(viewerRun.page.getByRole('button', { name: 'viewer' })).toBeVisible();
      const me = await browserApi(viewerRun.page, '/api/v1/auth/me');
      expect(me.status).toBe(200);
      expect((me.json as { username: string }).username).toBe('viewer');

      // Viewer role must not access Admin IAM routes
      const roles = await browserApi(viewerRun.page, '/api/v1/iam/roles');
      expect(roles.status).toBe(403);
      viewerRun.assertClean();
    } finally {
      await viewerRun.context.close();
    }
  });

  test('Real Authelia 4.39 Caddy Forward-Auth login as `admin` maps `marquee-admins` -> Admin', async ({
    browser,
  }) => {
    const faRun = await openFreshContext(browser);
    try {
      await faRun.page.goto(`${MARQUEE_FA}/`);

      // Caddy forward_auth intercepts and redirects to Authelia portal
      await expect(faRun.page).toHaveURL(new RegExp(`^https://auth\\.`));
      await faRun.page.locator('#username-textfield').fill('admin');
      await faRun.page.locator('#password-textfield').fill('marquee123');
      await faRun.page.locator('#sign-in-button').click();

      // Authelia redirects back to marquee-fa -> Marquee auto-signs in via Remote-User/Remote-Groups
      await expect(faRun.page).toHaveURL(
        new RegExp(`^${MARQUEE_FA.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/?$`),
        { timeout: 25_000 },
      );
      await waitForSettled(faRun.page);
      await dismissWhatsNew(faRun.page);

      await expect(faRun.page.getByRole('button', { name: 'admin' })).toBeVisible();
      const roles = await browserApi(faRun.page, '/api/v1/iam/roles');
      expect(roles.status, `Authelia Forward-Auth admin should get 200 on /iam/roles`).toBe(200);
      faRun.assertClean();
    } finally {
      await faRun.context.close();
    }
  });
});

// =============================================================================
// LAB 3: docker/auth-test/authentik (Real Authentik + Embedded Outpost + Caddy)
// =============================================================================
test.describe.serial('Docker Lab 3: Real Authentik (OIDC + Embedded Outpost Forward-Auth via Caddy)', () => {
  test.skip(!shouldRun('authentik'), 'Skipped via MARQUEE_DOCKER_LAB');

  const AUTHENTIK_BASE = `https://auth.${LAB_DOMAIN}:8444`;
  const MARQUEE_OIDC = `https://marquee.${LAB_DOMAIN}:8444`;
  const MARQUEE_FA = `https://marquee-fa.${LAB_DOMAIN}:8444`;
  const ADMIN_USER = 'localadmin';
  const ADMIN_PASS = 'LocalAdmin!Authentik2026';

  test('Provision real Authentik OIDC + Proxy providers via API, then verify OIDC & Forward-Auth browser logins', async ({
    browser,
  }) => {
    let oidcClientId = '';
    let oidcClientSecret = '';
    let oidcIssuerUrl = '';

    // 1. Wait for Authentik API to become ready and provision OIDC + Proxy providers
    const akCtx = await openFreshContext(browser);
    try {
      const akHeaders = { Authorization: `Bearer ${AUTHENTIK_TOKEN}` };

      await expect
        .poll(
          async () => {
            try {
              await akCtx.page.goto(`${AUTHENTIK_BASE}/api/v3/root/config/`, {
                waitUntil: 'domcontentloaded',
                timeout: 10_000,
              });
              const res = await browserApi(akCtx.page, '/api/v3/core/users/me/', {
                headers: akHeaders,
              });
              return res.status;
            } catch {
              return 0;
            }
          },
          { timeout: 180_000, intervals: [3_000, 5_000] },
        )
        .toBe(200);

      // Look up default flows, signing key, and OIDC scope property mappings
      const flowsRes = await browserApi(akCtx.page, '/api/v3/flows/instances/?page_size=50', {
        headers: akHeaders,
      });
      expect(flowsRes.ok, `List Authentik flows failed: ${flowsRes.bodyText}`).toBeTruthy();
      const flows = (flowsRes.json as { results: Array<{ pk: string; slug: string; designation: string }> })
        .results;
      const authzFlow =
        flows.find((f) => f.slug === 'default-provider-authorization-implicit-consent') ??
        flows.find((f) => f.designation === 'authorization');
      const invalidationFlow =
        flows.find((f) => f.slug === 'default-provider-invalidation-flow') ??
        flows.find((f) => f.designation === 'invalidation');
      expect(authzFlow, 'Missing Authentik authorization flow').toBeTruthy();
      expect(invalidationFlow, 'Missing Authentik invalidation flow').toBeTruthy();

      const certsRes = await browserApi(akCtx.page, '/api/v3/crypto/certificatekeypairs/?page_size=20', {
        headers: akHeaders,
      });
      expect(certsRes.ok).toBeTruthy();
      const signingCert = (certsRes.json as { results: Array<{ pk: string; name: string }> }).results[0];
      expect(signingCert, 'Missing Authentik signing certificate').toBeTruthy();

      const mappingsRes = await browserApi(
        akCtx.page,
        '/api/v3/propertymappings/provider/scope/?page_size=50',
        { headers: akHeaders },
      );
      expect(mappingsRes.ok).toBeTruthy();
      const scopeMappings = (
        mappingsRes.json as { results: Array<{ pk: string; scope_name: string }> }
      ).results
        .filter((m) => ['openid', 'email', 'profile'].includes(m.scope_name))
        .map((m) => m.pk);

      // Create (or reuse on warm volume) OAuth2/OIDC Provider + Application (`marquee-oidc`)
      const existingOauthRes = await browserApi(
        akCtx.page,
        '/api/v3/providers/oauth2/?search=marquee-oidc-provider',
        { headers: akHeaders },
      );
      let oidcProv = (
        existingOauthRes.json as {
          results?: Array<{ pk: number; name: string; client_id: string; client_secret: string }>;
        }
      )?.results?.find((p) => p.name === 'marquee-oidc-provider');

      if (!oidcProv) {
        const oidcProvRes = await browserApi(akCtx.page, '/api/v3/providers/oauth2/', {
          method: 'POST',
          headers: akHeaders,
          body: {
            name: 'marquee-oidc-provider',
            authorization_flow: authzFlow!.pk,
            invalidation_flow: invalidationFlow!.pk,
            client_type: 'confidential',
            grant_types: ['authorization_code'],
            redirect_uris: [
              {
                matching_mode: 'strict',
                url: `${MARQUEE_OIDC}/auth/oidc/callback`,
              },
            ],
            signing_key: signingCert.pk,
            property_mappings: scopeMappings,
            include_claims_in_id_token: true,
          },
        });
        expect(
          oidcProvRes.ok,
          `Create Authentik OAuth2 provider failed (${oidcProvRes.status}): ${oidcProvRes.bodyText}`,
        ).toBeTruthy();
        oidcProv = oidcProvRes.json as {
          pk: number;
          name: string;
          client_id: string;
          client_secret: string;
        };
      } else {
        const patchOidc = await browserApi(akCtx.page, `/api/v3/providers/oauth2/${oidcProv.pk}/`, {
          method: 'PATCH',
          headers: akHeaders,
          body: {
            grant_types: ['authorization_code'],
          },
        });
        expect(
          patchOidc.ok,
          `Patch Authentik OAuth2 provider failed (${patchOidc.status}): ${patchOidc.bodyText}`,
        ).toBeTruthy();
      }
      oidcClientId = oidcProv.client_id;
      oidcClientSecret = oidcProv.client_secret;

      const existingOidcApp = await browserApi(akCtx.page, '/api/v3/core/applications/marquee-oidc/', {
        headers: akHeaders,
      });
      if (!existingOidcApp.ok) {
        const oidcAppRes = await browserApi(akCtx.page, '/api/v3/core/applications/', {
          method: 'POST',
          headers: akHeaders,
          body: {
            name: 'Marquee OIDC',
            slug: 'marquee-oidc',
            provider: oidcProv.pk,
          },
        });
        expect(
          oidcAppRes.ok,
          `Create Authentik OIDC app failed (${oidcAppRes.status}): ${oidcAppRes.bodyText}`,
        ).toBeTruthy();
      }
      oidcIssuerUrl = `${AUTHENTIK_BASE}/application/o/marquee-oidc/`;

      // Create (or reuse) Proxy Provider (forward_single) + Application (`marquee-fa`) & bind to Embedded Outpost
      const existingProxyRes = await browserApi(
        akCtx.page,
        '/api/v3/providers/proxy/?search=marquee-fa-provider',
        { headers: akHeaders },
      );
      let proxyProv = (
        existingProxyRes.json as { results?: Array<{ pk: number; name: string }> }
      )?.results?.find((p) => p.name === 'marquee-fa-provider');

      if (!proxyProv) {
        const proxyProvRes = await browserApi(akCtx.page, '/api/v3/providers/proxy/', {
          method: 'POST',
          headers: akHeaders,
          body: {
            name: 'marquee-fa-provider',
            authorization_flow: authzFlow!.pk,
            invalidation_flow: invalidationFlow!.pk,
            mode: 'forward_single',
            external_host: MARQUEE_FA,
          },
        });
        expect(
          proxyProvRes.ok,
          `Create Authentik Proxy provider failed (${proxyProvRes.status}): ${proxyProvRes.bodyText}`,
        ).toBeTruthy();
        proxyProv = proxyProvRes.json as { pk: number; name: string };
      }

      const existingProxyApp = await browserApi(akCtx.page, '/api/v3/core/applications/marquee-fa/', {
        headers: akHeaders,
      });
      if (!existingProxyApp.ok) {
        const proxyAppRes = await browserApi(akCtx.page, '/api/v3/core/applications/', {
          method: 'POST',
          headers: akHeaders,
          body: {
            name: 'Marquee Forward-Auth',
            slug: 'marquee-fa',
            provider: proxyProv.pk,
          },
        });
        expect(
          proxyAppRes.ok,
          `Create Authentik Forward-Auth app failed (${proxyAppRes.status}): ${proxyAppRes.bodyText}`,
        ).toBeTruthy();
      }

      const outpostsRes = await browserApi(akCtx.page, '/api/v3/outposts/instances/?page_size=20', {
        headers: akHeaders,
      });
      expect(outpostsRes.ok).toBeTruthy();
      const embedded = (
        outpostsRes.json as { results: Array<{ pk: string; name: string; providers: number[] }> }
      ).results.find((o) => o.name.toLowerCase().includes('embedded'));
      expect(embedded, 'Missing authentik Embedded Outpost').toBeTruthy();

      const patchOutpost = await browserApi(
        akCtx.page,
        `/api/v3/outposts/instances/${embedded!.pk}/`,
        {
          method: 'PATCH',
          headers: akHeaders,
          body: {
            providers: [...new Set([...embedded!.providers, proxyProv.pk])],
          },
        },
      );
      expect(
        patchOutpost.ok,
        `Bind Proxy provider to Embedded Outpost failed (${patchOutpost.status}): ${patchOutpost.bodyText}`,
      ).toBeTruthy();
    } finally {
      await akCtx.context.close();
    }

    // 2. Bootstrap Marquee & configure Authentik OIDC + Forward-Auth
    const mSetup = await openFreshContext(browser);
    try {
      await ensureAdminSignedIn(mSetup.page, MARQUEE_OIDC, '', ADMIN_USER, ADMIN_PASS);

      const testOidc = await browserApi(mSetup.page, '/api/v1/settings/auth/oidc/test', {
        method: 'POST',
        body: {
          issuer_url: oidcIssuerUrl,
          allow_insecure_tls: true,
        },
      });
      expect(
        testOidc.ok,
        `Authentik OIDC discovery test failed (${testOidc.status}): ${testOidc.bodyText}`,
      ).toBeTruthy();

      const saveAuth = await browserApi(mSetup.page, '/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          oidc: {
            enabled: true,
            display_name: 'Authentik',
            issuer_url: oidcIssuerUrl,
            client_id: oidcClientId,
            scopes: 'openid profile email',
            group_claim: 'groups',
            group_role_map: {
              'authentik Admins': 'Admin',
            },
            default_role: 'Viewer',
            auto_provision: true,
            allow_insecure_tls: true,
          },
          oidc_client_secret: oidcClientSecret,
          forward_auth: {
            enabled: true,
            preset: 'authentik',
            user_header: 'X-authentik-username',
            email_header: 'X-authentik-email',
            groups_header: 'X-authentik-groups',
            group_delimiter: '|',
            group_role_map: {
              'authentik Admins': 'Admin',
            },
            default_role: 'Viewer',
            auto_provision: true,
          },
        },
      });
      expect(saveAuth.ok, `Save Authentik auth settings failed: ${saveAuth.bodyText}`).toBeTruthy();
      mSetup.assertClean();
    } finally {
      await mSetup.context.close();
    }

    // 3. Real Authentik OIDC browser login as `akadmin`
    const oidcRun = await openFreshContext(browser);
    try {
      await oidcRun.page.goto(`${MARQUEE_OIDC}/login`);
      await waitForSettled(oidcRun.page);
      await oidcRun.page.getByRole('button', { name: /Sign in with Authentik/i }).click();

      await expect(oidcRun.page).toHaveURL(new RegExp(`^https://auth\\.`));
      await completeAuthentikLogin(oidcRun.page, 'akadmin', 'marquee123');

      await expect(oidcRun.page).toHaveURL(
        new RegExp(`^${MARQUEE_OIDC.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/?$`),
        { timeout: 30_000 },
      );
      await waitForSettled(oidcRun.page);
      await dismissWhatsNew(oidcRun.page);

      await expect(oidcRun.page.getByRole('button', { name: 'akadmin' })).toBeVisible();
      const roles = await browserApi(oidcRun.page, '/api/v1/iam/roles');
      expect(roles.status, `Authentik OIDC akadmin should have Admin role`).toBe(200);
      oidcRun.assertClean();
    } finally {
      await oidcRun.context.close();
    }

    // 4. Real Authentik Embedded Outpost Forward-Auth browser login as `akadmin`
    // Allow Embedded Outpost a brief moment to reload its provider config after PATCH
    const faRun = await openFreshContext(browser);
    try {
      await expect
        .poll(
          async () => {
            await faRun.page.goto(`${MARQUEE_FA}/`, { waitUntil: 'domcontentloaded' });
            return faRun.page.url();
          },
          { timeout: 30_000, intervals: [2_000, 3_000] },
        )
        .toMatch(/^https:\/\/auth\.|outpost\.goauthentik\.io/);

      await completeAuthentikLogin(faRun.page, 'akadmin', 'marquee123');

      await expect(faRun.page).toHaveURL(
        new RegExp(`^${MARQUEE_FA.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/?$`),
        { timeout: 30_000 },
      );
      await waitForSettled(faRun.page);
      await dismissWhatsNew(faRun.page);

      await expect(faRun.page.getByRole('button', { name: 'akadmin' })).toBeVisible();
      const roles = await browserApi(faRun.page, '/api/v1/iam/roles');
      expect(roles.status, `Authentik Forward-Auth akadmin should have Admin role`).toBe(200);
      faRun.assertClean();
    } finally {
      await faRun.context.close();
    }
  });
});

/**
 * End-to-end browser verification of Reverse Proxy subpath routing (`/marquee`),
 * SSO / OIDC (real RS256 JWKS + PKCE S256 + callback + group-to-role mapping),
 * Forward-Auth (Authelia/Authentik presets + `TRUSTED_PROXIES` spoofing guard),
 * and Jellyfin external credentials login against an isolated `marquee serve`
 * serving the embedded production UI bundle.
 */
import type { Browser, Page } from '@playwright/test';
import { expect, test as base } from '@playwright/test';
import {
  spawnIsolatedMarquee,
  startMockJellyfinServer,
  startMockOidcIdp,
  startReverseProxy,
  type IsolatedMarqueeHandle,
  type ReverseProxyHandle,
} from './mock-auth-servers';

// Use standalone Playwright `test` (we spin up our own isolated subpath-proxied marquee instance).
const test = base;

async function waitForSubpathSettled(page: Page): Promise<void> {
  await page.waitForLoadState('domcontentloaded');
  await page.waitForTimeout(450);
  const loading = page.getByText(/^Loading\b/i).first();
  if (await loading.isVisible().catch(() => false)) {
    await loading.waitFor({ state: 'hidden', timeout: 8_000 }).catch(() => {});
  }
}

async function dismissWhatsNew(page: Page): Promise<void> {
  const dlg = page.getByRole('dialog', { name: /What's New/i });
  if (await dlg.isVisible({ timeout: 2_000 }).catch(() => false)) {
    await dlg.getByRole('button', { name: /Close|Got it|Dismiss/i }).first().click();
    await expect(dlg).toBeHidden();
  }
}

async function openIncognitoPage(browser: Browser) {
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    storageState: { cookies: [], origins: [] },
  });
  const page = await context.newPage();
  const pageErrors: string[] = [];
  const api5xx: string[] = [];
  const leakedRootApi: string[] = [];

  page.on('pageerror', (err) => pageErrors.push(`${err.name}: ${err.message}`));
  page.on('response', (res) => {
    const u = new URL(res.url());
    if (u.pathname.startsWith('/api/v1/')) {
      leakedRootApi.push(`${res.request().method()} ${u.pathname}`);
    }
    if (u.pathname.includes('/api/v1/') && res.status() >= 500) {
      api5xx.push(`${res.request().method()} ${u.pathname} -> ${res.status()}`);
    }
  });

  const assertClean = () => {
    expect(pageErrors, `Uncaught pageerror(s):\n${pageErrors.join('\n')}`).toEqual([]);
    expect(api5xx, `5xx API error(s):\n${api5xx.join('\n')}`).toEqual([]);
    expect(
      leakedRootApi,
      `Subpath leak — API request bypassed /marquee prefix:\n${leakedRootApi.join('\n')}`,
    ).toEqual([]);
  };

  return { context, page, assertClean };
}

test.describe.serial('SSO (OIDC), Forward-Auth, Jellyfin & Reverse Proxy Subpath E2E', () => {
  const UPSTREAM_PORT = 19911;
  const ADMIN_USER = 'proxyadmin';
  const ADMIN_PASS = 'ProxyAdmin!E2E2026';

  let marquee: IsolatedMarqueeHandle;
  let proxy: ReverseProxyHandle;
  let subpathBase = '';
  let adminCookie = '';

  async function adminApiFetch(
    apiPath: string,
    init?: { method?: string; body?: unknown },
  ): Promise<Response> {
    const headers: Record<string, string> = {
      Cookie: adminCookie,
      'X-Requested-With': 'Marquee',
      Origin: proxy.proxyOrigin,
    };
    if (init?.body !== undefined) {
      headers['Content-Type'] = 'application/json';
    }
    return fetch(`${subpathBase}${apiPath}`, {
      method: init?.method ?? 'GET',
      headers,
      body: init?.body !== undefined ? JSON.stringify(init.body) : undefined,
      signal: AbortSignal.timeout(10_000),
    });
  }

  test.beforeAll(async () => {
    // 1. Start local reverse proxy first so we know its exact ephemeral origin for PUBLIC_URL
    proxy = await startReverseProxy({ upstreamPort: UPSTREAM_PORT });
    subpathBase = `${proxy.proxyOrigin}/marquee`;

    // 2. Boot isolated `marquee serve` with PUBLIC_URL=.../marquee and TRUSTED_PROXIES=127.0.0.1/32
    marquee = await spawnIsolatedMarquee({
      bindPort: UPSTREAM_PORT,
      publicUrl: subpathBase,
      trustedProxies: '127.0.0.1/32',
    });

    // 3. Bootstrap first Admin account through the reverse proxy subpath
    const setupRes = await fetch(`${subpathBase}/api/v1/auth/setup`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'X-Requested-With': 'Marquee',
        Origin: proxy.proxyOrigin,
      },
      body: JSON.stringify({
        username: ADMIN_USER,
        email: 'proxyadmin@e2e.local',
        password: ADMIN_PASS,
      }),
      signal: AbortSignal.timeout(10_000),
    });
    expect(setupRes.ok, `auth/setup failed (${setupRes.status}): ${await setupRes.text()}`).toBeTruthy();

    const setCookie = setupRes.headers.get('set-cookie') ?? '';
    const match = setCookie.match(/marquee_v2_session=[^;]+/);
    expect(match, `Missing session cookie in Set-Cookie: ${setCookie}`).toBeTruthy();
    adminCookie = match![0];
  });

  test.afterAll(async () => {
    if (marquee) await marquee.stop();
    if (proxy) await proxy.close();
  });

  test('Reverse proxy /marquee subpath serves embedded UI, API, live SSE, deep reloads, and sign-out cleanly', async ({
    browser,
  }) => {
    const { context, page, assertClean } = await openIncognitoPage(browser);
    try {
      const failedAssets: string[] = [];
      let sawSubpathSse = false;
      page.on('response', (res) => {
        const u = new URL(res.url());
        if (u.pathname === '/marquee/api/v1/events' && res.status() === 200) {
          sawSubpathSse = true;
        }
        if (
          res.status() >= 400 &&
          !u.pathname.endsWith('/api/v1/auth/me')
        ) {
          failedAssets.push(`${res.status()} ${u.pathname}`);
        }
      });

      // Visit subpath login page through the reverse proxy
      await page.goto(`${subpathBase}/login`);
      await waitForSubpathSettled(page);
      await page.locator('input[autocomplete="username"]').fill(ADMIN_USER);
      await page.locator('input[type="password"]').fill(ADMIN_PASS);
      await page.getByRole('button', { name: /Sign In/i }).click();

      await expect(page).toHaveURL(new RegExp(`^${subpathBase.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/?$`));
      await waitForSubpathSettled(page);
      await dismissWhatsNew(page);

      // Verify embedded UI loaded and SSE connected through /marquee/api/v1/events
      await expect.poll(() => sawSubpathSse, { timeout: 8_000 }).toBe(true);

      // Hard reload on a deep settings route preserves /marquee subpath
      await page.goto(`${subpathBase}/settings/libraries`);
      await waitForSubpathSettled(page);
      await page.reload();
      await waitForSubpathSettled(page);
      await dismissWhatsNew(page);
      await expect(page).toHaveURL(`${subpathBase}/settings/libraries`);
      await expect(page.getByRole('button', { name: /Add Library/i })).toBeVisible();

      // Sign out redirects cleanly to /marquee/login?logged_out=1
      await dismissWhatsNew(page);
      await page.getByRole('button', { name: ADMIN_USER }).click();
      await page.getByRole('menuitem', { name: /Sign Out/i }).click();
      await expect(page).toHaveURL(new RegExp(`/marquee/login\\?logged_out=1`));

      expect(failedAssets, `Unexpected 4xx/5xx asset or API responses:\n${failedAssets.join('\n')}`).toEqual([]);
      assertClean();
    } finally {
      await context.close();
    }
  });

  test('Full Browser OIDC / SSO flow (RS256 JWKS + PKCE S256 + group->role mapping + redirect preservation)', async ({
    browser,
  }) => {
    const idp = await startMockOidcIdp();
    const origRes = await adminApiFetch('/api/v1/settings/auth');
    expect(origRes.ok).toBeTruthy();
    const origAuth = (await origRes.json()) as Record<string, unknown>;

    try {
      // 1. Test OIDC discovery & connectivity against our local RS256 IdP
      const testRes = await adminApiFetch('/api/v1/settings/auth/oidc/test', {
        method: 'POST',
        body: {
          issuer_url: idp.issuerUrl,
          allow_insecure_tls: false,
        },
      });
      expect(testRes.ok, `OIDC test failed (${testRes.status}): ${await testRes.text()}`).toBeTruthy();

      // 2. Enable OIDC with group -> role mapping
      const putRes = await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          oidc: {
            enabled: true,
            display_name: 'MockSSO',
            issuer_url: idp.issuerUrl,
            client_id: idp.clientId,
            scopes: 'openid profile email groups',
            group_claim: 'groups',
            group_role_map: {
              'marquee-admins': 'Admin',
              'marquee-viewers': 'Viewer',
            },
            default_role: 'Viewer',
            auto_provision: true,
            allow_insecure_tls: false,
          },
          oidc_client_secret: idp.clientSecret,
        },
      });
      expect(putRes.ok, `enable OIDC failed (${putRes.status}): ${await putRes.text()}`).toBeTruthy();

      // 3. Viewer OIDC login + deep-link redirect preservation through /marquee subpath
      idp.setNextUser({
        sub: 'sub-viewer-001',
        preferred_username: 'sso_viewer',
        email: 'sso_viewer@e2e.local',
        groups: ['marquee-viewers'],
      });

      const viewerRun = await openIncognitoPage(browser);
      try {
        await viewerRun.page.goto(`${subpathBase}/calendar`);
        await waitForSubpathSettled(viewerRun.page);
        await expect(viewerRun.page).toHaveURL(/\/marquee\/login\?redirect=/);

        // Click "Sign in with MockSSO" -> redirects to mock IdP -> /marquee/auth/oidc/callback -> /marquee/calendar
        await viewerRun.page.getByRole('button', { name: /Sign in with MockSSO/i }).click();
        await expect(viewerRun.page).toHaveURL(`${subpathBase}/calendar`, { timeout: 15_000 });
        await waitForSubpathSettled(viewerRun.page);
        await dismissWhatsNew(viewerRun.page);

        // Verify Viewer role was mapped from `marquee-viewers` group (cannot access admin settings)
        await expect(viewerRun.page.getByRole('button', { name: 'sso_viewer' })).toBeVisible();
        await expect(viewerRun.page.locator('aside').getByRole('button', { name: /^Settings/i })).toHaveCount(0);

        await viewerRun.page.goto(`${subpathBase}/settings/users`);
        await waitForSubpathSettled(viewerRun.page);
        await expect(viewerRun.page).toHaveURL(`${subpathBase}/`);

        viewerRun.assertClean();
      } finally {
        await viewerRun.context.close();
      }

      // 4. Admin OIDC login via `marquee-admins` group mapping
      idp.setNextUser({
        sub: 'sub-admin-001',
        preferred_username: 'sso_admin',
        email: 'sso_admin@e2e.local',
        groups: ['marquee-admins'],
      });

      const adminRun = await openIncognitoPage(browser);
      try {
        await adminRun.page.goto(`${subpathBase}/login`);
        await waitForSubpathSettled(adminRun.page);
        await adminRun.page.getByRole('button', { name: /Sign in with MockSSO/i }).click();
        await expect(adminRun.page).toHaveURL(`${subpathBase}/`, { timeout: 15_000 });
        await waitForSubpathSettled(adminRun.page);
        await dismissWhatsNew(adminRun.page);

        await expect(adminRun.page.getByRole('button', { name: 'sso_admin' })).toBeVisible();
        await adminRun.page.goto(`${subpathBase}/settings/system`);
        await waitForSubpathSettled(adminRun.page);
        await expect(adminRun.page).toHaveURL(`${subpathBase}/settings/system`);

        adminRun.assertClean();
      } finally {
        await adminRun.context.close();
      }

      expect(idp.stats.authorizeCalls).toBe(2);
      expect(idp.stats.tokenCalls).toBe(2);
    } finally {
      await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: (origAuth.session_lifetime_days as number) ?? 7,
          oidc: { enabled: false },
        },
      });
      await idp.close();
    }
  });

  test('Forward-Auth (Authelia preset) auto-signs in with group->role mapping and untrusted proxy spoofing is blocked (403)', async ({
    browser,
  }) => {
    // 1. Enable Authelia Forward-Auth preset
    const putRes = await adminApiFetch('/api/v1/settings/auth', {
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
            'marquee-viewers': 'Viewer',
          },
          default_role: 'Viewer',
          auto_provision: true,
        },
      },
    });
    expect(putRes.ok, `enable Forward-Auth failed (${putRes.status}): ${await putRes.text()}`).toBeTruthy();

    try {
      // 2. Trusted proxy injects Viewer headers -> silent auto-login on /marquee/login
      proxy.setInjectedHeaders({
        'Remote-User': 'fa_viewer',
        'Remote-Email': 'fa_viewer@e2e.local',
        'Remote-Groups': 'marquee-viewers,users',
      });

      const viewerRun = await openIncognitoPage(browser);
      try {
        await viewerRun.page.goto(`${subpathBase}/login`);
        await expect(viewerRun.page).toHaveURL(`${subpathBase}/`, { timeout: 12_000 });
        await waitForSubpathSettled(viewerRun.page);
        await dismissWhatsNew(viewerRun.page);

        await expect(viewerRun.page.getByRole('button', { name: 'fa_viewer' })).toBeVisible();
        await expect(viewerRun.page.locator('aside').getByRole('button', { name: /^Settings/i })).toHaveCount(0);
        viewerRun.assertClean();
      } finally {
        await viewerRun.context.close();
      }

      // 3. Trusted proxy injects Admin headers -> silent auto-login with Admin access
      proxy.setInjectedHeaders({
        'Remote-User': 'fa_admin',
        'Remote-Email': 'fa_admin@e2e.local',
        'Remote-Groups': 'marquee-admins,users',
      });

      const adminRun = await openIncognitoPage(browser);
      try {
        await adminRun.page.goto(`${subpathBase}/login`);
        await expect(adminRun.page).toHaveURL(`${subpathBase}/`, { timeout: 12_000 });
        await waitForSubpathSettled(adminRun.page);
        await dismissWhatsNew(adminRun.page);

        await expect(adminRun.page.getByRole('button', { name: 'fa_admin' })).toBeVisible();
        await adminRun.page.goto(`${subpathBase}/settings/auth`);
        await waitForSubpathSettled(adminRun.page);
        await expect(adminRun.page).toHaveURL(`${subpathBase}/settings/auth`);
        adminRun.assertClean();
      } finally {
        await adminRun.context.close();
      }

      // 3b. Switch Forward-Auth to Authentik preset (`|` group delimiter, `X-authentik-*` headers)
      const authentikRes = await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          forward_auth: {
            enabled: true,
            preset: 'authentik',
            user_header: 'X-authentik-username',
            email_header: 'X-authentik-email',
            groups_header: 'X-authentik-groups',
            group_delimiter: '|',
            group_role_map: {
              'authentik Admins': 'Admin',
              'authentik Users': 'Viewer',
            },
            default_role: 'Viewer',
            auto_provision: true,
          },
        },
      });
      expect(authentikRes.ok, `enable Authentik FA failed: ${await authentikRes.text()}`).toBeTruthy();

      proxy.setInjectedHeaders({
        'X-authentik-username': 'ak_admin',
        'X-authentik-email': 'ak_admin@e2e.local',
        'X-authentik-groups': 'authentik Users|authentik Admins',
      });

      const akRun = await openIncognitoPage(browser);
      try {
        await akRun.page.goto(`${subpathBase}/login`);
        await expect(akRun.page).toHaveURL(`${subpathBase}/`, { timeout: 12_000 });
        await waitForSubpathSettled(akRun.page);
        await dismissWhatsNew(akRun.page);
        await expect(akRun.page.getByRole('button', { name: 'ak_admin' })).toBeVisible();

        // Continuous header revalidation: once proxy stops sending Forward-Auth headers, authenticated API must reject (401)
        proxy.setInjectedHeaders({});
        await akRun.page.goto(`${subpathBase}/settings/system`);
        await expect(akRun.page).toHaveURL(/\/marquee\/login/, { timeout: 10_000 });
        akRun.assertClean();
      } finally {
        await akRun.context.close();
      }

      // 4. Spoofing Guard: an instance whose TRUSTED_PROXIES excludes 127.0.0.1 MUST reject forged headers (403)
      const untrustedMarquee = await spawnIsolatedMarquee({
        bindPort: 19913,
        trustedProxies: '10.99.0.1/32',
      });
      try {
        const sRes = await fetch(`${untrustedMarquee.directOrigin}/api/v1/auth/setup`, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            'X-Requested-With': 'Marquee',
            Origin: untrustedMarquee.directOrigin,
          },
          body: JSON.stringify({
            username: 'strictadmin',
            email: 'strict@e2e.local',
            password: 'StrictAdmin!Password2026',
          }),
        });
        expect(sRes.ok).toBeTruthy();
        const strictCookie = (sRes.headers.get('set-cookie') ?? '').match(/marquee_v2_session=[^;]+/)![0];

        const enableStrictFa = await fetch(`${untrustedMarquee.directOrigin}/api/v1/settings/auth`, {
          method: 'PUT',
          headers: {
            Cookie: strictCookie,
            'Content-Type': 'application/json',
            'X-Requested-With': 'Marquee',
            Origin: untrustedMarquee.directOrigin,
          },
          body: JSON.stringify({
            local_auth_enabled: true,
            session_lifetime_days: 7,
            forward_auth: {
              enabled: true,
              preset: 'authelia',
              user_header: 'Remote-User',
              email_header: 'Remote-Email',
              groups_header: 'Remote-Groups',
              group_delimiter: ',',
              group_role_map: { 'marquee-admins': 'Admin' },
              default_role: 'Viewer',
              auto_provision: true,
            },
          }),
        });
        expect(enableStrictFa.ok).toBeTruthy();

        const spoofRes = await fetch(`${untrustedMarquee.directOrigin}/api/v1/auth/forward`, {
          method: 'POST',
          headers: {
            'X-Requested-With': 'Marquee',
            Origin: untrustedMarquee.directOrigin,
            'Remote-User': 'spoofed_admin',
            'Remote-Groups': 'marquee-admins',
          },
        });
        expect(spoofRes.status).toBe(403);
      } finally {
        await untrustedMarquee.stop();
      }
    } finally {
      proxy.setInjectedHeaders({});
      await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          forward_auth: { enabled: false },
        },
      });
    }
  });

  test('Jellyfin external credentials auth handles invalid password rejection, successful sign-in, and ephemeral token logout', async ({
    browser,
  }) => {
    const jf = await startMockJellyfinServer({
      jf_alice: { id: 'jf-user-alice-1', password: 'JellyfinPass!2026' },
    });

    try {
      // 1. Test Jellyfin connectivity via Admin API
      const testRes = await adminApiFetch('/api/v1/settings/auth/jellyfin/test', {
        method: 'POST',
        body: {
          server_url: jf.serverUrl,
          server_type: 'jellyfin',
          allow_insecure_tls: false,
        },
      });
      expect(testRes.ok, `Jellyfin test failed (${testRes.status}): ${await testRes.text()}`).toBeTruthy();

      // 2. Enable Jellyfin auth with Requester default role
      const putRes = await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          jellyfin: {
            enabled: true,
            server_type: 'jellyfin',
            server_url: jf.serverUrl,
            default_role: 'Requester',
            auto_provision: true,
            allow_insecure_tls: false,
          },
        },
      });
      expect(putRes.ok, `enable Jellyfin failed (${putRes.status}): ${await putRes.text()}`).toBeTruthy();

      const run = await openIncognitoPage(browser);
      try {
        await run.page.goto(`${subpathBase}/login`);
        await waitForSubpathSettled(run.page);

        // Switch from Marquee Account to Jellyfin credentials tab
        await run.page.getByRole('button', { name: /^Jellyfin$/i }).click();
        await expect(run.page.getByRole('button', { name: /Sign in with Jellyfin/i })).toBeVisible();

        // Wrong password shows inline error alert
        await run.page.locator('input[autocomplete="username"]').fill('jf_alice');
        await run.page.locator('input[type="password"]').fill('WrongPassword!');
        await run.page.getByRole('button', { name: /Sign in with Jellyfin/i }).click();
        await expect(run.page.getByRole('alert')).toBeVisible({ timeout: 8_000 });

        // Valid Jellyfin credentials sign in and provision Requester session
        await run.page.locator('input[type="password"]').fill('JellyfinPass!2026');
        await run.page.getByRole('button', { name: /Sign in with Jellyfin/i }).click();
        await expect(run.page).toHaveURL(`${subpathBase}/`, { timeout: 12_000 });
        await waitForSubpathSettled(run.page);
        await dismissWhatsNew(run.page);

        await expect(run.page.getByRole('button', { name: 'jf_alice' })).toBeVisible();

        // Verify Requester role permissions (can access /requests, blocked from /settings/users)
        await run.page.goto(`${subpathBase}/requests`);
        await waitForSubpathSettled(run.page);
        await expect(run.page).toHaveURL(`${subpathBase}/requests`);

        await run.page.goto(`${subpathBase}/settings/users`);
        await waitForSubpathSettled(run.page);
        await expect(run.page).toHaveURL(`${subpathBase}/`);

        run.assertClean();
      } finally {
        await run.context.close();
      }

      expect(jf.stats.authFailures).toBe(1);
      expect(jf.stats.authSuccesses).toBe(1);
      // Verify Marquee cleaned up its ephemeral Jellyfin session token via /Sessions/Logout
      await expect.poll(() => jf.stats.logoutCalls, { timeout: 5_000 }).toBeGreaterThanOrEqual(1);
    } finally {
      await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          jellyfin: { enabled: false },
        },
      });
      await jf.close();
    }
  });

  test('Self-signed HTTPS OIDC fails closed by default and succeeds with allow_insecure_tls, plus Tailscale & Cloudflare Forward-Auth presets', async ({
    browser,
  }) => {
    const httpsIdp = await startMockOidcIdp({ tls: true });

    try {
      // 1. Self-signed HTTPS OIDC MUST fail closed when allow_insecure_tls = false
      const strictTest = await adminApiFetch('/api/v1/settings/auth/oidc/test', {
        method: 'POST',
        body: {
          issuer_url: httpsIdp.issuerUrl,
          allow_insecure_tls: false,
        },
      });
      expect(strictTest.ok, 'Self-signed HTTPS OIDC should fail when allow_insecure_tls=false').toBe(false);

      // 2. With allow_insecure_tls = true, discovery test and full browser login succeed
      const relaxedTest = await adminApiFetch('/api/v1/settings/auth/oidc/test', {
        method: 'POST',
        body: {
          issuer_url: httpsIdp.issuerUrl,
          allow_insecure_tls: true,
        },
      });
      expect(relaxedTest.ok, `HTTPS OIDC test failed: ${await relaxedTest.text()}`).toBeTruthy();

      const saveOidc = await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          oidc: {
            enabled: true,
            display_name: 'SelfSignedSSO',
            issuer_url: httpsIdp.issuerUrl,
            client_id: httpsIdp.clientId,
            scopes: 'openid profile email groups',
            group_claim: 'groups',
            group_role_map: { 'marquee-admins': 'Admin' },
            default_role: 'Viewer',
            auto_provision: true,
            allow_insecure_tls: true,
          },
          oidc_client_secret: httpsIdp.clientSecret,
        },
      });
      expect(saveOidc.ok).toBeTruthy();

      httpsIdp.setNextUser({
        sub: 'tls-admin-1',
        preferred_username: 'tls_sso_admin',
        email: 'tls_admin@e2e.local',
        groups: ['marquee-admins'],
      });

      // Browser context ignores self-signed TLS on the mock IdP redirect, while Marquee validates via allow_insecure_tls
      const tlsContext = await browser.newContext({
        viewport: { width: 1440, height: 900 },
        storageState: { cookies: [], origins: [] },
        ignoreHTTPSErrors: true,
      });
      const tlsPage = await tlsContext.newPage();
      try {
        await tlsPage.goto(`${subpathBase}/login`);
        await waitForSubpathSettled(tlsPage);
        await tlsPage.getByRole('button', { name: /Sign in with SelfSignedSSO/i }).click();
        await expect(tlsPage).toHaveURL(`${subpathBase}/`, { timeout: 15_000 });
        await waitForSubpathSettled(tlsPage);
        await dismissWhatsNew(tlsPage);
        await expect(tlsPage.getByRole('button', { name: 'tls_sso_admin' })).toBeVisible();
      } finally {
        await tlsContext.close();
      }

      // 3. Tailscale Forward-Auth preset (`Tailscale-User-Login`)
      const tsRes = await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          oidc: { enabled: false },
          forward_auth: {
            enabled: true,
            preset: 'tailscale',
            user_header: 'Tailscale-User-Login',
            email_header: 'Tailscale-User-Login',
            groups_header: '',
            group_delimiter: ',',
            group_role_map: {},
            default_role: 'Viewer',
            auto_provision: true,
          },
        },
      });
      expect(tsRes.ok, `enable Tailscale FA failed: ${await tsRes.text()}`).toBeTruthy();

      proxy.setInjectedHeaders({
        'Tailscale-User-Login': 'kevin@tailnet.ts.net',
      });
      const tsRun = await openIncognitoPage(browser);
      try {
        await tsRun.page.goto(`${subpathBase}/login`);
        await expect(tsRun.page).toHaveURL(`${subpathBase}/`, { timeout: 12_000 });
        await waitForSubpathSettled(tsRun.page);
        await dismissWhatsNew(tsRun.page);
        await expect(tsRun.page.locator('aside').getByRole('button', { name: /^Settings/i })).toHaveCount(0);
        tsRun.assertClean();
      } finally {
        await tsRun.context.close();
      }

      // 4. Cloudflare Access Forward-Auth preset (`Cf-Access-Authenticated-User-Email`)
      const cfRes = await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          forward_auth: {
            enabled: true,
            preset: 'cloudflare',
            user_header: 'Cf-Access-Authenticated-User-Email',
            email_header: 'Cf-Access-Authenticated-User-Email',
            groups_header: '',
            group_delimiter: ',',
            group_role_map: {},
            default_role: 'Requester',
            auto_provision: true,
          },
        },
      });
      expect(cfRes.ok, `enable Cloudflare FA failed: ${await cfRes.text()}`).toBeTruthy();

      proxy.setInjectedHeaders({
        'Cf-Access-Authenticated-User-Email': 'cf_requester@example.org',
      });
      const cfRun = await openIncognitoPage(browser);
      try {
        await cfRun.page.goto(`${subpathBase}/login`);
        await expect(cfRun.page).toHaveURL(`${subpathBase}/`, { timeout: 12_000 });
        await waitForSubpathSettled(cfRun.page);
        await dismissWhatsNew(cfRun.page);
        await cfRun.page.goto(`${subpathBase}/requests`);
        await waitForSubpathSettled(cfRun.page);
        await expect(cfRun.page).toHaveURL(`${subpathBase}/requests`);
        cfRun.assertClean();
      } finally {
        await cfRun.context.close();
      }
    } finally {
      proxy.setInjectedHeaders({});
      await adminApiFetch('/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          oidc: { enabled: false },
          forward_auth: { enabled: false },
        },
      });
      await httpsIdp.close();
    }
  });
});

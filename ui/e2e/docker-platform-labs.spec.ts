/**
 * Real Docker Container Platform E2E Labs (#1, #2, #3, #4, #5):
 *   - #1: Full-stack browser E2E backed by real PostgreSQL 17 (`postgres:17-alpine`)
 *   - #2: Hardened read-only, zero-capability, non-root (`1026:100`) container behind real Traefik v3
 *   - #4: Real SMTP email delivery & outbox via `axllent/mailpit` (test email + invite email -> browser redemption)
 *   - #3: Real download clients (`linuxserver/qbittorrent` v5, `linuxserver/transmission` v4, `linuxserver/sabnzbd`)
 *   - #5: Real Jellyfin (`jellyfin/jellyfin`) auto-bootstrap, Media Server link + test, and live Jellyfin login
 *
 * Run against the compose stack in scratch/platform-lab via `npm --prefix ui run test:e2e:docker -- e2e/docker-platform-labs.spec.ts`.
 */
import type { Browser, Page } from '@playwright/test';
import { expect, test } from '@playwright/test';

const PG17_ORIGIN = process.env.MARQUEE_PG17_URL || 'http://127.0.0.1:9910';
const TRAEFIK_HARDENED_ORIGIN = process.env.MARQUEE_HARDENED_URL || 'http://127.0.0.1:9915';
const MAILPIT_API = process.env.MARQUEE_MAILPIT_URL || 'http://127.0.0.1:9916';
const JELLYFIN_HOST_URL = process.env.MARQUEE_JELLYFIN_URL || 'http://127.0.0.1:9914';

const ADMIN_USER = 'platadmin';
const ADMIN_PASS = 'PlatAdmin!Docker2026';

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
  const assertClean = () => {
    expect(pageErrors, `Uncaught pageerror(s):\n${pageErrors.join('\n')}`).toEqual([]);
    expect(api5xx, `5xx API error(s):\n${api5xx.join('\n')}`).toEqual([]);
  };
  return { context, page, assertClean };
}

async function ensureAdminOn(page: Page, origin: string): Promise<void> {
  await expect
    .poll(
      async () => {
        try {
          await page.goto(`${origin}/login`, { waitUntil: 'domcontentloaded', timeout: 10_000 });
          const health = await browserApi(page, '/api/v1/health');
          return health.status;
        } catch {
          return 0;
        }
      },
      { timeout: 60_000, intervals: [1_000, 2_000] },
    )
    .toBe(200);

  const setup = await browserApi(page, '/api/v1/auth/setup', {
    method: 'POST',
    body: {
      username: ADMIN_USER,
      email: `${ADMIN_USER}@marquee.lab`,
      password: ADMIN_PASS,
    },
  });
  if (!setup.ok) {
    const login = await browserApi(page, '/api/v1/auth/login', {
      method: 'POST',
      body: { username: ADMIN_USER, password: ADMIN_PASS },
    });
    expect(login.ok, `Admin login failed (${login.status}): ${login.bodyText}`).toBeTruthy();
  }
}

async function waitForJob(page: Page, jobId: string): Promise<void> {
  await expect
    .poll(
      async () => {
        const res = await browserApi(page, `/api/v1/jobs/${jobId}`);
        if (!res.ok) return 'unknown';
        const data = res.json as { state: string; error_message?: string | null };
        if (data.state === 'failed') {
          throw new Error(`Job ${jobId} failed: ${data.error_message ?? 'unknown'}`);
        }
        return data.state;
      },
      { timeout: 30_000, intervals: [300, 700, 1_000] },
    )
    .toBe('succeeded');
}

test.describe('Real Docker Platform Labs (#1 PG17, #2 Hardened+Traefik, #4 Mailpit, #3 Downloaders, #5 Jellyfin)', () => {
  test('#1 Real PostgreSQL 17 full-stack browser E2E (libraries, catalog, analytics, retention, JSON backup/restore)', async ({
    browser,
  }) => {
    const run = await openFreshContext(browser);
    let createdLibId: string | null = null;
    let createdMovieId: string | null = null;
    try {
      await ensureAdminOn(run.page, PG17_ORIGIN);

      // 1. Confirm backend is genuinely running on PostgreSQL 17
      const health = await browserApi(run.page, '/api/v1/health');
      expect(health.status).toBe(200);
      const healthJson = health.json as { database: { engine: string; status: string } };
      expect(healthJson.database.status).toBe('ok');
      expect(healthJson.database.engine).toBe('postgres');

      // 2. Create a library, movie, target, and retention rule on PostgreSQL 17
      const profiles = (await browserApi(run.page, '/api/v1/quality/profiles')).json as Array<{
        id: string;
        media_type: string;
      }>;
      const movieProfileId = profiles.find((p) => p.media_type === 'movie')?.id ?? profiles[0]?.id ?? null;

      const createLib = await browserApi(run.page, '/api/v1/libraries', {
        method: 'POST',
        body: {
          name: 'PG17 Movies',
          media_type: 'movie',
          default_quality_profile_id: movieProfileId,
          root_folders: ['/downloads/pg17-movies'],
        },
      });
      let lib: { id: string; root_folders: Array<{ id: string }> };
      if (createLib.ok) {
        lib = createLib.json as { id: string; root_folders: Array<{ id: string }> };
        createdLibId = lib.id;
      } else {
        const libs = (await browserApi(run.page, '/api/v1/libraries')).json as Array<{
          id: string;
          name: string;
          root_folders: Array<{ id: string }>;
        }>;
        const existing = libs.find((l) => l.name === 'PG17 Movies');
        expect(existing, `PG17 create library failed: ${createLib.bodyText}`).toBeTruthy();
        lib = existing!;
      }

      const createMovie = await browserApi(run.page, '/api/v1/media/movies', {
        method: 'POST',
        body: {
          title: 'PG17 Verification Film',
          year: 2024,
          external_ids: [{ provider: 'tmdb_movie', external_id: '9917001' }],
        },
      });
      expect(createMovie.ok, `PG17 add movie failed: ${createMovie.bodyText}`).toBeTruthy();
      const movie = createMovie.json as { id: string };
      createdMovieId = movie.id;

      const addTarget = await browserApi(run.page, `/api/v1/media/${movie.id}/targets`, {
        method: 'POST',
        body: {
          library_id: lib.id,
          root_folder_id: lib.root_folders[0].id,
          folder_path: '/downloads/pg17-movies/PG17 Verification Film (2024)',
          quality_profile_id: movieProfileId,
          monitored: true,
        },
      });
      expect(
        addTarget.ok || addTarget.status === 409,
        `PG17 add target failed: ${addTarget.bodyText}`,
      ).toBeTruthy();

      // 3. Visit key SPA views backed by PostgreSQL read models (Dashboard, Library, Analytics, Requests, Retention, System)
      for (const route of [
        '/',
        `/library/${lib.id}`,
        '/analytics',
        '/requests',
        '/settings/retention',
        '/settings/quality',
        '/settings/system',
      ]) {
        await run.page.goto(`${PG17_ORIGIN}${route}`);
        await waitForSettled(run.page);
        await dismissWhatsNew(run.page);
      }

      // 4. Verify JSON config backup + mutate + restore rollback works identically on PostgreSQL 17
      const curGeneral = (await browserApi(run.page, '/api/v1/settings/general')).json as Record<
        string,
        unknown
      >;
      const saveBase = await browserApi(run.page, '/api/v1/settings/general', {
        method: 'PUT',
        body: { ...curGeneral, instance_name: 'Marquee PG17 Baseline' },
      });
      expect(saveBase.ok, `PG17 save general failed: ${saveBase.bodyText}`).toBeTruthy();

      const bkRes = await browserApi(run.page, '/api/v1/system/backups', {
        method: 'POST',
        body: { kind: 'config_json' },
      });
      expect(bkRes.ok, `PG17 create backup failed: ${bkRes.bodyText}`).toBeTruthy();
      await waitForJob(run.page, (bkRes.json as { job_id: string }).job_id);

      const backups = (await browserApi(run.page, '/api/v1/system/backups')).json as Array<{
        filename: string;
        kind: string;
      }>;
      const jsonBk = backups.find((b) => b.kind === 'config_json');
      expect(jsonBk).toBeTruthy();

      expect(
        (
          await browserApi(run.page, '/api/v1/settings/general', {
            method: 'PUT',
            body: { ...curGeneral, instance_name: 'PG17 Mutated Temp' },
          })
        ).ok,
      ).toBeTruthy();

      const restore = await browserApi(
        run.page,
        `/api/v1/system/backups/${encodeURIComponent(jsonBk!.filename)}/restore`,
        { method: 'POST' },
      );
      expect(restore.ok, `PG17 restore failed: ${restore.bodyText}`).toBeTruthy();

      const afterGeneral = (await browserApi(run.page, '/api/v1/settings/general')).json as {
        instance_name: string;
      };
      expect(afterGeneral.instance_name).toBe('Marquee PG17 Baseline');

      run.assertClean();
    } finally {
      if (createdMovieId) {
        await browserApi(run.page, `/api/v1/media/${createdMovieId}`, { method: 'DELETE' }).catch(() => {});
      }
      if (createdLibId) {
        await browserApi(run.page, `/api/v1/libraries/${createdLibId}`, { method: 'DELETE' }).catch(() => {});
      }
      await run.context.close();
    }
  });

  test('#2 Hardened Read-Only, Zero-Cap, Non-Root (1026:100) container behind real Traefik v3 proxy + SSE', async ({
    browser,
  }) => {
    const run = await openFreshContext(browser);
    try {
      let sawSse = false;
      run.page.on('response', (res) => {
        if (new URL(res.url()).pathname === '/api/v1/events' && res.status() === 200) {
          sawSse = true;
        }
      });

      await ensureAdminOn(run.page, TRAEFIK_HARDENED_ORIGIN);

      // Navigate through Traefik v3 to Dashboard and confirm SSE streams unbuffered
      await run.page.goto(`${TRAEFIK_HARDENED_ORIGIN}/`);
      await waitForSettled(run.page);
      await dismissWhatsNew(run.page);
      await expect.poll(() => sawSse, { timeout: 10_000 }).toBe(true);

      // Verify SQLite WAL + config backup succeed under `read_only: true`, `cap_drop: [ALL]`, `user: 1026:100`
      const bkRes = await browserApi(run.page, '/api/v1/system/backups', {
        method: 'POST',
        body: { kind: 'sqlite_database' },
      });
      expect(bkRes.ok, `Hardened sqlite backup failed: ${bkRes.bodyText}`).toBeTruthy();
      await waitForJob(run.page, (bkRes.json as { job_id: string }).job_id);

      await run.page.goto(`${TRAEFIK_HARDENED_ORIGIN}/settings/system`);
      await waitForSettled(run.page);
      await dismissWhatsNew(run.page);
      await expect(run.page.getByText(/System/i).first()).toBeVisible();

      run.assertClean();
    } finally {
      await run.context.close();
    }
  });

  test('#4 Real SMTP Email Delivery & Outbox via Mailpit (test email + Invite email -> browser redemption)', async ({
    browser,
  }) => {
    const adminRun = await openFreshContext(browser);
    try {
      await ensureAdminOn(adminRun.page, PG17_ORIGIN);

      // Clear any previous Mailpit messages
      await fetch(`${MAILPIT_API}/api/v1/messages`, { method: 'DELETE' }).catch(() => {});

      // 1. Configure SMTP pointing at real Mailpit container (`mailpit:1025`, plaintext)
      const saveEmail = await browserApi(adminRun.page, '/api/v1/settings/email', {
        method: 'PUT',
        body: {
          enabled: true,
          host: 'mailpit',
          port: 1025,
          encryption: 'none',
          from_address: 'marquee@marquee.lab',
          from_name: 'Marquee Lab',
          allow_insecure_tls: true,
        },
      });
      expect(saveEmail.ok, `Save SMTP settings failed: ${saveEmail.bodyText}`).toBeTruthy();

      // 2. Send a real test email and verify it lands in Mailpit's inbox
      const testEmail = await browserApi(adminRun.page, '/api/v1/settings/email/test', {
        method: 'POST',
        body: { recipient_email: 'smoke@marquee.lab' },
      });
      expect(testEmail.ok, `SMTP test email failed: ${testEmail.bodyText}`).toBeTruthy();

      await expect
        .poll(
          async () => {
            const res = await fetch(`${MAILPIT_API}/api/v1/messages`);
            if (!res.ok) return 0;
            const data = (await res.json()) as { messages: Array<{ To: Array<{ Address: string }> }> };
            return data.messages.filter((m) =>
              m.To.some((r) => r.Address.toLowerCase() === 'smoke@marquee.lab'),
            ).length;
          },
          { timeout: 15_000, intervals: [500, 1_000] },
        )
        .toBeGreaterThanOrEqual(1);

      // 3. Create a User Invite with `send_email: true` -> outbox_events dispatches real invite email via SMTP!
      const roles = (await browserApi(adminRun.page, '/api/v1/iam/roles')).json as Array<{
        id: string;
        name: string;
      }>;
      const viewerRole = roles.find((r) => r.name.toLowerCase() === 'viewer') ?? roles[0];
      expect(viewerRole).toBeTruthy();

      const createInv = await browserApi(adminRun.page, '/api/v1/invites', {
        method: 'POST',
        body: {
          label: 'Mailpit E2E Invite',
          email: 'newuser@marquee.lab',
          send_email: true,
          role_id: viewerRole.id,
          allow_local: true,
          allow_plex: false,
          max_uses: 1,
          expires_in_hours: 24,
        },
      });
      expect(createInv.ok, `Create invite with email failed: ${createInv.bodyText}`).toBeTruthy();

      // 4. Poll Mailpit API for the delivered invite email and extract the real `/invite/<code>` URL
      let inviteMessageId = '';
      await expect
        .poll(
          async () => {
            const res = await fetch(`${MAILPIT_API}/api/v1/messages`);
            if (!res.ok) return '';
            const data = (await res.json()) as {
              messages: Array<{ ID: string; To: Array<{ Address: string }> }>;
            };
            const found = data.messages.find((m) =>
              m.To.some((r) => r.Address.toLowerCase() === 'newuser@marquee.lab'),
            );
            inviteMessageId = found?.ID ?? '';
            return inviteMessageId;
          },
          { timeout: 25_000, intervals: [500, 1_000] },
        )
        .not.toBe('');

      const msgDetail = (await (
        await fetch(`${MAILPIT_API}/api/v1/message/${inviteMessageId}`)
      ).json()) as { Text?: string; HTML?: string };
      const bodyStr = `${msgDetail.Text ?? ''}\n${msgDetail.HTML ?? ''}`;
      const linkMatch = bodyStr.match(/http:\/\/127\.0\.0\.1:9910\/invite\/[A-Za-z0-9_-]+/);
      expect(linkMatch, `Expected PUBLIC_URL invite link in Mailpit email:\n${bodyStr.slice(0, 600)}`).toBeTruthy();
      const inviteUrl = linkMatch![0];

      // 5. Open the real emailed invite link in a fresh browser and redeem it end-to-end!
      const uniqueInvitee = `mailpit_${Date.now().toString(36).slice(-5)}`;
      const inviteeRun = await openFreshContext(browser);
      try {
        await inviteeRun.page.goto(inviteUrl);
        await waitForSettled(inviteeRun.page);

        await inviteeRun.page.locator('input[autocomplete="username"]').fill(uniqueInvitee);
        const pwInputs = inviteeRun.page.locator('input[type="password"]');
        await pwInputs.nth(0).fill('MailpitUser!2026');
        if ((await pwInputs.count()) > 1) {
          await pwInputs.nth(1).fill('MailpitUser!2026');
        }
        await inviteeRun.page
          .getByRole('button', { name: /Create Account|Accept Invite|Redeem/i })
          .first()
          .click();

        await expect(inviteeRun.page).toHaveURL(`${PG17_ORIGIN}/`, { timeout: 15_000 });
        await waitForSettled(inviteeRun.page);
        await dismissWhatsNew(inviteeRun.page);
        await expect(inviteeRun.page.getByRole('button', { name: uniqueInvitee })).toBeVisible();
        inviteeRun.assertClean();
      } finally {
        await inviteeRun.context.close();
      }

      adminRun.assertClean();
    } finally {
      await adminRun.context.close();
    }
  });

  test('#3 Real Download Clients (qBittorrent v5, Transmission v4, SABnzbd) auth handshakes & queue polling', async ({
    browser,
  }) => {
    const run = await openFreshContext(browser);
    const createdClientIds: string[] = [];

    try {
      await ensureAdminOn(run.page, PG17_ORIGIN);

      // Wait for all 3 real download client containers to finish booting
      for (const probe of [
        { name: 'qBittorrent', url: 'http://127.0.0.1:9911/api/v2/app/version' },
        { name: 'Transmission', url: 'http://127.0.0.1:9912/transmission/rpc' },
        { name: 'SABnzbd', url: 'http://127.0.0.1:9913/api?mode=version&output=json' },
      ]) {
        await expect
          .poll(
            async () => {
              try {
                const res = await fetch(probe.url, { signal: AbortSignal.timeout(3_000) });
                return res.status;
              } catch {
                return 0;
              }
            },
            { timeout: 60_000, intervals: [1_000, 2_000] },
          )
          .toBeGreaterThan(0);
      }

      const clients = [
        {
          name: 'Real Docker qBittorrent',
          client_type: 'qbittorrent',
          base_url: 'http://qbittorrent:8080',
          username: 'admin',
          secret: 'marquee123',
        },
        {
          name: 'Real Docker Transmission',
          client_type: 'transmission',
          base_url: 'http://transmission:9091',
          username: 'marquee',
          secret: 'marquee123',
        },
        {
          name: 'Real Docker SABnzbd',
          client_type: 'sabnzbd',
          base_url: 'http://sabnzbd:8080',
          username: null,
          secret: 'marquee-e2e-sab-key',
        },
      ];

      for (const client of clients) {
        // Test live connection handshake (qBit SID cookie, Transmission 409 CSRF, SABnzbd API key)
        const testRes = await browserApi(run.page, '/api/v1/downloads/clients/test', {
          method: 'POST',
          body: {
            name: client.name,
            client_type: client.client_type,
            base_url: client.base_url,
            username: client.username,
            secret: client.secret,
            enabled: true,
          },
        });
        expect(
          testRes.ok,
          `${client.name} test HTTP ${testRes.status}: ${testRes.bodyText}`,
        ).toBeTruthy();
        const testData = testRes.json as { ok: boolean; message?: string; version?: string };
        expect(
          testData.ok,
          `${client.name} connection test failed: ${testRes.bodyText}`,
        ).toBe(true);

        // Persist the real download client
        const saveRes = await browserApi(run.page, '/api/v1/downloads/clients', {
          method: 'POST',
          body: {
            name: client.name,
            client_type: client.client_type,
            base_url: client.base_url,
            username: client.username,
            secret: client.secret,
            enabled: true,
            category_movies: 'movies',
          },
        });
        expect(saveRes.ok, `Save ${client.name} failed: ${saveRes.bodyText}`).toBeTruthy();
        createdClientIds.push((saveRes.json as { id: string }).id);
      }

      // Verify `/settings/downloads` and `/queue` render and poll all 3 real clients with zero errors
      await run.page.goto(`${PG17_ORIGIN}/settings/downloads`);
      await waitForSettled(run.page);
      await dismissWhatsNew(run.page);
      await expect(run.page.getByText('Real Docker qBittorrent')).toBeVisible();
      await expect(run.page.getByText('Real Docker Transmission')).toBeVisible();
      await expect(run.page.getByText('Real Docker SABnzbd')).toBeVisible();

      await run.page.goto(`${PG17_ORIGIN}/queue`);
      await waitForSettled(run.page);
      const qRes = await browserApi(run.page, '/api/v1/downloads/queue');
      expect(qRes.status).toBe(200);

      run.assertClean();
    } finally {
      for (const id of createdClientIds) {
        await browserApi(run.page, `/api/v1/downloads/clients/${id}`, { method: 'DELETE' }).catch(() => {});
      }
      await run.context.close();
    }
  });

  test('#5 Real Jellyfin container auto-bootstrap, Media Server link/test & live Jellyfin browser login', async ({
    browser,
  }) => {
    // 1. Wait for live Jellyfin server & auto-complete its Startup Wizard via Jellyfin's REST API
    await expect
      .poll(
        async () => {
          try {
            const res = await fetch(`${JELLYFIN_HOST_URL}/System/Info/Public`, {
              signal: AbortSignal.timeout(3_000),
            });
            return res.status;
          } catch {
            return 0;
          }
        },
        { timeout: 60_000, intervals: [1_000, 2_000] },
      )
      .toBe(200);

    const jfAuthHeader = 'MediaBrowser Client="MarqueeE2E", Device="Playwright", DeviceId="marquee-e2e-jf", Version="2.1.0"';
    const pubInfo = (await (await fetch(`${JELLYFIN_HOST_URL}/System/Info/Public`)).json()) as {
      StartupWizardCompleted?: boolean;
    };

    if (!pubInfo.StartupWizardCompleted) {
      await fetch(`${JELLYFIN_HOST_URL}/Startup/Configuration`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Authorization: jfAuthHeader },
        body: JSON.stringify({
          UICulture: 'en-US',
          MetadataCountryCode: 'US',
          PreferredMetadataLanguage: 'en',
        }),
      });
      await fetch(`${JELLYFIN_HOST_URL}/Startup/FirstUser`, {
        headers: { Authorization: jfAuthHeader },
      });
      const setUserRes = await fetch(`${JELLYFIN_HOST_URL}/Startup/User`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Authorization: jfAuthHeader },
        body: JSON.stringify({ Name: 'jfadmin', Password: 'MarqueeJF!2026' }),
      });
      expect(setUserRes.ok, `Jellyfin Startup/User failed: ${await setUserRes.text()}`).toBeTruthy();

      const completeRes = await fetch(`${JELLYFIN_HOST_URL}/Startup/Complete`, {
        method: 'POST',
        headers: { Authorization: jfAuthHeader },
      });
      expect(completeRes.ok, `Jellyfin Startup/Complete failed: ${await completeRes.text()}`).toBeTruthy();
    }

    // 2. Authenticate to live Jellyfin and mint an API key for Marquee's MediaServer integration
    const authRes = await fetch(`${JELLYFIN_HOST_URL}/Users/AuthenticateByName`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Authorization: jfAuthHeader },
      body: JSON.stringify({ Username: 'jfadmin', Pw: 'MarqueeJF!2026' }),
    });
    const authText = await authRes.text();
    expect(authRes.ok, `Jellyfin AuthenticateByName failed: ${authText}`).toBeTruthy();
    const authData = JSON.parse(authText) as { AccessToken: string };
    const jfAuthedHeader = `${jfAuthHeader}, Token="${authData.AccessToken}"`;

    await fetch(`${JELLYFIN_HOST_URL}/Auth/Keys?app=MarqueeE2E`, {
      method: 'POST',
      headers: { Authorization: jfAuthedHeader },
    });
    const keysData = (await (
      await fetch(`${JELLYFIN_HOST_URL}/Auth/Keys`, {
        headers: { Authorization: jfAuthedHeader },
      })
    ).json()) as { Items: Array<{ AccessToken: string; AppName: string }> };
    const jfApiKey = keysData.Items.find((k) => k.AppName === 'MarqueeE2E')?.AccessToken ?? authData.AccessToken;

    // 3. Link real Jellyfin in Marquee as a Media Server + enable Jellyfin External Auth
    const adminRun = await openFreshContext(browser);
    let mediaServerId: string | null = null;
    try {
      await ensureAdminOn(adminRun.page, PG17_ORIGIN);

      const testMs = await browserApi(adminRun.page, '/api/v1/media-servers/test', {
        method: 'POST',
        body: {
          name: 'Real Docker Jellyfin',
          server_type: 'jellyfin',
          base_url: 'http://jellyfin:8096',
          api_token: jfApiKey,
          enabled: true,
        },
      });
      expect(testMs.ok, `Jellyfin media-server test failed: ${testMs.bodyText}`).toBeTruthy();
      expect((testMs.json as { server_version: string }).server_version).toBeTruthy();

      const saveMs = await browserApi(adminRun.page, '/api/v1/media-servers', {
        method: 'POST',
        body: {
          name: 'Real Docker Jellyfin',
          server_type: 'jellyfin',
          base_url: 'http://jellyfin:8096',
          api_token: jfApiKey,
          enabled: true,
          notify_on_import: true,
        },
      });
      if (saveMs.ok) {
        mediaServerId = (saveMs.json as { id: string }).id;
      } else {
        const listMs = (await browserApi(adminRun.page, '/api/v1/media-servers')).json as Array<{
          id: string;
          name: string;
        }>;
        const existingMs = listMs.find((m) => m.name === 'Real Docker Jellyfin');
        expect(existingMs, `Save Jellyfin media server failed: ${saveMs.bodyText}`).toBeTruthy();
        mediaServerId = existingMs!.id;
      }

      // Enable Jellyfin external login
      const saveAuth = await browserApi(adminRun.page, '/api/v1/settings/auth', {
        method: 'PUT',
        body: {
          local_auth_enabled: true,
          session_lifetime_days: 7,
          jellyfin: {
            enabled: true,
            server_type: 'jellyfin',
            server_url: 'http://jellyfin:8096',
            auto_provision: true,
            default_role: 'Viewer',
            allow_insecure_tls: false,
          },
        },
      });
      expect(saveAuth.ok, `Enable Jellyfin auth failed: ${saveAuth.bodyText}`).toBeTruthy();

      // Verify Settings -> Media Servers UI displays our real Jellyfin server cleanly
      await adminRun.page.goto(`${PG17_ORIGIN}/settings/media-servers`);
      await waitForSettled(adminRun.page);
      await dismissWhatsNew(adminRun.page);
      await expect(adminRun.page.getByText('Real Docker Jellyfin')).toBeVisible();

      // 4. Sign into Marquee in a fresh browser using real Jellyfin credentials (`jfadmin` / `MarqueeJF!2026`)!
      const jfLoginRun = await openFreshContext(browser);
      try {
        await jfLoginRun.page.goto(`${PG17_ORIGIN}/login`);
        await waitForSettled(jfLoginRun.page);
        await jfLoginRun.page.getByRole('button', { name: 'Jellyfin', exact: true }).click();
        await jfLoginRun.page.locator('input[autocomplete="username"]').fill('jfadmin');
        await jfLoginRun.page.locator('input[type="password"]').fill('MarqueeJF!2026');
        await jfLoginRun.page.getByRole('button', { name: /Sign in with Jellyfin|Sign In/i }).click();

        await expect(jfLoginRun.page).toHaveURL(`${PG17_ORIGIN}/`, { timeout: 15_000 });
        await waitForSettled(jfLoginRun.page);
        await dismissWhatsNew(jfLoginRun.page);
        await expect(jfLoginRun.page.getByRole('button', { name: 'jfadmin' })).toBeVisible();
        jfLoginRun.assertClean();
      } finally {
        await jfLoginRun.context.close();
      }

      adminRun.assertClean();
    } finally {
      if (mediaServerId) {
        await browserApi(adminRun.page, `/api/v1/media-servers/${mediaServerId}`, { method: 'DELETE' }).catch(
          () => {},
        );
      }
      await adminRun.context.close();
    }
  });
});

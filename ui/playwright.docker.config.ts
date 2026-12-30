import { defineConfig, devices } from '@playwright/test';

/**
 * Playwright configuration for real Docker Compose auth-lab E2E tests
 * (`docker/auth-test/{proxy,authelia,authentik}`).
 *
 * Unlike `playwright.config.ts`, this does not spawn a local SQLite Marquee
 * server; tests talk directly to the live Docker stacks on localhost/nip.io
 * ports (8443, 8444, 8445, 8085, 9898, 9899, 9900).
 */
export default defineConfig({
  testDir: './e2e',
  testMatch: /docker-auth-labs\.spec\.ts/,
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 120_000,
  expect: {
    timeout: 15_000,
  },
  reporter: [['list']],
  use: {
    ignoreHTTPSErrors: true,
    serviceWorkers: 'block',
    trace: 'off',
    screenshot: 'only-on-failure',
    video: 'off',
    launchOptions: {
      args: [
        '--host-resolver-rules=MAP *.127.0.0.1.nip.io 127.0.0.1',
      ],
    },
  },
  projects: [
    {
      name: 'docker-auth-labs',
      use: {
        ...devices['Desktop Chrome'],
        viewport: { width: 1440, height: 900 },
      },
    },
  ],
});

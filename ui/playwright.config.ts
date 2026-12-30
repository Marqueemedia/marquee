import { defineConfig, devices } from '@playwright/test';

const UI_PORT = Number(process.env.MARQUEE_E2E_UI_PORT || 15173);
const BASE_URL = `http://127.0.0.1:${UI_PORT}`;

export default defineConfig({
  testDir: './e2e',
  testIgnore: /docker-auth-labs\.spec\.ts/,
  globalSetup: './e2e/lifecycle.ts',
  fullyParallel: false,
  workers: 1,
  retries: process.env.CI ? 1 : 0,
  timeout: 60_000,
  expect: {
    timeout: 10_000,
  },
  reporter: [
    ['list'],
    ['html', { open: 'never', outputFolder: 'playwright-report' }],
  ],
  use: {
    baseURL: BASE_URL,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    video: 'off',
  },
  projects: [
    {
      name: 'setup',
      testMatch: /global\.setup\.ts/,
    },
    {
      name: 'desktop-chromium',
      dependencies: ['setup'],
      use: {
        ...devices['Desktop Chrome'],
        viewport: { width: 1440, height: 900 },
        storageState: 'e2e/.state/admin-storage.json',
      },
    },
    {
      name: 'tablet-chromium',
      dependencies: ['setup'],
      testMatch: /smoke-crawl\.spec\.ts/,
      use: {
        ...devices['Desktop Chrome'],
        viewport: { width: 768, height: 1024 },
        storageState: 'e2e/.state/admin-storage.json',
      },
    },
    {
      name: 'mobile-chromium',
      dependencies: ['setup'],
      testMatch: /smoke-crawl\.spec\.ts/,
      use: {
        ...devices['Pixel 7'],
        viewport: { width: 390, height: 844 },
        storageState: 'e2e/.state/admin-storage.json',
      },
    },
  ],
});

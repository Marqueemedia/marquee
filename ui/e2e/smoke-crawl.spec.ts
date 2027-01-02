/**
 * Full-app route & viewport smoke crawler.
 *
 * Visits every authenticated application route and every Settings page (plus sub-tabs),
 * checking for uncaught errors, Vue warnings, 5xx API failures, raw i18n keys, and
 * horizontal overflow on both desktop (1440px) and mobile (390px).
 */
import type { Page } from '@playwright/test';
import {
  checkNoHorizontalOverflow,
  expect,
  findRawI18nKeys,
  test,
  waitForAppSettled,
} from './fixtures';

/**
 * Navigates within the already-bootstrapped SPA (avoiding 45 full cold reloads in a single
 * minute that would otherwise trip `/api/v1/downloads/queue` interactive rate limiting).
 */
async function navigateSpa(page: Page, targetPath: string): Promise<void> {
  if (page.url() === 'about:blank') {
    await page.goto(targetPath);
  } else {
    await page.evaluate((nextPath) => {
      window.history.pushState(window.history.state, '', nextPath);
      window.dispatchEvent(new PopStateEvent('popstate', { state: window.history.state }));
    }, targetPath);
  }
  await waitForAppSettled(page);
}

test.describe('Smoke crawl across all routes', () => {
  test('main application routes render cleanly with zero overflow or raw i18n keys', async ({
    page,
    seed,
  }) => {
    const routes: Array<{ label: string; path: string }> = [
      { label: 'Dashboard', path: '/' },
      { label: 'Movies Library', path: `/library/${seed.libraries.movies.id}` },
      { label: 'TV Series Library', path: `/library/${seed.libraries.series.id}` },
      { label: 'Anime Library', path: `/library/${seed.libraries.anime.id}` },
      { label: 'Virtual Library (All Media)', path: `/virtual-library/${seed.virtualLibraries.allMedia.id}` },
      { label: 'Movie Detail', path: `/media/${seed.media.movie1.mediaItemId}` },
      { label: 'TV Series Detail', path: `/media/${seed.media.series1.mediaItemId}` },
      { label: 'Anime Detail', path: `/media/${seed.media.anime1.mediaItemId}` },
      { label: 'Queue', path: '/queue' },
      { label: 'Streaming Activity', path: '/streaming' },
      { label: 'Wanted', path: '/wanted' },
      { label: 'Analytics', path: '/analytics' },
      { label: 'Unmatched', path: '/unmatched' },
      { label: 'Requests', path: '/requests' },
      { label: 'Calendar', path: '/calendar' },
      { label: 'Collections', path: '/collections' },
      { label: 'Discover', path: '/discover' },
      { label: 'Movie Night Matchmaker', path: '/discover/matchmaker' },
      { label: 'Search', path: '/search' },
      { label: 'Account Profile', path: '/account/profile' },
      { label: 'Account Rewind', path: '/account/rewind' },
      { label: 'Account Appearance', path: '/account/appearance' },
    ];

    const issues: string[] = [];

    for (const r of routes) {
      await navigateSpa(page, r.path);

      const overflow = await checkNoHorizontalOverflow(page, `${r.label} (${r.path})`);
      if (!overflow.ok) {
        issues.push(
          `OVERFLOW on ${r.label} (${r.path}): scrollWidth=${overflow.scrollWidth} > innerWidth=${overflow.innerWidth} | ${overflow.offenders.join('; ')}`,
        );
      }

      const rawKeys = await findRawI18nKeys(page);
      if (rawKeys.length > 0) {
        issues.push(`RAW I18N on ${r.label} (${r.path}): ${rawKeys.join(', ')}`);
      }
    }

    expect(issues, `Smoke crawl issues found:\n${issues.join('\n')}`).toEqual([]);
  });

  test('all settings routes and primary tabs render cleanly with zero overflow or raw i18n keys', async ({
    page,
  }) => {
    const settingsRoutes: Array<{ label: string; path: string }> = [
      { label: 'Settings: Libraries', path: '/settings/libraries' },
      { label: 'Settings: Libraries (Virtual)', path: '/settings/libraries?tab=virtual' },
      { label: 'Settings: Libraries (Tags)', path: '/settings/libraries?tab=tags' },
      { label: 'Settings: Versions & Routing', path: '/settings/versions' },
      { label: 'Settings: Media Management', path: '/settings/media-management' },
      { label: 'Settings: Retention', path: '/settings/retention' },
      { label: 'Settings: Subtitles', path: '/settings/subtitles' },
      { label: 'Settings: Subtitles (Profiles)', path: '/settings/subtitles?tab=profiles' },
      { label: 'Settings: Quality', path: '/settings/quality' },
      { label: 'Settings: Quality (Custom Formats)', path: '/settings/quality?tab=formats' },
      { label: 'Settings: Quality (Definitions)', path: '/settings/quality?tab=definitions' },
      { label: 'Settings: Quality (Release & Delay)', path: '/settings/quality?tab=rules' },
      { label: 'Settings: Quality (Sync)', path: '/settings/quality?tab=sync' },
      { label: 'Settings: Metadata', path: '/settings/metadata' },
      { label: 'Settings: Indexers', path: '/settings/indexers' },
      { label: 'Settings: Downloads', path: '/settings/downloads' },
      { label: 'Settings: Import Lists', path: '/settings/import-lists' },
      { label: 'Settings: Media Servers', path: '/settings/media-servers' },
      { label: 'Settings: Activity Monitors', path: '/settings/activity-monitors' },
      { label: 'Settings: Notifications', path: '/settings/notifications' },
      { label: 'Settings: Integrations', path: '/settings/integrations' },
      { label: 'Settings: Users & Access', path: '/settings/users' },
      { label: 'Settings: Users (Roles)', path: '/settings/users?tab=roles' },
      { label: 'Settings: Users (Invites)', path: '/settings/users?tab=invites' },
      { label: 'Settings: Auth', path: '/settings/auth' },
      { label: 'Settings: General', path: '/settings/general' },
      { label: 'Settings: System', path: '/settings/system' },
      { label: 'Settings: System (Backups)', path: '/settings/system?tab=backups' },
      { label: 'Settings: System (Audit)', path: '/settings/system?tab=audit' },
    ];

    const issues: string[] = [];

    for (const r of settingsRoutes) {
      await navigateSpa(page, r.path);

      const overflow = await checkNoHorizontalOverflow(page, `${r.label} (${r.path})`);
      if (!overflow.ok) {
        issues.push(
          `OVERFLOW on ${r.label} (${r.path}): scrollWidth=${overflow.scrollWidth} > innerWidth=${overflow.innerWidth} | ${overflow.offenders.join('; ')}`,
        );
      }

      const rawKeys = await findRawI18nKeys(page);
      if (rawKeys.length > 0) {
        issues.push(`RAW I18N on ${r.label} (${r.path}): ${rawKeys.join(', ')}`);
      }
    }

    expect(issues, `Settings crawl issues found:\n${issues.join('\n')}`).toEqual([]);
  });
});

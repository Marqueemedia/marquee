import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import AppShell from '@/components/shell/AppShell.vue';
import GlobalSearch from '@/components/shell/GlobalSearch.vue';
import { i18n } from '@/i18n';
import { routes } from '@/router';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';
import { useToastStore } from '@/stores/toasts';
import AppearanceSettings from '@/views/account/AppearanceSettings.vue';

function buildTestRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes,
  });
}

function seedAdminAuth() {
  const auth = useAuthStore();
  auth.initialized = true;
  auth.ready = true;
  auth.demoPreview = true;
  auth.principal = {
    user_id: 'u-1',
    username: 'admin',
    email: 'admin@example.com',
    roles: ['Admin'],
    permissions: [
      'library.view',
      'library.manage',
      'calendar.view',
      'queue.view',
      'queue.manage',
      'system.settings',
      'system.users',
    ],
    read_only_mode: false,
  };

  const shell = useShellStore();
  shell.libraries = [
    {
      id: '1',
      name: 'Movies',
      media_type: 'movie',
      default_quality_profile_id: null,
      scan_quality_profile_mode: 'none',
      scan_label_mode: 'auto',
      scan_custom_label: null,
      scan_quality_profile_id: null,
      default_monitor_preset: 'all',
      default_minimum_availability: 'released',
      default_use_season_folders: true,
      monitor_on_scan: false,
      enabled: true,
      is_default: true,
      root_folders: [],
      default_tags: [],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
  ];
  shell.queueSummary = { active_count: 3, downloading_count: 2, failed_count: 0 };
  shell.unmatchedCount = 7;
  return { auth, shell };
}

describe('Phase 1 AppShell, GlobalSearch & AppearanceSettings', () => {
  beforeEach(() => {
    window.localStorage.clear();
    setActivePinia(createPinia());
  });

  it('AppShell renders Main mode with operational order, Read-Only banner, and Settings mode filter', async () => {
    const router = buildTestRouter();
    await router.push('/library/1');
    await router.isReady();

    const { auth } = seedAdminAuth();

    const wrapper = mount(AppShell, {
      global: {
        plugins: [i18n, router],
        stubs: { teleport: true },
      },
      slots: {
        default: '<div data-test="workspace-slot">Workspace</div>',
      },
    });

    // Topbar breadcrumb shows LIBRARIES / Movies
    expect(wrapper.find('header').text()).toContain('LIBRARIES');
    expect(wrapper.find('header').text()).toContain('Movies');

    // Operational activity order: Queue -> Wanted -> Unmatched -> Calendar -> Collections -> Discover
    const navText = wrapper.find('nav').text();
    const queueIdx = navText.indexOf('Queue');
    const wantedIdx = navText.indexOf('Wanted');
    const unmatchedIdx = navText.indexOf('Unmatched');
    const calendarIdx = navText.indexOf('Calendar');
    const collectionsIdx = navText.indexOf('Collections');
    const discoverIdx = navText.indexOf('Discover');
    expect(queueIdx).toBeGreaterThan(-1);
    expect(queueIdx).toBeLessThan(wantedIdx);
    expect(wantedIdx).toBeLessThan(unmatchedIdx);
    expect(unmatchedIdx).toBeLessThan(calendarIdx);
    expect(calendarIdx).toBeLessThan(collectionsIdx);
    expect(collectionsIdx).toBeLessThan(discoverIdx);

    // Read-Only banner toggles reactively
    expect(wrapper.find('[data-readonly-banner]').exists()).toBe(false);
    auth.readOnlyMode = true;
    await flushPromises();
    expect(wrapper.find('[data-readonly-banner]').exists()).toBe(true);

    // Switch to Settings Mode and verify 4 groups (no PERSONAL group in admin rail) + live filter
    await router.push('/settings/general');
    await flushPromises();
    expect(wrapper.text()).toContain('Back to Marquee');
    const settingsNavText = wrapper.find('nav').text();
    expect(settingsNavText).toContain('MEDIA & LIBRARIES');
    expect(settingsNavText).toContain('ACQUISITION');
    expect(settingsNavText).toContain('CONNECTIONS');
    expect(settingsNavText).toContain('ACCESS & SYSTEM');
    expect(settingsNavText).not.toContain('PERSONAL');
    expect(settingsNavText).not.toContain('Appearance & Theme');
    const filterInput = wrapper.find('input[placeholder="Filter settings…"]');
    expect(filterInput.exists()).toBe(true);
    await filterInput.setValue('qbittorrent');
    await flushPromises();
    expect(wrapper.find('nav').text()).toContain('Download Clients');
    expect(wrapper.find('nav').text()).not.toContain('Users & Access');
  });

  it('GlobalSearch renders media before people and opens full-page /search on Enter', async () => {
    const router = buildTestRouter();
    await router.push('/');
    await router.isReady();
    seedAdminAuth();

    const wrapper = mount(GlobalSearch, {
      global: {
        plugins: [i18n, router],
      },
    });

    const input = wrapper.find('input[type="search"]');
    await input.trigger('focus');
    await input.setValue('Dune');
    // Wait past 160ms debounce
    await new Promise((resolve) => setTimeout(resolve, 210));
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain('IN LIBRARY');
    expect(text).toContain('Dune: Part Two');
    expect(text).toContain('DISCOVER · TMDB');
    expect(text).toContain('Dune: Messiah');
    expect(text.indexOf('IN LIBRARY')).toBeLessThan(text.indexOf('DISCOVER · TMDB'));

    // Clicking a Discover item emits addDiscover without redirecting to /discover
    const discoverBtn = wrapper
      .findAll('[role="option"]')
      .find((el) => el.text().includes('Dune: Messiah'));
    expect(discoverBtn).toBeDefined();
    await discoverBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.emitted('addDiscover')?.[0]?.[0]).toMatchObject({
      tmdb_id: 1179850,
      title: 'Dune: Messiah',
    });
    expect(router.currentRoute.value.path).toBe('/');

    // Re-focus and press Enter without arrow-selecting opens the full-page search view
    await input.trigger('focus');
    await input.trigger('keydown', { key: 'Enter' });
    await vi.waitFor(() => {
      expect(router.currentRoute.value.path).toBe('/search');
      expect(router.currentRoute.value.query.q).toBe('Dune');
    });
  });

  it('AppearanceSettings switches all 7 presets, Dark/Light mode, and Corner Radius live', async () => {
    const router = buildTestRouter();
    await router.push('/account/appearance');
    await router.isReady();
    seedAdminAuth();

    const wrapper = mount(AppearanceSettings, {
      global: {
        plugins: [i18n, router],
        stubs: { teleport: true },
      },
    });

    await wrapper.find('[data-preset-card="emerald"]').trigger('click');
    expect(document.documentElement.getAttribute('data-preset')).toBe('emerald');

    await wrapper.find('[data-radius-option="rounded"]').trigger('click');
    expect(document.documentElement.getAttribute('data-radius')).toBe('rounded');

    const lightBtn = wrapper
      .findAll('[role="radio"]')
      .find((b) => b.text().includes('Light'));
    expect(lightBtn).toBeDefined();
    await lightBtn!.trigger('click');
    expect(document.documentElement.getAttribute('data-mode')).toBe('light');
    expect(lightBtn!.attributes('tabindex')).toBe('0');

    // Keyboard arrow navigation across the radiogroup moves selection & roving tabindex
    await lightBtn!.trigger('keydown', { key: 'ArrowLeft' });
    expect(document.documentElement.getAttribute('data-mode')).toBe('dark');
    expect(lightBtn!.attributes('tabindex')).toBe('-1');
  });

  it('AppShell surfaces global toasts and TopbarJobsMenu for tracked background jobs', async () => {
    const router = buildTestRouter();
    await router.push('/');
    await router.isReady();
    seedAdminAuth();

    const jobs = useJobsStore();
    const toasts = useToastStore();

    const wrapper = mount(AppShell, {
      global: {
        plugins: [i18n, router],
        stubs: { teleport: true },
      },
      slots: {
        default: '<div>Workspace</div>',
      },
    });

    // Always mounted with a fixed footprint (prevents topbar search bar layout shift)
    const trigger = wrapper.find('[data-topbar-jobs-trigger]');
    expect(trigger.exists()).toBe(true);
    expect(trigger.attributes('aria-label')).toBe('Background jobs: Idle');

    // Track a running job -> badge + aria-label update in place and popover opens
    jobs.track('42', 'library_scan_all');
    await flushPromises();
    expect(trigger.attributes('aria-label')).toBe('Background jobs: 1 job running');
    expect(trigger.text()).toContain('1');

    await trigger.trigger('click');
    await flushPromises();
    const popover = wrapper.find('[data-topbar-jobs-popover]');
    expect(popover.exists()).toBe(true);
    expect(popover.text()).toContain('Scan All Libraries');

    // Global toast renders and can be dismissed
    toasts.success('Metadata refreshed', 'Dune: Part Two');
    await flushPromises();
    const toastEl = wrapper.find('[data-toast-item]');
    expect(toastEl.exists()).toBe(true);
    expect(toastEl.text()).toContain('Metadata refreshed');
    expect(toastEl.text()).toContain('Dune: Part Two');

    await toastEl.find('button[aria-label="Dismiss notification"]').trigger('click');
    await flushPromises();
    expect(wrapper.find('[data-toast-item]').exists()).toBe(false);

    // Centered two-tier canvas width: wide on workspace routes, max-w-5xl on settings & account routes
    const canvas = wrapper.find('[data-shell-canvas]');
    expect(canvas.classes()).toContain('mx-auto');
    expect(canvas.classes()).toContain('max-w-[1600px]');

    await router.push('/account/appearance');
    await flushPromises();
    expect(canvas.classes()).toContain('max-w-5xl');
  });

  it('GlobalSearch command palette jumps to settings via > prefix and AppShell toggles mobile search + renders MobileBottomNav + Settings health dots', async () => {
    const router = buildTestRouter();
    await router.push('/');
    await router.isReady();
    const { shell } = seedAdminAuth();
    shell.telemetryInitialized = true;
    shell.healthIssues = [
      {
        id: 'tmdb_missing',
        source: 'metadata',
        severity: 'warning',
        message: 'TMDB API key not configured',
        action_url: '/settings/metadata',
      },
    ];

    const searchWrapper = mount(GlobalSearch, {
      global: {
        plugins: [i18n, router],
      },
    });
    const input = searchWrapper.find('input[type="search"]');
    await input.trigger('focus');
    // Empty query surfaces quick actions immediately
    expect(searchWrapper.text()).toContain('QUICK ACTIONS');

    await input.setValue('> appearance');
    await flushPromises();
    expect(searchWrapper.text()).toContain('Appearance & Theme');

    await input.setValue('> qbittorrent');
    await flushPromises();
    expect(searchWrapper.text()).toContain('Download Clients');
    await input.trigger('keydown', { key: 'Enter' });
    await vi.waitFor(() => {
      expect(router.currentRoute.value.path).toBe('/settings/downloads');
    });

    // Mount AppShell on settings route to verify mobile search toggle, bottom nav, and settings health dots
    const shellWrapper = mount(AppShell, {
      global: {
        plugins: [i18n, router],
        stubs: { teleport: true },
      },
      slots: {
        default: '<div>Settings</div>',
      },
    });

    expect(shellWrapper.find('[data-mobile-bottom-nav]').exists()).toBe(true);
    expect(shellWrapper.find('[data-mobile-search-bar]').exists()).toBe(false);
    await shellWrapper.find('[data-mobile-search-trigger]').trigger('click');
    await flushPromises();
    expect(shellWrapper.find('[data-mobile-search-bar]').exists()).toBe(true);

    // Mobile Libraries tab opens the thumb-reachable library picker sheet when multiple libraries exist
    shell.libraries = [
      { id: '1', name: 'Movies', media_type: 'movie', enabled: true } as never,
      { id: '2', name: 'TV Shows', media_type: 'series', enabled: true } as never,
    ];
    await flushPromises();
    const libTrigger = shellWrapper.find('[data-mobile-libraries-trigger]');
    expect(libTrigger.text()).toContain('Libraries');
    await libTrigger.trigger('click');
    await flushPromises();
    const sheet = shellWrapper.find('[data-mobile-library-sheet]');
    expect(sheet.exists()).toBe(true);
    expect(sheet.text()).toContain('Movies');
    expect(sheet.text()).toContain('TV Shows');
    const tvChoice = sheet.findAll('button').find((b) => b.text().includes('TV Shows'));
    await tvChoice!.trigger('click');
    await vi.waitFor(() => {
      expect(router.currentRoute.value.path).toBe('/library/2');
    });
    expect(shellWrapper.find('[data-mobile-library-sheet]').exists()).toBe(false);

    // Settings sidebar renders warning badge for Metadata and omits green healthy dots on clean pages
    await router.push('/settings/downloads');
    await flushPromises();
    expect(shellWrapper.find('[data-settings-health-badge]').exists()).toBe(true);
    expect(shellWrapper.find('[data-settings-healthy-dot]').exists()).toBe(false);
  });
});

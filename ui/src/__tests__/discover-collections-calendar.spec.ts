import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import DiscoverView from '@/views/discover/DiscoverView.vue';
import CollectionsView from '@/views/collections/CollectionsView.vue';
import CalendarView from '@/views/calendar/CalendarView.vue';
import { useAuthStore } from '@/stores/auth';

vi.mock('@/api/dashboard', () => ({
  getDiscoverShelves: vi.fn().mockImplementation(({ shelf }: { shelf?: string }) =>
    Promise.resolve(
      shelf === 'trending'
        ? [
            {
              tmdb_id: 999,
              title: 'Blade Runner 2049',
              media_type: 'movies',
              popularity: 120,
              release_date: '2017-10-06',
              poster_url: null,
              backdrop_url: null,
              overview: 'A young blade runner discovers a secret.',
              in_library: false,
              media_item_id: null,
            },
          ]
        : [],
    ),
  ),
  getCalendar: vi.fn().mockImplementation(() => {
    const now = new Date();
    const yyyy = now.getFullYear();
    const mm = String(now.getMonth() + 1).padStart(2, '0');
    const dd = String(now.getDate()).padStart(2, '0');
    return Promise.resolve([
      {
        date: `${yyyy}-${mm}-${dd}`,
        event_kind: 'episode',
        title: 'Andor',
        season_number: 2,
        episode_number: 3,
        episode_title: 'Harvest',
        media_item_id: '55',
        version_target_id: '550',
        library_id: '2',
        media_type: 'series',
        monitored: true,
        has_file: false,
        poster_url: null,
      },
    ]);
  }),
  calendarFeedUrl: vi.fn().mockImplementation((q?: { token?: string; include_unmonitored?: boolean }) =>
    `/api/v1/calendar/feed.ics?token=${q?.token ?? ''}`,
  ),
  getCalendarFeedToken: vi.fn().mockResolvedValue({ token: 'cal-feed-tok-123' }),
  rotateCalendarFeedToken: vi.fn().mockResolvedValue({ token: 'cal-feed-tok-456' }),
}));

vi.mock('@/api/media', () => ({
  listCollections: vi.fn().mockResolvedValue({
    items: [
      {
        id: '7',
        tmdb_id: 10,
        title: 'Dune Collection',
        monitored: true,
        available_count: 1,
        owned_count: 1,
        missing_count: 1,
        part_count: 2,
        parts: [
          {
            tmdb_movie_id: 438631,
            title: 'Dune',
            year: 2021,
            media_item_id: '42',
            has_file: true,
            excluded: false,
            poster_url: null,
          },
          {
            tmdb_movie_id: 693134,
            title: 'Dune: Part Two',
            year: 2024,
            media_item_id: null,
            has_file: false,
            excluded: false,
            poster_url: null,
          },
        ],
        minimum_availability: 'released',
        search_on_add: false,
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
    ],
    total: 1,
    page: 1,
    page_size: 24,
    has_more: false,
  }),
  getCollection: vi.fn().mockResolvedValue({
    summary: {
      id: '7',
      tmdb_id: 10,
      title: 'Dune Collection',
      monitored: true,
      available_count: 1,
      owned_count: 1,
      missing_count: 1,
      part_count: 2,
      parts: [
        {
          tmdb_movie_id: 438631,
          title: 'Dune',
          year: 2021,
          media_item_id: '42',
          has_file: true,
          excluded: false,
          poster_url: null,
        },
        {
          tmdb_movie_id: 693134,
          title: 'Dune: Part Two',
          year: 2024,
          media_item_id: null,
          has_file: false,
          excluded: false,
          poster_url: null,
        },
      ],
      minimum_availability: 'released',
      search_on_add: false,
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
    parts: [
      {
        tmdb_movie_id: 438631,
        title: 'Dune',
        year: 2021,
        media_item_id: '42',
        has_file: true,
        excluded: false,
        poster_url: null,
      },
      {
        tmdb_movie_id: 693134,
        title: 'Dune: Part Two',
        year: 2024,
        media_item_id: null,
        has_file: false,
        excluded: false,
        poster_url: null,
      },
    ],
  }),
  syncCollections: vi.fn().mockResolvedValue({ job_id: '99' }),
  syncCollection: vi.fn(),
  updateCollection: vi.fn(),
  lookupMedia: vi.fn().mockResolvedValue([]),
  refreshMediaMetadata: vi.fn().mockResolvedValue({ id: '777' }),
  upsertMovie: vi.fn(),
  upsertSeries: vi.fn(),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: vi.fn().mockResolvedValue([
    {
      id: '1',
      name: 'Movies',
      media_type: 'movie',
      enabled: true,
      item_count: 0,
      root_folders: [{ id: '10', library_id: '1', path: '/movies' }],
      default_tags: [],
      default_monitor_preset: 'all',
      default_minimum_availability: 'released',
      default_use_season_folders: false,
      default_quality_profile_id: '2',
      monitor_on_scan: true,
      scan_quality_profile_mode: 'library_default',
      scan_label_mode: 'auto',
      scan_custom_label: null,
    },
  ]),
  listVirtualLibraries: vi.fn().mockResolvedValue([]),
}));

const createTargetMock = vi.fn().mockResolvedValue({ summary: { id: '500' } });
vi.mock('@/api/targets', () => ({
  createTarget: (...args: unknown[]) => createTargetMock(...args),
}));

vi.mock('@/api/settings', () => ({
  getMetadataSettings: vi.fn().mockResolvedValue({ has_tmdb_api_key: true }),
  getAutomationSettings: vi.fn().mockResolvedValue({ auto_search_on_add: true }),
}));

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/discover', component: DiscoverView },
      { path: '/discover/:mediaType/:tmdbId', component: { template: '<div data-discover-hero />' } },
      { path: '/collections', component: CollectionsView },
      { path: '/calendar', component: CalendarView },
      { path: '/media/:id', component: { template: '<div />' } },
      { path: '/settings/metadata', component: { template: '<div />' } },
    ],
  });
}

function seedAdmin() {
  const auth = useAuthStore();
  auth.principal = {
    user_id: 'u1',
    username: 'admin',
    email: null,
    roles: ['Admin'],
    permissions: ['library.view', 'library.manage', 'queue.manage', 'calendar.view', 'system.settings'],
    read_only_mode: false,
  };
}

describe('Discover, Collections & Calendar views', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
  });

  it('renders DiscoverView shelves and opens AddMediaModal directly in add mode on card click', async () => {
    const mediaApi = await import('@/api/media');
    vi.mocked(mediaApi.lookupMedia).mockClear();

    const router = makeRouter();
    await router.push('/discover');
    await router.isReady();
    seedAdmin();

    const wrapper = mount(DiscoverView, {
      attachTo: document.body,
      global: { plugins: [i18n, router] },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Trending');
    expect(wrapper.text()).toContain('Blade Runner 2049');

    const posterCard = wrapper.findAll('article').find((el) => el.text().includes('Blade Runner 2049'));
    expect(posterCard).toBeDefined();
    await posterCard!.trigger('click');
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog?.textContent).toContain('Blade Runner 2049');
    expect(dialog?.textContent).toContain('2017');
    expect(dialog?.textContent).toContain('Add to Library');
    expect(dialog?.querySelector('input[placeholder*="Search by title"]')).toBeNull();
    expect(mediaApi.lookupMedia).not.toHaveBeenCalled();

    wrapper.unmount();
  });

  it('loads DiscoverView shelves when using the Marquee Metadata Relay without a personal TMDB key', async () => {
    const settingsApi = await import('@/api/settings');
    vi.mocked(settingsApi.getMetadataSettings).mockResolvedValueOnce({
      has_tmdb_api_key: false,
      tmdb_mode: 'relay',
    } as never);

    const router = makeRouter();
    await router.push('/discover');
    await router.isReady();
    seedAdmin();

    const wrapper = mount(DiscoverView, {
      attachTo: document.body,
      global: { plugins: [i18n, router] },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Trending');
    expect(wrapper.text()).toContain('Blade Runner 2049');
    expect(wrapper.text()).not.toContain('TMDB metadata is disabled');
    wrapper.unmount();
  });

  it('renders CollectionsView with always-visible poster strip, progress, and Sync Collections trigger', async () => {
    const mediaApi = await import('@/api/media');
    vi.mocked(mediaApi.syncCollections).mockClear();

    const router = makeRouter();
    await router.push('/collections');
    await router.isReady();
    seedAdmin();

    const wrapper = mount(CollectionsView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(wrapper.text()).toContain('Dune Collection');
    expect(wrapper.text()).toContain('1/2 on disk');
    expect(wrapper.text()).toContain('50%');
    expect(wrapper.text()).toContain('On Disk');
    expect(wrapper.text()).toContain('Dune: Part Two');

    const syncBtn = wrapper.findAll('button').find((b) => b.text().includes('Sync Collections'));
    expect(syncBtn).toBeDefined();
    await syncBtn!.trigger('click');
    await flushPromises();

    expect(mediaApi.syncCollections).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('job #99');
  });

  it('CollectionsView lets Requester click missing movie to open its Discover hero page', async () => {
    const router = makeRouter();
    await router.push('/collections');
    await router.isReady();

    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u2',
      username: 'requester',
      email: null,
      roles: ['Requester'],
      permissions: ['library.view', 'calendar.view', 'requests.create'],
      read_only_mode: false,
    };

    const wrapper = mount(CollectionsView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(wrapper.text()).toContain('Dune Collection');
    expect(wrapper.text()).toContain('+ Request');

    const missingCard = wrapper
      .findAll('article[role="button"]')
      .find((el) => el.text().includes('Dune: Part Two'));
    expect(missingCard).toBeDefined();
    await missingCard!.trigger('click');
    await flushPromises();

    expect(router.currentRoute.value.fullPath).toBe('/discover/movie/693134');
  });

  it('AddMediaModal sanitizes colons in folder_path and passes search_on_add to createTarget', async () => {
    seedAdmin();
    const mediaApi = await import('@/api/media');
    vi.mocked(mediaApi.upsertMovie).mockResolvedValueOnce({ id: '777' } as never);
    createTargetMock.mockClear();

    const { default: AddMediaModal } = await import('@/components/media/AddMediaModal.vue');
    const wrapper = mount(AddMediaModal, {
      attachTo: document.body,
      props: {
        open: false,
        mediaType: 'movie',
        initialSelection: {
          media_type: 'movie',
          title: 'Spider-Man: No Way Home',
          year: 2021,
          overview: null,
          poster_url: null,
          tmdb_id: 634649,
          tvdb_id: null,
          imdb_id: null,
          local_media_item_id: null,
        },
      },
      global: { plugins: [i18n] },
    });

    await wrapper.setProps({ open: true });
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    const folderInput = dialog!.querySelector('[data-testid="add-media-folder-name"]') as HTMLInputElement;
    expect(folderInput.value).toBe('Spider-Man - No Way Home (2021)');

    const addBtn = Array.from(dialog!.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Add to Library'),
    );
    expect(addBtn).toBeDefined();
    addBtn!.click();
    await flushPromises();

    expect(createTargetMock).toHaveBeenCalledWith(
      '777',
      expect.objectContaining({
        folder_path: 'Spider-Man - No Way Home (2021)',
        monitored: true,
        search_on_add: true,
      }),
    );

    wrapper.unmount();
  });

  it('defaults CalendarView to Month grid with integrated navigation and switches to Week and Agenda', async () => {
    const router = makeRouter();
    await router.push('/calendar');
    await router.isReady();
    seedAdmin();

    const wrapper = mount(CalendarView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    // Defaults to Month view with weekday headers and Today/nav controls built into the calendar header
    expect(wrapper.text()).toContain('Sun');
    expect(wrapper.text()).toContain('Sat');
    expect(wrapper.text()).toContain('Today');
    expect(wrapper.text()).toContain('Andor');
    expect(wrapper.text()).toContain('S02E03');

    const weekBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'week');
    expect(weekBtn).toBeDefined();
    await weekBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('TODAY');
    expect(wrapper.text()).toContain('Sun');
    expect(wrapper.text()).toContain('Sat');

    const agendaBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'agenda');
    expect(agendaBtn).toBeDefined();
    await agendaBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Andor');
    expect(wrapper.text()).toContain('S02E03');
  });

  it('CalendarView mints a personal feed token when GET /calendar/feed-token returns null', async () => {
    const dashApi = await import('@/api/dashboard');
    vi.mocked(dashApi.getCalendarFeedToken).mockResolvedValueOnce({ token: null });
    vi.mocked(dashApi.rotateCalendarFeedToken).mockClear();

    const router = makeRouter();
    await router.push('/calendar');
    await router.isReady();

    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-viewer',
      username: 'viewer',
      email: null,
      roles: ['Viewer'],
      permissions: ['library.view', 'calendar.view'],
      read_only_mode: false,
    };

    const wrapper = mount(CalendarView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    // Viewer with calendar.view can both copy (auto-minting personal token) and rotate their own token.
    const copyBtn = wrapper.findAll('button').find((b) => b.text().includes('iCal'));
    expect(copyBtn).toBeDefined();
    await copyBtn!.trigger('click');
    await flushPromises();

    expect(dashApi.getCalendarFeedToken).toHaveBeenCalled();
    expect(dashApi.rotateCalendarFeedToken).toHaveBeenCalledTimes(1);
    expect(dashApi.calendarFeedUrl).toHaveBeenCalledWith(
      expect.objectContaining({ token: 'cal-feed-tok-456' }),
    );
  });
});

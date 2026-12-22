import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import DashboardView from '@/views/dashboard/DashboardView.vue';
import QueueView from '@/views/activity/QueueView.vue';
import WantedView from '@/views/activity/WantedView.vue';
import { useAuthStore } from '@/stores/auth';
import { useDashboardStore } from '@/stores/dashboard';
import { useShellStore } from '@/stores/shell';
import { listDownloadClients, listIndexers } from '@/api/acquisition';
import { listMediaServers, listNotificationChannels } from '@/api/integrations';

vi.mock('@/api/dashboard', () => ({
  getDashboard: vi.fn().mockResolvedValue({
    total_movies: 42,
    total_series: 12,
    total_anime: 5,
    total_libraries: 3,
    total_targets: 60,
    total_files: 310,
    total_size_bytes: 1_200_000_000_000,
    active_downloads: 1,
    missing_monitored_movies: 3,
    missing_monitored_episodes: 7,
    cutoff_unmet_targets: 4,
    recent_activity: [
      {
        id: '1',
        event_type: 'imported',
        title: 'Dune: Part Two',
        quality_tier: 'Bluray-2160p Remux',
        media_item_id: '10',
        version_target_id: '100',
        created_at: '2026-01-02T00:00:00Z',
      },
    ],
    upcoming: [
      {
        date: '2026-01-15',
        event_kind: 'episode',
        title: 'Severance',
        season_number: 2,
        episode_number: 1,
        episode_title: 'Hello, Ms. Cobel',
        media_item_id: '20',
        version_target_id: '200',
        library_id: '2',
        media_type: 'series',
        monitored: true,
        has_file: false,
      },
    ],
  }),
  getWantedMissing: vi.fn().mockResolvedValue({
    items: [
      {
        media_item_id: '10',
        version_target_id: '100',
        library_id: '1',
        media_type: 'movie',
        title: 'Interstellar',
        year: 2014,
        air_date: '2014-11-07',
        cutoff_met: false,
      },
    ],
    total: 1,
    page: 1,
    page_size: 25,
    has_more: false,
  }),
  getWantedCutoff: vi.fn().mockResolvedValue({
    items: [],
    total: 0,
    page: 1,
    page_size: 25,
    has_more: false,
  }),
  getDiscoverShelves: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/acquisition', () => ({
  getQueue: vi.fn().mockResolvedValue([
    {
      item: {
        client_id: '1',
        client_name: 'qBittorrent',
        client_type: 'qbittorrent',
        external_id: 'abc123',
        title: 'Arrival.2016.2160p.REMUX.mkv',
        protocol: 'torrent',
        status: 'downloading',
        progress_pct: 64.5,
        size_bytes: 50_000_000_000,
        remaining_bytes: 17_750_000_000,
        download_speed_bps: 25_000_000,
        eta_seconds: 710,
        is_stalled: false,
        is_metadata_stalled: false,
      },
      tracked_download: {
        id: 'td-1',
        client_id: '1',
        release_title: 'Arrival.2016.2160p.REMUX.mkv',
        protocol: 'torrent',
        state: 'downloading',
        episode_ids: [],
        fallback_triggered: false,
        files_checked: false,
        retry_count: 0,
        grabbed_at: '2026-01-02T00:00:00Z',
        updated_at: '2026-01-02T00:00:00Z',
      },
    },
  ]),
  listDelayedGrabs: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 50, has_more: false }),
  listHistory: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 50, has_more: false }),
  listBlocklist: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 50, has_more: false }),
  listDownloadClients: vi.fn().mockResolvedValue([]),
  listIndexers: vi.fn().mockResolvedValue([]),
  automaticSearch: vi.fn().mockResolvedValue({
    version_target_id: '100',
    query_used: 'Interstellar',
    indexers_queried: 1,
    indexer_errors: [],
    releases: [],
  }),
  removeQueueItem: vi.fn().mockResolvedValue(undefined),
  runCompletedDownloadHandling: vi.fn().mockResolvedValue({ job_id: '9' }),
}));

vi.mock('@/api/libraries', () => ({
  browseLibrary: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 18, has_more: false }),
  scanAllLibraries: vi.fn().mockResolvedValue({ job_id: '5' }),
  listLibraries: vi.fn().mockResolvedValue([]),
  listVirtualLibraries: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/integrations', () => ({
  listMediaServers: vi.fn().mockResolvedValue([]),
  listNotificationChannels: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/settings', () => ({
  getMetadataSettings: vi.fn().mockResolvedValue({ has_tmdb_api_key: true }),
  getAutomationSettings: vi.fn().mockResolvedValue({ auto_search_on_add: true }),
}));

vi.mock('@/api/system', () => ({
  getDiskSpace: vi.fn().mockResolvedValue([]),
  listSchedules: vi.fn().mockResolvedValue([]),
  runSchedule: vi.fn().mockResolvedValue({ job_id: '6' }),
  browseFilesystem: vi.fn().mockResolvedValue({ path: '/', parent: null, entries: [] }),
}));

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: DashboardView },
      { path: '/queue', component: QueueView },
      { path: '/wanted', component: WantedView },
      { path: '/media/:id', component: { template: '<div />' } },
      { path: '/library/:id', component: { template: '<div />' } },
      { path: '/calendar', component: { template: '<div />' } },
      { path: '/discover', component: { template: '<div />' } },
      { path: '/settings/:pathMatch(.*)*', component: { template: '<div />' } },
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
    permissions: ['library.view', 'library.manage', 'queue.view', 'queue.manage', 'system.settings'],
    read_only_mode: false,
  };
}

describe('Dashboard & Activity views', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
    vi.clearAllMocks();
  });

  it('renders Dashboard KPI strip, recent activity, upcoming, and supports preset switching', async () => {
    const router = makeRouter();
    await router.push('/');
    await router.isReady();
    seedAdmin();

    const wrapper = mount(DashboardView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(wrapper.text()).toContain('42');
    expect(wrapper.text()).toContain('Dune: Part Two');
    expect(wrapper.text()).toContain('Severance');

    const dashStore = useDashboardStore();
    dashStore.applyPreset('complete');
    expect(dashStore.enabledWidgets.length).toBe(12);
  });

  it('omits Notifications from the dashboard setup checklist and hides it once the 5 setup items are complete', async () => {
    const router = makeRouter();
    await router.push('/');
    await router.isReady();
    seedAdmin();

    const wrapper = mount(DashboardView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(wrapper.text()).toContain('SETUP CHECKLIST');
    expect(wrapper.text()).toContain('TMDB Metadata');
    expect(wrapper.text()).toContain('Libraries');
    expect(wrapper.text()).toContain('Download Clients');
    expect(wrapper.text()).toContain('Indexers');
    expect(wrapper.text()).toContain('Media Servers');
    expect(wrapper.text()).not.toContain('Notifications');
    expect(listNotificationChannels).not.toHaveBeenCalled();

    // Mark all 5 setup steps done; checklist should hide without needing notifications configured
    const shell = useShellStore();
    shell.libraries = [
      {
        id: '1',
        name: 'Movies',
        media_type: 'movie',
        enabled: true,
        sort_order: 0,
        root_folders: [],
      } as never,
    ];
    vi.mocked(listDownloadClients).mockResolvedValueOnce([{ id: '1' } as never]);
    vi.mocked(listIndexers).mockResolvedValueOnce([{ id: '1' } as never]);
    vi.mocked(listMediaServers).mockResolvedValueOnce([{ id: '1' } as never]);

    const completedWrapper = mount(DashboardView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(completedWrapper.text()).not.toContain('SETUP CHECKLIST');
    expect(listNotificationChannels).not.toHaveBeenCalled();
  });

  it('renders QueueView with live download progress and client telemetry', async () => {
    const router = makeRouter();
    await router.push('/queue');
    await router.isReady();
    seedAdmin();

    const wrapper = mount(QueueView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(wrapper.text()).toContain('Arrival.2016.2160p.REMUX.mkv');
    expect(wrapper.text()).toContain('qBittorrent');
    expect(wrapper.text()).toContain('64.5%');
  });

  it('renders WantedView missing list and enables batch selection', async () => {
    const router = makeRouter();
    await router.push('/wanted');
    await router.isReady();
    seedAdmin();

    const wrapper = mount(WantedView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(wrapper.text()).toContain('Interstellar');
    expect(wrapper.text()).toContain('Search Selected (0)');
  });

  it('persists separate Desktop and Mobile dashboard layouts across refresh without clobbering', async () => {
    const dash = useDashboardStore();
    dash.reset();

    // Customize Desktop layout: move 'watchlist' above 'kpi' and hide 'services'
    dash.setCustomizeMode(true);
    dash.setEditingViewport('desktop');
    dash.moveWidget('watchlist', -1);
    dash.setEnabled('services', false);

    // Customize Mobile layout independently: apply 'focused' preset
    dash.setEditingViewport('mobile');
    dash.applyPreset('focused');
    dash.setCustomizeMode(false);

    // Simulate page reload by creating a fresh Pinia instance reading from localStorage
    setActivePinia(createPinia());
    const reloaded = useDashboardStore();
    reloaded.setCustomizeMode(true);
    reloaded.setEditingViewport('desktop');
    expect(reloaded.enabledWidgets[0]?.id).toBe('watchlist');
    expect(reloaded.hiddenWidgets.some((w) => w.id === 'services')).toBe(true);

    reloaded.setEditingViewport('mobile');
    expect(reloaded.preset).toBe('focused');
    expect(reloaded.enabledWidgets[0]?.id).toBe('kpi');
    expect(reloaded.hiddenWidgets.some((w) => w.id === 'watchlist')).toBe(true);
  });
});
